//! Exercise the real timing writer in a subprocess with a disposable home.
#![cfg(target_os = "macos")]
use std::{process::Command, time::{Duration, Instant}};
use wingman_hands::timing::{self, Event, Trace};

#[test]
fn isolated_timing_report() {
    if std::env::var_os("WINGMAN_TIMING_TEST_CHILD").is_some() {
        timing::init().unwrap();
        let trace = Trace::new(Instant::now());
        trace.mark(Event::Release);
        trace.mark(Event::SttStart);
        trace.mark(Event::SttDone);
        trace.activate();
        trace.mark(Event::PiSubmit);
        trace.mark(Event::AudioQueued);
        trace.mark(Event::ScreenStart);
        trace.mark(Event::ScreenDone);
        timing::step(|| {
            timing::input(Event::Click);
            timing::input(Event::Key);
            Ok::<_, ()>(())
        }).unwrap();
        timing::finish(Event::Done);
        let log = timing::current();
        assert!(log.is_none());
        let path = wingman_hands::logfile::log_path().with_file_name("timing.jsonl");
        for _ in 0..100 {
            let data = std::fs::read_to_string(&path).unwrap();
            if data.contains("\"done\"") {
                assert!(!data.contains("\"key\""));
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("writer did not record completion");
    }
    let home = std::env::temp_dir().join(format!("wingman-trace-{}-{}", std::process::id(), getrandom::u64().unwrap()));
    std::fs::create_dir_all(home.join("Library/Logs/Wingman")).unwrap();
    let status = Command::new(std::env::current_exe().unwrap())
        .env("HOME", &home).env("WINGMAN_TIMING_TEST_CHILD", "1").status().unwrap();
    assert!(status.success());
    let output = Command::new("python3").arg("../../scripts/timing.py").env("HOME", &home).output().unwrap();
    assert!(output.status.success());
    let report = String::from_utf8(output.stdout).unwrap();
    assert!(report.contains("click") && report.contains("done") && report.contains("n=1"), "{report}");
    std::fs::remove_dir_all(home).unwrap();
}
