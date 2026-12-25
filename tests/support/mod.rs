use std::collections::HashMap;
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst},
};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{
    Query, State, WebSocketUpgrade,
    ws::{Message, WebSocket},
};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::process::Command;
use tokio::time::{sleep, timeout};
use zip::{ZipWriter, write::SimpleFileOptions};

const TOKEN: &str = "mock+token&=";
pub const EMAIL: &str = "student@courseworks.example.edu";

#[derive(Default)]
pub struct Server {
    calls: Mutex<Vec<(String, Value)>>,
    replies: Mutex<HashMap<String, (StatusCode, Value)>>,
    pub polls: AtomicUsize,
    pub busy: AtomicBool,
    pub multi: AtomicBool,
    pub hang: AtomicBool,
    pub idle: AtomicBool,
    pub failure: AtomicBool,
    pub command: Mutex<Option<String>>,
    pub zip: Mutex<Vec<u8>>,
}

pub struct Fixture {
    pub server: Arc<Server>,
    pub url: String,
    pub dir: TempDir,
    pub config: PathBuf,
}

impl Fixture {
    pub async fn start() -> Self {
        let dir = TempDir::new_in(Path::new(env!("CARGO_MANIFEST_DIR")).join("target")).unwrap();
        let server = Arc::new(Server::default());
        let app = Router::new()
            .route("/api/workspace/lab/presence", get(ws))
            .route("/api/workspace/lab/terminal", get(ws))
            .route("/api/workspace/lab/vnc", get(ws))
            .fallback(http)
            .with_state(server.clone());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let config = dir.path().join("config.json");
        Self {
            server,
            url,
            dir,
            config,
        }
    }

    pub fn cli(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_cw"));
        cmd.current_dir(self.dir.path())
            .kill_on_drop(true)
            .env_remove("CW_TOKEN")
            .env_remove("CW_URL")
            .arg("--config")
            .arg(&self.config)
            .args(args);
        cmd
    }

    pub fn auth(&self, args: &[&str]) -> Command {
        let mut cmd = self.cli(args);
        cmd.env("CW_URL", &self.url).env("CW_TOKEN", TOKEN);
        cmd
    }

    pub async fn output(&self, args: &[&str]) -> Output {
        timeout(
            Duration::from_secs(10),
            self.auth(args).stdin(Stdio::null()).output(),
        )
        .await
        .expect("CLI hung")
        .unwrap()
    }

    pub async fn json(&self, args: &[&str]) -> Value {
        let mut args = args.to_owned();
        args.push("--json");
        let out = self.output(&args).await;
        success(&out);
        parse(&out)
    }

    pub fn saved(&self) -> Value {
        serde_json::from_slice(&std::fs::read(&self.config).unwrap()).unwrap()
    }

    pub fn calls(&self) -> Vec<String> {
        self.server
            .calls
            .lock()
            .unwrap()
            .iter()
            .map(|(path, _)| path.clone())
            .collect()
    }

    pub fn body(&self, path: &str) -> Value {
        self.server
            .calls
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(p, _)| p == path)
            .unwrap()
            .1
            .clone()
    }

    pub async fn wait_for(&self, path: &str) {
        timeout(Duration::from_secs(5), async {
            while !self.calls().iter().any(|call| call == path) {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("missing {path}: {:?}", self.calls()));
    }
}

pub fn success(out: &Output) {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

pub fn parse(out: &Output) -> Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("invalid JSON: {out:?}"))
}

pub async fn with_input(mut cmd: Command, data: &str) -> Output {
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(data.as_bytes())
        .await
        .unwrap();
    timeout(Duration::from_secs(10), child.wait_with_output())
        .await
        .unwrap()
        .unwrap()
}

