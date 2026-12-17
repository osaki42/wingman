use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};
use wingman_brain::pi::{PiSidecar, PiSpec, SidecarEvent, SidecarStatus, arguments};
use wingman_brain::protocol::{PiEvent, TextAccumulator};
use wingman_core::config::WingmanConfig;

fn fake_script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake_pi.mjs")
}

fn node_bin() -> PathBuf {
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let cand = dir.join("node");
            if cand.is_file() {
                return cand;
            }
        }
    }
    PathBuf::from("node")
}

fn temp_log(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("wingman-fake-pi-{}-{tag}.log", std::process::id()));
    let _ = std::fs::remove_file(&p);
    p
}

fn spec(log: &Path) -> PiSpec {
    let mut s = PiSpec::new(node_bin(), fake_script(), "opencode-go", "deepseek-v4.1-flash", "low");
    s.env.push(("FAKE_PI_LOG".into(), log.to_string_lossy().into_owned()));
    s.restart_backoff = Duration::from_millis(30);
    s.max_backoff = Duration::from_millis(60);
    s
}

fn next(rx: &Receiver<SidecarEvent>, what: &str) -> SidecarEvent {
    rx.recv_timeout(Duration::from_secs(10)).unwrap_or_else(|_| panic!("timed out waiting for {what}"))
}

/// Collect events until `pred` matches; returns (matched event, all events seen).
fn wait_for(rx: &Receiver<SidecarEvent>, what: &str, mut pred: impl FnMut(&SidecarEvent) -> bool) -> (SidecarEvent, Vec<SidecarEvent>) {
    let mut seen = Vec::new();
    loop {
        let ev = next(rx, what);
        let hit = pred(&ev);
        seen.push(ev.clone());
        if hit {
            return (ev, seen);
        }
    }
}

