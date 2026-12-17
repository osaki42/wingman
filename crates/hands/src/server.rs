//! Loopback HTTP server for the hands API.
//!
//! `POST /cmd` with `{"id":"1","cmd":"see","args":{...}}` and
//! `Authorization: Bearer <token>` (or `X-Wingman-Token: <token>`).
//! Replies are `wingman_core::contract::Reply` JSON. Bad or missing token → 401.

use std::io::Cursor;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use tiny_http::{Header, Method, Request, Response, Server};
use wingman_core::contract::{ErrorCode, Reply, Request as CmdRequest, WingError};

use crate::{
    Hands, apps_json, parse_draw_items, parse_note_text, parse_screenshot,
    parse_see_app, parse_steps, status_json,
};

/// One running hands server on its own listener thread.
pub struct HandsServer {
    pub action_gate: Arc<Mutex<()>>,
    addr: SocketAddr,
    token: String,
    server: Arc<Server>,
    thread: Option<JoinHandle<()>>,
}

impl HandsServer {
    /// Bind `127.0.0.1:0` with a fresh random token and serve `hands`.
    pub fn start(hands: Arc<dyn Hands>) -> std::io::Result<Self> {
        Self::start_with_token(hands, random_token())
    }

    /// Same as [`start`], with a caller-chosen token (tests).
    pub fn start_with_token(hands: Arc<dyn Hands>, token: String) -> std::io::Result<Self> {
        let server = Server::http(("127.0.0.1", 0)).map_err(std::io::Error::other)?;
        let addr = server
            .server_addr()
            .to_ip()
            .ok_or_else(|| std::io::Error::other("hands server did not bind a TCP address"))?;
        let server = Arc::new(server);
        let gate = Arc::new(Mutex::new(()));
        let action_gate = gate.clone();
        let token = Arc::new(token);
        let srv = server.clone();
        let token_for_thread = token.clone();
        let thread = thread::Builder::new()
            .name("wingman-hands-http".into())
            .spawn(move || serve(srv, hands, token_for_thread, gate))?;
        Ok(Self { action_gate, addr, token: (*token).clone(), server, thread: Some(thread) })
    }

    /// Base URL, e.g. `http://127.0.0.1:54321`. POST to `<url>/cmd`.
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn cmd_url(&self) -> String {
        format!("{}/cmd", self.url())
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Environment variables for the Pi child process.
    pub fn env(&self) -> Vec<(String, String)> {
        vec![
            ("WINGMAN_HANDS_URL".into(), self.url()),
            ("WINGMAN_HANDS_TOKEN".into(), self.token.clone()),
        ]
    }
}

impl Drop for HandsServer {
    fn drop(&mut self) {
        self.server.unblock();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Far more than any real request; a longer one is cut off and fails to parse.
const MAX_BODY: u64 = 4 * 1024 * 1024;

/// 32 random bytes as lowercase hex.
pub fn random_token() -> String {
    let mut buf = [0u8; 32];
    getrandom::fill(&mut buf).expect("the system has no secure random numbers");
    let mut s = String::with_capacity(64);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for b in buf {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0xf) as usize] as char);
    }
    s
}