pub fn archive(files: &[(&str, &str)]) -> Vec<u8> {
    let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
    let options = SimpleFileOptions::default();
    for (name, data) in files {
        if name.ends_with('/') {
            writer.add_directory(*name, options).unwrap();
        } else if *data == "<symlink>" {
            writer.add_symlink(name, "../outside", options).unwrap();
        } else {
            writer.start_file(name, options).unwrap();
            writer.write_all(data.as_bytes()).unwrap();
        }
    }
    writer.finish().unwrap().into_inner()
}

impl Server {
    pub fn reply(&self, call: &str, code: u16, body: Value) {
        self.replies
            .lock()
            .unwrap()
            .insert(call.to_owned(), (StatusCode::from_u16(code).unwrap(), body));
    }

    fn record(&self, call: String, body: Value) {
        self.calls.lock().unwrap().push((call, body));
    }
}

async fn http(
    State(s): State<Arc<Server>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let path = format!("{method} {}", uri.path());
    let body: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    s.record(path.clone(), body.clone());
    if uri.path() == "/api/health" {
        assert!(!headers.contains_key("authorization"));
    }
    if !matches!(uri.path(), "/api/auth/login" | "/api/health")
        && headers.get("authorization").and_then(|h| h.to_str().ok()) != Some("Bearer mock+token&=")
    {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({"message":"bad auth"})),
        )
            .into_response();
    }
    if let Some((status, value)) = s.replies.lock().unwrap().get(&path).cloned() {
        return (status, Json(value)).into_response();
    }
    if s.hang.load(SeqCst)
        && matches!(
            path.as_str(),
            "POST /api/agent/runs/r1/build"
                | "POST /api/agent/runs/r1/qemu-smoke"
                | "GET /api/workspace/export.zip"
        )
    {
        std::future::pending::<()>().await;
    }
    let user = json!({"id":"u2","email":EMAIL,"role":"student","className":"OS"});
    let profile = json!({"id":"profile1","name":"Personal","model":"example-model","level":"high",
        "baseUrl":"https://courseworks.example.edu/provider","apiKeyMasked":"***abc","selected":true});
    let result = match path.as_str() {
        "GET /api/health" => json!({"ok":true}),
        "POST /api/auth/logout" => return StatusCode::NO_CONTENT.into_response(),
        "GET /api/ai/settings" => {
            json!({"settings":{"model":profile["model"],"baseUrl":profile["baseUrl"],
            "configured":true,"temperature":0.0,"contextWindowTokens":8192,"reasoningEffort":"high",
            "reasoningEffortOptions":["low","medium","high"],"managedByClass":false,"apiKeyMasked":"***abc"}})
        }
        "PUT /api/ai/settings" => {
            json!({"settings":{"configured":true,"reasoningEffort":body["reasoningEffort"],"model":body["model"]}})
        }
        "GET /api/ai/profiles" => json!({"profiles":[profile]}),
        "POST /api/ai/profiles/profile1/select" => json!({"profile":profile}),
        "POST /api/ai/profiles/test" => json!({"message":"Courseworks 后端连接成功。"}),
        "GET /api/ai/class-provider" | "POST /api/ai/class-provider/select" => json!({
            "currentClass":{"className":"OS","invitationCode":"private-fixture"},
            "assignment":{"profileName":"Class AI","enforced":false,"quotaStatus":{
                "usageDate":"2026-01-01","usedTokens":25,"dailyTokenLimit":100,"remainingTokens":75}}}),
        "POST /api/agent/build-runs/build1/analyze" => {
            json!({"buildRun":{"id":"build1","analysisMarkdown":"# Build analysis"}})
        }
        "POST /api/agent/qemu-smoke-runs/smoke1/analyze" => {
            json!({"qemuSmokeRun":{"id":"smoke1","analysisMarkdown":"# Smoke analysis"}})
        }
        "POST /api/auth/login" => {
            assert!(!headers.contains_key("authorization"));
            if s.multi.load(SeqCst) && body["accountId"] != "u2" {
                json!({"requiresAccountSelection":true,"accounts":[
                    {"id":"u1","role":"ta","name":"TA"},{"id":"u2","role":"student","className":"OS"}]})
            } else {
                json!({"user":user,"token":TOKEN})
            }
        }
        "GET /api/auth/me" => user,
        "GET /api/workspace/status" => json!({"workspace":{"status":"not_created"}}),
        "POST /api/workspace/initialize" => json!({"workspace":{"status":"ready"}}),
        "GET /api/workspace/uploads" => json!({"uploads":[]}),
        "POST /api/workspace/uploads" => json!({"uploads":[{"id":"upload1"},{"id":"upload2"}]}),
        "GET /api/agent/runs" => {
            let status = if s.busy.load(SeqCst) {
                "planning"
            } else {
                "completed"
            };
            json!({"runs":[{"id":"latest","status":status},{"id":"older","status":"completed"}]})
        }
        "POST /api/agent/runs" => json!({"run":{"id":"r1","status":"created"}}),
        "GET /api/agent/runs/r1" => {
            let count = s.polls.fetch_add(1, SeqCst);
            if count < 2 || s.hang.load(SeqCst) {
                json!({"run":{"id":"r1","status":"planning","finishedAt":null}})
            } else {
                json!({"run":{"id":"r1","status":"completed","finalAnswerMarkdown":"# Done","finishedAt":"now",
                    "buildRuns":[{"id":"build1"},{"id":"older"}],"qemuSmokeRuns":[{"id":"smoke1"}]}})
            }
        }
        "GET /api/agent/runs/r1/trace" => {
            let mut events = vec![
                json!({"id":"e1","stepName":"read_file","stepStatus":"running","inputSummaryMarkdown":"plan starts"}),
            ];
            if s.polls.load(SeqCst) >= 3 {
                events.push(json!({"id":"e2","stepName":"edit","stepStatus":"success","outputSummaryMarkdown":"patch done"}));
            }
            json!({"trace":events})
        }
        "POST /api/agent/runs/r1/stop" => json!({"run":{"id":"r1","status":"cancelled"}}),
        "POST /api/agent/runs/r1/build" | "POST /api/agent/runs/latest/build" => {
            let status = if s.failure.load(SeqCst) {
                "failed"
            } else {
                "success"
            };
            json!({"buildRun":{"status":status}})
        }
        "POST /api/agent/runs/r1/qemu-smoke" => json!({"qemuSmokeRun":{"status":"success"}}),
        "GET /api/agent/chat-sessions" => json!({"chat":{"history":[]}}),
        "GET /api/agent/chat-sessions/context-usage" => json!({"contextUsage":{"tokens":13}}),
        "GET /api/agent/course-task" => json!({"courseTask":{"name":"lab"}}),
        "POST /api/agent/chat-sessions/compact" => json!({"compact":{"ok":true}}),
        "GET /api/agent/checkpoints" => json!({"checkpoints":[{"id":"checkpoint1"}]}),
        "POST /api/agent/checkpoints/restore" => json!({"checkpoint":{"id":body["checkpointId"]}}),
        "GET /api/workspace/tree" => {
            json!({"tree":[{"path":"dir","type":"directory","children":[{"type":"file","path":"dir/f"}]}]})
        }
        "GET /api/workspace/file" => json!({"path":uri.query(),"content":"plain text"}),
        "GET /api/workspace/export.zip" => return s.zip.lock().unwrap().clone().into_response(),
        "POST /api/workspace/lab/open" => {
            let status = if s.idle.load(SeqCst) {
                "idle"
            } else {
                "running"
            };
            json!({"session":{"runId":"initial","status":status}})
        }
        "POST /api/workspace/lab/start" => {
            json!({"session":{"runId":"started","status":"running"}})
        }
        "POST /api/workspace/lab/shells" => {
            json!({"session":{"runId":"ws:shell:1","status":"running"}})
        }
        "DELETE /api/workspace/lab/shells/ws:shell:1" => json!({"session":{"status":"stopped"}}),
        _ => return (StatusCode::NOT_FOUND, Json(json!({"message":path}))).into_response(),
    };
    Json(result).into_response()
}