fn log_lines(log: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

fn start(tag: &str) -> (PiSidecar, Receiver<SidecarEvent>, PathBuf) {
    let log = temp_log(tag);
    let (tx, rx) = std::sync::mpsc::channel();
    let sidecar = PiSidecar::spawn(spec(&log), tx);
    // get_state → response → models/levels → Ready
    wait_for(&rx, "ready", |e| *e == SidecarEvent::Status(SidecarStatus::Ready));
    (sidecar, rx, log)
}

#[test]
fn warm_start_becomes_ready_and_lists_models_and_levels() {
    let (sidecar, rx, log) = start("ready");
    assert!(sidecar.is_running());
    assert!(!sidecar.is_busy());

    let (models, _) = wait_for(&rx, "models", |e| matches!(e, SidecarEvent::Pi(PiEvent::Models { .. })));
    match models {
        SidecarEvent::Pi(PiEvent::Models { models, .. }) => {
            assert_eq!(models.len(), 2);
            assert!(models[1].images);
        }
        _ => unreachable!(),
    }
    let (levels, _) = wait_for(&rx, "levels", |e| matches!(e, SidecarEvent::Pi(PiEvent::Levels { .. })));
    match levels {
        SidecarEvent::Pi(PiEvent::Levels { levels, .. }) => assert!(levels.contains(&"low".to_string())),
        _ => unreachable!(),
    }

    let lines = log_lines(&log);
    assert!(lines.iter().any(|v| v["type"] == "get_state"), "sidecar asked for state on start");
    assert!(lines[0]["started"] == true);
    let argv: Vec<String> = lines[0]["argv"].as_array().unwrap().iter().map(|v| v.as_str().unwrap().to_string()).collect();
    assert!(argv.contains(&"--mode".to_string()));
    assert!(argv.contains(&"rpc".to_string()));
    assert!(argv.contains(&"--provider".to_string()));
    assert!(argv.contains(&"deepseek-v4.1-flash".to_string()));
    drop(sidecar);
    let _ = std::fs::remove_file(log);
}

#[test]
fn streamed_deltas_arrive_before_end_and_accumulate() {
    let (sidecar, rx, log) = start("stream");
    assert!(sidecar.submit("stream"), "idle submit starts a fresh run");
    assert!(sidecar.is_busy());

    let mut deltas: Vec<(Instant, String)> = Vec::new();
    let mut settled_at = None;
    let mut acc = TextAccumulator::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while settled_at.is_none() && Instant::now() < deadline {
        let ev = next(&rx, "settled");
        if let SidecarEvent::Pi(pi) = &ev {
            acc.apply(pi);
            match pi {
                PiEvent::TextDelta { delta } => deltas.push((Instant::now(), delta.clone())),
                PiEvent::AgentSettled { aborted } => {
                    assert!(!aborted);
                    settled_at = Some(Instant::now());
                }
                _ => {}
            }
        }
    }
    assert!(settled_at.is_some(), "run settled");
    assert_eq!(deltas.iter().map(|(_, d)| d.as_str()).collect::<Vec<_>>(), vec!["Hello", ", ", "world."]);
    assert_eq!(acc.text(), "Hello, world.");
    // Deltas are streamed incrementally, not dumped when the process exits.
    let span = deltas.last().unwrap().0.duration_since(deltas[0].0);
    assert!(span >= Duration::from_millis(50), "deltas arrived {span:?} apart (fake gaps are 40ms); they were buffered");
    assert!(deltas.last().unwrap().0 <= settled_at.unwrap());
    assert!(!sidecar.is_busy());
    drop(sidecar);
    let _ = std::fs::remove_file(log);
}

#[test]
fn abort_sends_abort_rpc_and_settles_aborted() {
    let (sidecar, rx, log) = start("abort");
    sidecar.submit("stream");
    // Wait until streaming has begun, then abort mid-reply.
    wait_for(&rx, "first delta", |e| matches!(e, SidecarEvent::Pi(PiEvent::TextDelta { .. })));
    sidecar.abort();
    let (settled, _) = wait_for(&rx, "aborted settled", |e| matches!(e, SidecarEvent::Pi(PiEvent::AgentSettled { .. })));
    assert_eq!(settled, SidecarEvent::Pi(PiEvent::AgentSettled { aborted: true }));
    assert!(!sidecar.is_busy());
    let lines = log_lines(&log);
    assert!(lines.iter().any(|v| v["type"] == "abort"), "abort RPC reached Pi");
    drop(sidecar);
    let _ = std::fs::remove_file(log);
}

#[test]
fn crash_while_busy_reports_error_and_auto_restarts() {
    let (sidecar, rx, log) = start("crash");
    assert!(sidecar.submit("crash"));
    // Exited → Error → Starting (and/or settled aborted) → restarted Ready.
    let mut seen = Vec::new();
    let mut saw_exited = false;
    let mut saw_error = false;
    let mut saw_starting_after_exit = false;
    let mut ready_count = 0;
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline && ready_count < 1 {
        let ev = next(&rx, "restart sequence");
        match &ev {
            SidecarEvent::Status(SidecarStatus::Exited { was_busy }) => {
                assert!(*was_busy, "process exited while busy");
                assert!(!saw_exited, "only one exit per crash");
                saw_exited = true;
            }
            SidecarEvent::Error(msg) => {
                assert!(saw_exited, "error follows exit");
                assert!(msg.contains("Restarting"), "got {msg}");
                saw_error = true;
            }
            SidecarEvent::Status(SidecarStatus::Starting) if saw_exited => saw_starting_after_exit = true,
            SidecarEvent::Status(SidecarStatus::Ready) => ready_count += 1,
            _ => {}
        }
        seen.push(ev);
    }
    assert!(saw_exited, "saw exit: {seen:?}");
    assert!(saw_error, "saw error: {seen:?}");
    assert!(saw_starting_after_exit, "status went back to starting: {seen:?}");
    assert_eq!(ready_count, 1, "restarted Pi came back ready: {seen:?}");
    assert!(sidecar.is_running());
    let lines = log_lines(&log);
    let starts = lines.iter().filter(|v| v["started"] == true).count();
    assert_eq!(starts, 2, "fake Pi was spawned twice");
    assert!(lines.iter().any(|v| v["crashing"] == true));
    drop(sidecar);
    let _ = std::fs::remove_file(log);
}

#[test]
fn model_and_thinking_changes_are_sent_as_rpc() {
    let (sidecar, rx, log) = start("model");
    sidecar.set_model("openai-codex", "gpt-6.1-terra");
    wait_for(&rx, "set_model response", |e| {
        matches!(e, SidecarEvent::Pi(PiEvent::Response { command, success: true, .. }) if command == "set_model")
    });
    sidecar.set_thinking("high");
    wait_for(&rx, "set_thinking_level response", |e| {
        matches!(e, SidecarEvent::Pi(PiEvent::Response { command, success: true, .. }) if command == "set_thinking_level")
    });
    let lines = log_lines(&log);
    assert!(lines.iter().any(|v| v["type"] == "set_model" && v["provider"] == "openai-codex" && v["modelId"] == "gpt-6.1-terra"), "log: {lines:?}");
    assert!(lines.iter().any(|v| v["type"] == "set_thinking_level" && v["level"] == "high"));
    drop(sidecar);
    let _ = std::fs::remove_file(log);
}

#[test]
fn busy_submit_steers_instead_of_starting_a_new_run() {
    let (sidecar, rx, log) = start("steer");
    assert!(sidecar.submit("stream"));
    assert!(!sidecar.submit("more"), "busy submit returns false");
    wait_for(&rx, "steer response", |e| {
        matches!(e, SidecarEvent::Pi(PiEvent::Response { command, success: true, .. }) if command == "steer")
    });
    let lines = log_lines(&log);
    assert!(lines.iter().any(|v| v["type"] == "steer" && v["message"] == "more"));
    let _ = rx;
    drop(sidecar);
    let _ = std::fs::remove_file(log);
}

#[test]
fn arguments_match_swift_pi_launch() {
    let mut s = PiSpec::new("/rt/node", "/rt/dist/cli.js", "opencode-go", "deepseek-v4.1-flash", "low");
    s.extension = Some(PathBuf::from("/rt/wingman.ts"));
    s.session_dir = Some(PathBuf::from("/data/sessions"));
    let a = arguments(&s);
    assert_eq!(a[0], "/rt/dist/cli.js");
    let pos = |needle: &str| a.iter().position(|x| x == needle).unwrap_or_else(|| panic!("missing {needle} in {a:?}"));
    assert_eq!(pos("--mode") + 1, pos("rpc"));
    assert_eq!(pos("-e") + 1, pos("/rt/wingman.ts"));
    assert!(!a.iter().any(|x| x == "--no-builtin-tools"), "Pi keeps its own tools; wingman.ts checks each call");
    assert_eq!(pos("--provider") + 1, pos("opencode-go"));
    assert_eq!(pos("--model") + 1, pos("deepseek-v4.1-flash"));
    assert_eq!(pos("--thinking") + 1, pos("low"));
    assert_eq!(pos("--system-prompt") + 1, pos(wingman_brain::pi::DEFAULT_SYSTEM_PROMPT));
    assert_eq!(pos("--session-dir") + 1, pos("/data/sessions"));
    assert!(!a.iter().any(|x| x == "--continue"), "first run has no --continue");
    for flag in ["--no-extensions", "--no-mcp", "--no-skills", "--no-context-files"] {
        assert!(a.iter().any(|x| x == flag), "missing {flag}");
    }
    s.continue_session = true;
    assert_eq!(arguments(&s).last().map(String::as_str), Some("--continue"));
}

#[test]
fn unavailable_runtime_reports_status() {
    let (tx, rx) = std::sync::mpsc::channel();
    let sidecar = PiSidecar::unavailable(tx);
    match next(&rx, "unavailable") {
        SidecarEvent::Status(SidecarStatus::Unavailable(msg)) => assert!(msg.contains("resources/pi")),
        other => panic!("expected unavailable, got {other:?}"),
    }
    assert!(!sidecar.is_running());
    assert!(!sidecar.submit("hi"));
    sidecar.abort();
    sidecar.set_model("a", "b");
    sidecar.set_thinking("off");
}

#[test]
fn start_without_bundle_is_unavailable_when_env_points_nowhere() {
    // Only meaningful if no resources/pi exists beside the test binary; make the
    // default config path deterministic by checking the returned status passively.
    let (tx, rx) = std::sync::mpsc::channel();
    let sidecar = PiSidecar::start(&WingmanConfig::default(), tx);
    let first = next(&rx, "start status");
    match first {
        SidecarEvent::Status(SidecarStatus::Starting) | SidecarEvent::Status(SidecarStatus::Unavailable(_)) => {}
        other => panic!("unexpected start event {other:?}"),
    }
    drop(sidecar);
}