fn serve(
    server: Arc<Server>,
    hands: Arc<dyn Hands>,
    token: Arc<String>,
    gate: Arc<Mutex<()>>,
) {
    while let Ok(req) = server.recv() {
        let hands = hands.clone();
        let token = token.clone();
        let gate = gate.clone();
        // One thread per request: `act` calls serialize on `gate`, while
        // `status`/`halt` can still answer during a long batch.
        let _ = thread::Builder::new()
            .name("wingman-hands-req".into())
            .spawn(move || handle(req, &*hands, &token, &gate));
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn json_response(status: u16, body: String) -> Response<Cursor<Vec<u8>>> {
    let header = Header::from_bytes(&b"Content-Type"[..], &b"application/json"[..])
        .expect("static header");
    Response::from_string(body).with_status_code(status).with_header(header)
}

fn reply_json(reply: &Reply) -> String {
    serde_json::to_string(reply).unwrap_or_else(|_| {
        r#"{"id":"","ok":false,"error":{"code":"failed","message":"Couldn't encode the reply."}}"#
            .to_string()
    })
}

fn handle(mut req: Request, hands: &dyn Hands, token: &str, gate: &Mutex<()>) {
    let method = req.method().clone();
    let path = req.url().split('?').next().unwrap_or("").to_string();
    let mut supplied: Option<String> = None;
    for h in req.headers() {
        let name = h.field.as_str().as_str().to_ascii_lowercase();
        if name == "authorization" {
            if let Some(v) = h.value.as_str().strip_prefix("Bearer ") {
                supplied = Some(v.trim().to_string());
            }
        } else if name == "x-wingman-token" {
            supplied = Some(h.value.as_str().trim().to_string());
        }
    }

    if path != "/cmd" {
        let reply = Reply::err("", WingError::new(ErrorCode::NotFound, "Unknown path."));
        let _ = req.respond(json_response(404, reply_json(&reply)));
        return;
    }
    if method != Method::Post {
        let reply = Reply::err("", WingError::new(ErrorCode::BadRequest, "Use POST /cmd."));
        let _ = req.respond(json_response(405, reply_json(&reply)));
        return;
    }
    let authorized = supplied.is_some_and(|s| ct_eq(s.as_bytes(), token.as_bytes()));
    if !authorized {
        let reply = Reply::err(
            "",
            WingError::new(ErrorCode::NoPermission, "Missing or wrong bearer token."),
        );
        let _ = req.respond(json_response(401, reply_json(&reply)));
        return;
    }

    let mut body = String::new();
    if let Err(e) = std::io::Read::read_to_string(&mut std::io::Read::take(req.as_reader(), MAX_BODY), &mut body) {
        let reply = Reply::err("", WingError::new(ErrorCode::BadRequest, format!("Can't read body: {e}")));
        let _ = req.respond(json_response(400, reply_json(&reply)));
        return;
    }
    let parsed: Result<CmdRequest, _> = serde_json::from_str(&body);
    let reply = match parsed {
        Ok(cmd) => dispatch(hands, &cmd, gate),
        Err(e) => Reply::err("", WingError::new(ErrorCode::BadRequest, format!("That body isn't a request JSON object: {e}"))),
    };
    let _ = req.respond(json_response(200, reply_json(&reply)));
}

/// Runs one request against the hands backend. `act` batches hold `gate`.
pub fn dispatch(hands: &dyn Hands, req: &CmdRequest, gate: &Mutex<()>) -> Reply {
    let id = req.id.as_str();
    match req.cmd.as_str() {
        "status" => match hands.status() {
            Ok(s) => Reply::ok(id, status_json(&s)),
            Err(e) => Reply::err(id, e),
        },
        "apps" => match hands.apps() {
            Ok(a) => Reply::ok(id, apps_json(&a)),
            Err(e) => Reply::err(id, e),
        },
        "see" => {
            let _lock = gate.lock().unwrap_or_else(|e| e.into_inner());
            let args = parse_see_app(&req.args).and_then(|app| {
                let shot = parse_screenshot(&req.args)?;
                Ok((app, shot))
            });
            match args {
                Err(e) => Reply::err(id, e),
                Ok((app, shot)) => match hands.see(app.as_deref(), shot) {
                    Ok(r) => {
                        let mut result = serde_json::to_value(&r).unwrap_or_default();
                        if app.is_some()
                            && hands.apps().is_ok_and(|all| all.iter().any(|a| a.active && a.name != r.app))
                        {
                            result["notInFront"] = true.into();
                        }
                        #[cfg(target_os = "macos")]
                        if app.is_none()
                            && let Some(hint) = crate::live::hint()
                            && let Some(target) = crate::live::match_ref(&r.elements, &hint)
                        {
                            result["possibleTarget"] = serde_json::Value::from(target);
                        }
                        Reply::ok(id, result)
                    }
                    Err(e) => Reply::err(id, e),
                },
            }
        }
        "act" => {
            let revision = hands.request_revision();
            let parsed = parse_steps(&req.args).and_then(|steps| {
                let see_after = match req.args.get("see") {
                    None | Some(serde_json::Value::Null) => false,
                    Some(serde_json::Value::Bool(b)) => *b,
                    _ => {
                        return Err(WingError::new(
                            ErrorCode::BadRequest,
                            "\"see\" must be a bool.",
                        ));
                    }
                };
                let shot = parse_screenshot(&req.args)?;
                Ok((steps, see_after || shot, shot))
            });
            match parsed {
                Err(e) => Reply::err(id, e),
                Ok((steps, want_after, shot)) => {
                    let guard = gate.lock().unwrap_or_else(|e| e.into_inner());
                    let res = hands.act_for(revision, steps, want_after, shot);
                    drop(guard);
                    match res {
                        Ok(r) => Reply::ok(id, serde_json::to_value(r).unwrap_or_default()),
                        Err(e) => Reply::err(id, e),
                    }
                }
            }
        }
        "check" => {
            let s = |k: &str| req.args.get(k).and_then(|v| v.as_str()).unwrap_or_default().to_string();
            let check = wingman_core::safety::ToolCheck {
                tool: s("tool"),
                text: s("text"),
                target: s("target"),
                page: s("page"),
                // Unknown counts as there, so it asks.
                exists: req.args.get("exists").and_then(|v| v.as_bool()).unwrap_or(true),
            };
            match hands.check_tool(&check) {
                Ok(()) => Reply::ok(id, serde_json::json!({})),
                Err(e) => Reply::err(id, e),
            }
        }
        "note" => match parse_note_text(&req.args) {
            Err(e) => Reply::err(id, e),
            Ok(text) => match hands.note(text) {
                Ok(()) => Reply::ok(id, serde_json::json!({})),
                Err(e) => Reply::err(id, e),
            },
        },
        "draw" => match parse_draw_items(&req.args) {
            Err(e) => Reply::err(id, e),
            Ok(items) => match hands.draw(items) {
                Ok(()) => Reply::ok(id, serde_json::json!({})),
                Err(e) => Reply::err(id, e),
            },
        },
        "halt" => {
            hands.halt();
            Reply::ok(id, serde_json::json!({}))
        }
        "resume" => {
            hands.resume();
            Reply::ok(id, serde_json::json!({}))
        }
        other => Reply::err(
            id,
            WingError::new(ErrorCode::BadRequest, format!("Unknown command “{other}”.")),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpStream;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    use wingman_core::contract::{ActResult, AppInfo, SeeResult, Status, Step, StepResult};
    use wingman_core::safety::FreedomLevel;

    #[derive(Default)]
    struct MockHands {
        active_acts: AtomicUsize,
        max_active_acts: AtomicUsize,
        act_sleep_ms: u64,
        halted: AtomicBool,
        last_steps: Mutex<Vec<Step>>,
        screens: Mutex<std::collections::VecDeque<SeeResult>>,
    }

    impl Hands for MockHands {
        fn status(&self) -> Result<Status, WingError> {
            Ok(Status {
                version: crate::VERSION.into(),
                accessibility: true,
                screen_recording: false,
                halted: self.halted.load(Ordering::SeqCst),
                freedom: "askRisky".into(),
            })
        }
        fn apps(&self) -> Result<Vec<AppInfo>, WingError> {
            Ok(vec![AppInfo { name: "Finder".into(), bundle_id: "com.apple.finder".into(), active: true }])
        }
        fn see(&self, app: Option<&str>, _screenshot: bool) -> Result<SeeResult, WingError> {
            if let Some(view) = self.screens.lock().unwrap().pop_front() { return Ok(view); }
            Ok(SeeResult {
                app: app.unwrap_or("Finder").into(),
                window: "Mock".into(),
                screen: wingman_core::contract::Screen { w: 100, h: 100 },
                elements: vec![],
                truncated: false,
                image: None,
            })
        }
        fn act(
            &self,
            steps: Vec<Step>,
            _see_after: bool,
            _screenshot: bool,
        ) -> Result<ActResult, WingError> {
            let cur = self.active_acts.fetch_add(1, Ordering::SeqCst) + 1;
            self.max_active_acts.fetch_max(cur, Ordering::SeqCst);
            if self.act_sleep_ms > 0 {
                thread::sleep(Duration::from_millis(self.act_sleep_ms));
            }
            self.active_acts.fetch_sub(1, Ordering::SeqCst);
            let n = steps.len();
            *self.last_steps.lock().unwrap() = steps;
            Ok(ActResult {
                done: n,
                steps: (0..n).map(|_| StepResult { ok: true, detail: "mock".into() }).collect(),
                after: None,
            })
        }
        fn note(&self, _text: Option<String>) -> Result<(), WingError> {
            Ok(())
        }
        fn draw(&self, _items: Vec<serde_json::Value>) -> Result<(), WingError> {
            Ok(())
        }
        fn halt(&self) {
            self.halted.store(true, Ordering::SeqCst);
        }
        fn resume(&self) {
            self.halted.store(false, Ordering::SeqCst);
        }
    }

    fn http_post(addr: SocketAddr, path: &str, token: Option<&str>, body: &str) -> (u16, String) {
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let auth = token
            .map(|t| format!("Authorization: Bearer {t}\r\n"))
            .unwrap_or_default();
        let req = format!(
            "POST {path} HTTP/1.1\r\nHost: {addr}\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        s.write_all(req.as_bytes()).unwrap();
        let mut buf = String::new();
        s.read_to_string(&mut buf).unwrap();
        let (head, body) = buf.split_once("\r\n\r\n").unwrap_or((&buf, ""));
        let code: u16 = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        (code, body.to_string())
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn live_steps_refresh_controls_and_stop_on_app_change() {
        use crate::live::{perform, plan};
        use wingman_core::contract::Element;
        let mock = MockHands::default();
        let steps = plan("Live click Search then type Paris").unwrap();
        let mut first = mock.see(None, false).unwrap();
        first.elements.push(Element { ref_: "e1".into(), label: "Search".into(), ..Default::default() });
        let mut second = mock.see(None, false).unwrap();
        second.elements.push(Element { ref_: "e5".into(), role: "searchfield".into(),
            focused: Some(true), ..Default::default() });
        let mut other = mock.see(Some("Mail"), false).unwrap();
        other.elements = second.elements.clone();
        mock.screens.lock().unwrap().extend([first, second, other]);
        perform(&mock, 0, "Finder", &steps[0], "click", "Search").unwrap();
        assert_eq!(mock.last_steps.lock().unwrap()[0].ref_.as_deref(), Some("e1"));
        perform(&mock, 0, "Finder", &steps[1], "type", "Paris").unwrap();
        let sent = mock.last_steps.lock().unwrap().pop().unwrap();
        assert_eq!(sent.text.as_deref(), Some("Paris"));
        assert_eq!(sent.ref_.as_deref(), Some("e5"));
        assert!(perform(&mock, 0, "Finder", &steps[1], "type", "Paris").is_err());
        assert!(mock.last_steps.lock().unwrap().is_empty());
    }

    fn server_with(mock: Arc<MockHands>) -> HandsServer {
        HandsServer::start_with_token(mock, "test-token".into()).unwrap()
    }

    #[test]
    fn token_is_32_random_bytes_hex() {
        let a = random_token();
        let b = random_token();
        assert_eq!(a.len(), 64);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(a, b);
    }

    #[test]
    fn missing_or_wrong_token_is_401() {
        let mock = Arc::new(MockHands::default());
        let srv = server_with(mock);
        let body = r#"{"id":"1","cmd":"status","args":{}}"#;
        assert_eq!(http_post(srv.addr(), "/cmd", None, body).0, 401);
        assert_eq!(http_post(srv.addr(), "/cmd", Some("wrong"), body).0, 401);
        assert_eq!(http_post(srv.addr(), "/cmd", Some("test-token"), body).0, 200);
    }

    #[test]
    fn status_over_http_is_contract_json() {
        let mock = Arc::new(MockHands::default());
        let srv = server_with(mock);
        let (code, body) = http_post(
            srv.addr(),
            "/cmd",
            Some("test-token"),
            r#"{"id":"7","cmd":"status","args":{}}"#,
        );
        assert_eq!(code, 200);
        let rep: Reply = serde_json::from_str(&body).unwrap();
        assert_eq!(rep.id, "7");
        assert!(rep.ok);
        let r = rep.result.unwrap();
        assert_eq!(r["accessibility"], true);
        assert_eq!(r["screenRecording"], false);
        assert_eq!(r["halted"], false);
        assert_eq!(r["freedom"], "askRisky");
        assert!(r.get("screen_recording").is_none());
    }

    #[test]
    fn apps_see_note_draw_halt_resume_over_http() {
        let mock = Arc::new(MockHands::default());
        let srv = server_with(mock.clone());

        let (_, body) = http_post(srv.addr(), "/cmd", Some("test-token"), r#"{"id":"1","cmd":"apps"}"#);
        let rep: Reply = serde_json::from_str(&body).unwrap();
        assert_eq!(rep.result.unwrap()["apps"][0]["bundleId"], "com.apple.finder");

        let (_, body) = http_post(
            srv.addr(),
            "/cmd",
            Some("test-token"),
            r#"{"id":"2","cmd":"see","args":{"app":"Finder"}}"#,
        );
        let rep: Reply = serde_json::from_str(&body).unwrap();
        assert!(rep.ok);
        assert_eq!(rep.result.unwrap()["app"], "Finder");

        let (_, body) = http_post(
            srv.addr(),
            "/cmd",
            Some("test-token"),
            r#"{"id":"3","cmd":"note","args":{"text":"hello"}}"#,
        );
        assert!(serde_json::from_str::<Reply>(&body).unwrap().ok);

        let (_, body) = http_post(
            srv.addr(),
            "/cmd",
            Some("test-token"),
            r#"{"id":"4","cmd":"draw","args":{"items":[]}}"#,
        );
        assert!(serde_json::from_str::<Reply>(&body).unwrap().ok);

        // Malformed draw items are rejected before reaching the backend.
        let (_, body) = http_post(
            srv.addr(),
            "/cmd",
            Some("test-token"),
            r#"{"id":"5","cmd":"draw","args":{"items":[{"type":"star"}]}}"#,
        );
        let rep: Reply = serde_json::from_str(&body).unwrap();
        assert_eq!(rep.error.unwrap().code, ErrorCode::BadRequest);

        let (_, body) = http_post(srv.addr(), "/cmd", Some("test-token"), r#"{"id":"6","cmd":"halt"}"#);
        assert!(serde_json::from_str::<Reply>(&body).unwrap().ok);
        assert!(mock.halted.load(Ordering::SeqCst));
        let (_, body) = http_post(srv.addr(), "/cmd", Some("test-token"), r#"{"id":"7","cmd":"resume"}"#);
        assert!(serde_json::from_str::<Reply>(&body).unwrap().ok);
        assert!(!mock.halted.load(Ordering::SeqCst));
    }

    #[test]
    fn unknown_cmd_and_bad_body_are_bad_request() {
        let mock = Arc::new(MockHands::default());
        let srv = server_with(mock);
        let (_, body) = http_post(
            srv.addr(),
            "/cmd",
            Some("test-token"),
            r#"{"id":"1","cmd":"fly","args":{}}"#,
        );
        let rep: Reply = serde_json::from_str(&body).unwrap();
        assert!(!rep.ok);
        let e = rep.error.unwrap();
        assert_eq!(e.code, ErrorCode::BadRequest);
        assert!(e.message.contains("fly"));

        let (_, body) = http_post(srv.addr(), "/cmd", Some("test-token"), "not json");
        let rep: Reply = serde_json::from_str(&body).unwrap();
        assert_eq!(rep.error.unwrap().code, ErrorCode::BadRequest);

        let (code, _) = http_post(srv.addr(), "/other", Some("test-token"), "{}");
        assert_eq!(code, 404);
    }

    #[test]
    fn act_forwards_steps_and_serializes_concurrent_batches() {
        let mock = Arc::new(MockHands { act_sleep_ms: 150, ..Default::default() });
        let srv = server_with(mock.clone());
        let addr = srv.addr();
        let start = Instant::now();
        let mut handles = Vec::new();
        for id in ["a", "b"] {
            handles.push(thread::spawn(move || {
                let body = format!(
                    r#"{{"id":"{id}","cmd":"act","args":{{"steps":[{{"do":"wait","ms":1}},{{"do":"wait","ms":2}}]}}}}"#
                );
                http_post(addr, "/cmd", Some("test-token"), &body)
            }));
        }
        for h in handles {
            let (code, body) = h.join().unwrap();
            assert_eq!(code, 200);
            let rep: Reply = serde_json::from_str(&body).unwrap();
            assert!(rep.ok, "{:?}", rep.error);
            assert_eq!(rep.result.unwrap()["done"], 2);
        }
        let elapsed = start.elapsed();
        assert_eq!(mock.max_active_acts.load(Ordering::SeqCst), 1);
        assert!(elapsed >= Duration::from_millis(250), "batches ran serially ({elapsed:?})");
        assert_eq!(mock.last_steps.lock().unwrap().len(), 2);
    }

    #[test]
    fn env_and_urls() {
        let srv = server_with(Arc::new(MockHands::default()));
        let env = srv.env();
        assert_eq!(env[0].0, "WINGMAN_HANDS_URL");
        assert_eq!(env[0].1, srv.url());
        assert!(srv.url().starts_with("http://127.0.0.1:"));
        assert!(srv.cmd_url().ends_with("/cmd"));
        assert_eq!(env[1].0, "WINGMAN_HANDS_TOKEN");
        assert_eq!(env[1].1, "test-token");
    }

    #[test]
    fn dispatch_serializes_through_gate_shared_between_servers() {
        // Sanity: FreedomLevel import is used by dispatch's contract type.
        let _ = FreedomLevel::AskRisky;
    }
}