async fn ws(
    State(s): State<Arc<Server>>,
    uri: Uri,
    query: Query<HashMap<String, String>>,
    upgrade: WebSocketUpgrade,
) -> Response {
    assert_eq!(query.get("token").unwrap(), TOKEN);
    let id = query.get("sessionId").cloned();
    let channel = uri.path().rsplit('/').next().unwrap().to_owned();
    s.record(format!("WS {channel}"), json!(id));
    upgrade.on_upgrade(move |mut socket| async move {
        match channel.as_str() {
            "presence" => {
                assert_eq!(id, None);
                send(&mut socket, json!({"type":"connected"})).await;
                socket.send(Message::Ping(vec![42].into())).await.unwrap();
                while let Some(Ok(msg)) = socket.recv().await {
                    match msg {
                        Message::Text(text)
                            if serde_json::from_str::<Value>(&text).unwrap()["type"] == "exit" =>
                        {
                            s.record("presence exit".into(), Value::Null);
                            break;
                        }
                        Message::Pong(_) => s.record("presence pong".into(), Value::Null),
                        _ => (),
                    }
                }
            }
            "terminal" => terminal(socket, s, id).await,
            "vnc" => {
                socket
                    .send(Message::Binary(vec![0, 255, 1].into()))
                    .await
                    .unwrap();
                while let Some(Ok(Message::Binary(data))) = socket.recv().await {
                    socket.send(Message::Binary(data)).await.unwrap();
                }
            }
            _ => unreachable!(),
        }
    })
}

async fn send(socket: &mut WebSocket, data: Value) {
    socket
        .send(Message::Text(data.to_string().into()))
        .await
        .unwrap();
}

async fn terminal(mut socket: WebSocket, s: Arc<Server>, id: Option<String>) {
    assert_eq!(id.as_deref(), Some("ws:shell:1"));
    send(
        &mut socket,
        json!({"type":"snapshot","session":{"status":"running","output":"bash$ "}}),
    )
    .await;
    while let Some(Ok(Message::Text(text))) = socket.recv().await {
        let input: Value = serde_json::from_str(&text).unwrap();
        if input["type"] == "resize" {
            s.record("resize".into(), input);
            continue;
        }
        assert_eq!(input["type"], "input");
        let script = input["data"].as_str().unwrap();
        s.record("input".into(), input.clone());
        if s.hang.load(SeqCst) {
            continue;
        }
        if s.failure.load(SeqCst) {
            send(
                &mut socket,
                json!({"type":"error","message":"lab is unavailable"}),
            )
            .await;
            continue;
        }
        let expected = s.command.lock().unwrap().clone();
        if let Some(expected) = expected {
            // Only execute the known, harmless test fixture through the mock shell.
            use base64::{Engine, engine::general_purpose::STANDARD};
            assert!(script.contains(&STANDARD.encode(&expected)));
            let out = Command::new("bash")
                .arg("--noprofile")
                .arg("--norc")
                .arg("-c")
                .arg(script.trim_end())
                .output()
                .await
                .unwrap();
            success(&out);
            let text = String::from_utf8(out.stdout).unwrap().replace('\n', "\r\n");
            let echo = format!("{script}\r\n{text}$ ");
            for fragment in echo.as_bytes().chunks(11) {
                let value = String::from_utf8(fragment.to_vec()).unwrap();
                send(&mut socket, json!({"type":"output","data":value})).await;
            }
        } else {
            send(&mut socket, json!({"type":"output","data":"shell data"})).await;
            send(
                &mut socket,
                json!({"type":"status","session":{"status":"stopped","exitCode":0}}),
            )
            .await;
        }
    }
}
