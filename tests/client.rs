mod support;

use serde_json::{Value, json};
use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::Ordering::SeqCst;
use std::time::Duration;
use support::*;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::timeout;

#[tokio::test]
async fn single_login_and_workspace() {
    let f = Fixture::start().await;
    let args = [
        "login",
        "--url",
        &f.url,
        "--email",
        EMAIL,
        "--password-stdin",
        "--json",
    ];
    let out = with_input(f.cli(&args), "fake credential  \r\n").await;
    success(&out);
    let result = parse(&out);
    assert_eq!(result["user"]["id"], "u2");
    assert!(result.get("token").is_none());
    assert_eq!(
        f.body("POST /api/auth/login"),
        json!({"email":EMAIL,"password":"fake credential  "})
    );
    let saved = f.saved();
    assert_eq!(saved["base_url"], f.url);
    assert_eq!(saved["token"], "mock+token&=");
    assert_eq!(saved["user_id"], "u2");
    assert_eq!(saved["email"], EMAIL);
    assert_eq!(saved["class_name"], "OS");
    assert_eq!(saved["role"], "student");
    assert!(saved.get("mirror_dir").is_some());
    assert!(saved.get("password").is_none());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&f.config).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let out = f
        .cli(&["whoami", "--init-workspace", "--json"])
        .output()
        .await
        .unwrap();
    success(&out);
    assert_eq!(parse(&out)["workspace"]["status"], "ready");
    assert_eq!(
        f.calls(),
        [
            "POST /api/auth/login",
            "GET /api/auth/me",
            "GET /api/workspace/status",
            "POST /api/workspace/initialize"
        ]
    );
    let second = Fixture::start().await;
    let out = f
        .cli(&["whoami", "--url", &second.url])
        .output()
        .await
        .unwrap();
    assert!(!out.status.success());
    assert!(second.calls().is_empty());
}

#[tokio::test]
async fn multi_login_returns_choices_and_accepts_account_id() {
    let f = Fixture::start().await;
    f.server.multi.store(true, SeqCst);
    let mut args = vec![
        "login",
        "--url",
        &f.url,
        "--email",
        EMAIL,
        "--password",
        "fictional",
        "--json",
    ];
    let out = f.cli(&args).output().await.unwrap();
    assert!(!out.status.success());
    assert_eq!(parse(&out)["accounts"][1]["id"], "u2");
    assert!(!f.config.exists());
    args.extend(["--account-id", "u2"]);
    let out = f.cli(&args).output().await.unwrap();
    success(&out);
    assert_eq!(f.body("POST /api/auth/login")["accountId"], "u2");
    assert_eq!(f.saved()["user_id"], "u2");
}

#[tokio::test]
async fn run_uploads_polls_streams_and_reuses_run_id() {
    let f = Fixture::start().await;
    fs::write(f.dir.path().join("hello.txt"), "hello").unwrap();
    fs::write(f.dir.path().join("sample.png"), [0, 1, 2]).unwrap();
    let out = with_input(
        f.auth(&[
            "run",
            "--stdin",
            "--poll-ms",
            "1",
            "--open-file",
            "a",
            "b",
            "--attach",
            "hello.txt",
            "--attach",
            "sample.png",
            "--run-mode",
            "new_subtask",
            "--json",
        ]),
        "fix it\n",
    )
    .await;
    success(&out);
    let result = parse(&out);
    assert_eq!(result["run"]["finalAnswerMarkdown"], "# Done");
    assert_eq!(result["trace"].as_array().unwrap().len(), 2);
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(stderr.matches("[running] read_file").count(), 1);
    assert!(stderr.contains("plan starts") && stderr.contains("patch done"));
    assert_eq!(
        f.body("POST /api/workspace/uploads"),
        json!({"files":[
            {"name":"hello.txt","contentBase64":"aGVsbG8=","mimeType":"text/plain"},
            {"name":"sample.png","contentBase64":"AAEC","mimeType":"image/png"}
        ]})
    );
    assert_eq!(
        f.body("POST /api/agent/runs"),
        json!({"prompt":"fix it\n","mode":"work",
        "openFiles":["a","b"],"attachmentIds":["upload1","upload2"],"runMode":"new_subtask"})
    );
    assert_eq!(
        f.calls()[..3],
        [
            "GET /api/agent/runs",
            "POST /api/workspace/uploads",
            "POST /api/agent/runs"
        ]
    );
    assert_eq!(f.server.polls.load(SeqCst), 3);
    assert_eq!(f.saved()["last_run_id"], "r1");
    assert!(f.saved()["token"].is_null());
    f.json(&["trace"]).await;
    f.json(&["build"]).await;
    f.json(&["smoke"]).await;
    f.json(&["stop"]).await;
    assert!(f.calls().ends_with(&[
        "GET /api/agent/runs/r1".into(),
        "GET /api/agent/runs/r1/trace".into(),
        "POST /api/agent/runs/r1/build".into(),
        "POST /api/agent/runs/r1/qemu-smoke".into(),
        "POST /api/agent/runs/r1/stop".into()
    ]));
}

#[tokio::test]
async fn busy_run_blocks_attachments_and_submission() {
    let f = Fixture::start().await;
    f.server.busy.store(true, SeqCst);
    let out = f.output(&["run", "test", "--attach", "missing.txt"]).await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("active run latest"));
    assert_eq!(f.calls(), ["GET /api/agent/runs"]);
    assert!(!f.output(&["run", "/new"]).await.status.success());
    assert_eq!(f.calls().len(), 1);
}

#[tokio::test]
async fn latest_fallback_and_build_failure() {
    let f = Fixture::start().await;
    f.server.failure.store(true, SeqCst);
    let out = f.output(&["build", "--json"]).await;
    assert!(!out.status.success());
    assert_eq!(parse(&out)["buildRun"]["status"], "failed");
    assert_eq!(
        f.calls(),
        ["GET /api/agent/runs", "POST /api/agent/runs/latest/build"]
    );
}

#[cfg(unix)]
async fn interrupt(child: &mut tokio::process::Child) {
    let status = tokio::process::Command::new("kill")
        .args(["-INT", &child.id().unwrap().to_string()])
        .status()
        .await
        .unwrap();
    assert!(status.success());
    assert_eq!(
        timeout(Duration::from_secs(5), child.wait())
            .await
            .unwrap()
            .unwrap()
            .code(),
        Some(130)
    );
}

#[cfg(unix)]
#[tokio::test]
async fn interrupt_stops_the_submitted_run() {
    let f = Fixture::start().await;
    f.server.hang.store(true, SeqCst);
    let mut child = f
        .auth(&["run", "test"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    f.wait_for("GET /api/agent/runs/r1/trace").await;
    interrupt(&mut child).await;
    assert_eq!(f.calls().last().unwrap(), "POST /api/agent/runs/r1/stop");
}

#[tokio::test]
async fn inspection_context_and_confirmed_restore() {
    let f = Fixture::start().await;
    assert_eq!(
        f.json(&["runs", "--limit", "1"]).await["runs"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let context = f.json(&["context"]).await;
    assert_eq!(
        context,
        json!({"chat":{"history":[]},"contextUsage":{"tokens":13},"courseTask":{"name":"lab"}})
    );
    assert_eq!(f.json(&["compact"]).await["compact"]["ok"], true);
    assert_eq!(
        f.json(&["checkpoints"]).await["checkpoints"][0]["id"],
        "checkpoint1"
    );
    assert!(!f.output(&["restore", "checkpoint1"]).await.status.success());
    assert!(!f.calls().iter().any(|p| p.contains("restore")));
    assert_eq!(
        f.json(&["restore", "checkpoint1", "--yes"]).await["checkpoint"]["id"],
        "checkpoint1"
    );
    assert_eq!(f.output(&["tree"]).await.stdout, b"dir/\ndir/f\n");
    assert_eq!(
        f.json(&["cat", "dir/a& b"]).await["path"],
        "path=dir%2Fa%26+b"
    );
    assert_eq!(f.output(&["cat", "dir/f"]).await.stdout, b"plain text");
}

fn git(root: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(root)
        .args(args)
        .output()
        .unwrap();
    success(&out);
    String::from_utf8(out.stdout).unwrap()
}

#[tokio::test]
async fn mirror_commits_deletions_and_automatically_refreshes() {
    let f = Fixture::start().await;
    let root = f.dir.path().join("review");
    *f.server.zip.lock().unwrap() = archive(&[
        ("src/old", "remove"),
        ("a.txt", "v1"),
        (".gitignore", "*.txt\n"),
    ]);
    let first = f
        .json(&["mirror", "--dir", "review", "--message", "first snapshot"])
        .await;
    assert_eq!(first["added"], 3);
    assert!(first["commit"].is_string());
    assert_eq!(
        git(&root, &["log", "-1", "--format=%s"]).trim(),
        "first snapshot"
    );
    assert_eq!(git(&root, &["show", "HEAD:a.txt"]), "v1");
    assert!(git(&root, &["status", "--porcelain"]).is_empty());
    fs::write(root.join(".git/keep"), "safe").unwrap();
    fs::write(root.join(".cw/keep"), "safe").unwrap();
    fs::write(root.join("notes"), "local").unwrap();
    assert!(f.json(&["mirror"]).await["commit"].is_null());
    *f.server.zip.lock().unwrap() = archive(&[
        ("a.txt", "v2"),
        ("src/new", "hello"),
        (".git/keep", "evil"),
        (".cw/keep", "evil"),
    ]);
    let result = f.json(&["run", "fix", "--poll-ms", "1"]).await;
    assert_eq!(result["mirror"]["deleted"], 2);
    assert_eq!(result["mirror"]["modified"], 1);
    assert_eq!(fs::read(root.join(".cw/keep")).unwrap(), b"safe");
    assert_eq!(fs::read(root.join(".git/keep")).unwrap(), b"safe");
    assert_eq!(fs::read(root.join("notes")).unwrap(), b"local");
    assert!(!root.join("src/old").exists());
    assert_eq!(git(&root, &["ls-files"]), "a.txt\nsrc/new\n");
    assert_eq!(git(&root, &["rev-list", "--count", "HEAD"]).trim(), "2");
    *f.server.zip.lock().unwrap() = archive(&[("a.txt", "v3")]);
    fs::write(f.dir.path().join("prompt.txt"), "hello").unwrap();
    let out = f
        .output(&["run", "--file", "prompt.txt", "--no-mirror"])
        .await;
    success(&out);
    assert_eq!(out.stdout, b"# Done\n");
    assert_eq!(fs::read(root.join("a.txt")).unwrap(), b"v2");
    f.json(&["mirror", "--no-commit"]).await;
    assert_eq!(git(&root, &["show", "HEAD:a.txt"]), "v2");
    f.json(&["mirror"]).await;
    assert_eq!(git(&root, &["ls-files"]), "a.txt\n");
}

#[tokio::test]
async fn mirror_rejects_unsafe_entries_before_changing_any_files() {
    let f = Fixture::start().await;
    *f.server.zip.lock().unwrap() = archive(&[("valid", "old")]);
    f.json(&["mirror", "--dir", "m", "--no-commit"]).await;
    let root = f.dir.path().join("m");
    assert!(!root.join(".git").exists());
    for (name, data) in [
        ("../outside", "x"),
        ("x/../outside", "x"),
        ("/absolute", "x"),
        ("C:/absolute", "x"),
        ("..\\outside", "x"),
        ("link", "<symlink>"),
    ] {
        *f.server.zip.lock().unwrap() = archive(&[("valid", "changed"), (name, data)]);
        let out = f.output(&["mirror", "--no-commit"]).await;
        assert!(!out.status.success(), "accepted {name}");
        assert_eq!(fs::read(root.join("valid")).unwrap(), b"old");
        assert!(!f.dir.path().join("outside").exists());
    }
}

#[tokio::test]
async fn mirror_tracks_empty_directories_and_type_changes() {
    let f = Fixture::start().await;
    *f.server.zip.lock().unwrap() =
        archive(&[("from-file", "old"), ("empty/", ""), ("dir/a", "a")]);
    f.json(&["mirror", "--dir", "m"]).await;
    let root = f.dir.path().join("m");
    assert!(root.join("empty").is_dir());
    *f.server.zip.lock().unwrap() = archive(&[("from-file/new", "x"), ("dir", "new")]);
    f.json(&["mirror"]).await;
    assert!(!root.join("empty").exists());
    assert_eq!(git(&root, &["ls-files"]), "dir\nfrom-file/new\n");
    assert!(git(&root, &["status", "--porcelain"]).is_empty());
}

#[cfg(unix)]
#[tokio::test]
async fn mirror_rejects_local_symlink_ancestors() {
    let f = Fixture::start().await;
    let root = f.dir.path().join("mirror");
    fs::create_dir(&root).unwrap();
    std::os::unix::fs::symlink(f.dir.path(), root.join("nested")).unwrap();
    *f.server.zip.lock().unwrap() = archive(&[("nested/outside", "invalid")]);
    assert!(
        !f.output(&["mirror", "--dir", "mirror"])
            .await
            .status
            .success()
    );
    assert!(!f.dir.path().join("outside").exists());
}

async fn cleanup(f: &Fixture) {
    f.wait_for("presence exit").await;
    let calls = f.calls();
    assert!(calls.iter().any(|s| s == "presence pong"));
    assert!(calls.iter().any(|s| s == "POST /api/workspace/lab/open"));
    assert!(calls.ends_with(&[
        "DELETE /api/workspace/lab/shells/ws:shell:1".into(),
        "presence exit".into()
    ]));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn shell_forwards_keys_and_restores_tty_on_exit_or_ctrl_c() {
    for (key, code) in [(b"x".as_slice(), 0), (b"\x03".as_slice(), 130)] {
        let f = Fixture::start().await;
        let mut child = tokio::process::Command::new("script")
            .current_dir(f.dir.path())
            .env("CW_URL", &f.url)
            .env("CW_TOKEN", "mock+token&=")
            .env("CW_BIN", env!("CARGO_BIN_EXE_cw"))
            .env("SHELL", "/bin/bash")
            .args([
                "-qfec",
                r#"
                stty cols 95 rows 33
                before=$(stty -g)
                "$CW_BIN" --config test.json shell
                result=$?
                test "$before" = "$(stty -g)" || exit 43
                exit "$result"
            "#,
                "/dev/null",
            ])
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        f.wait_for("resize").await;
        assert_eq!(
            f.body("resize"),
            json!({"type":"resize","columns":95,"rows":33})
        );
        // Keep stdin open through wait so script does not inject a spurious Ctrl+D.
        let mut stdin = child.stdin.take().unwrap();
        stdin.write_all(key).await.unwrap();
        let out = timeout(Duration::from_secs(5), child.wait_with_output())
            .await
            .unwrap()
            .unwrap();
        drop(stdin);
        assert_eq!(out.status.code(), Some(code), "{out:?}");
        if code == 0 {
            assert_eq!(f.body("input")["data"], "x");
            assert!(String::from_utf8_lossy(&out.stdout).contains("shell data"));
        }
        cleanup(&f).await;
    }
}

#[tokio::test]
async fn lab_exec_cleans_pty_echo_and_propagates_exit() {
    let f = Fixture::start().await;
    let cmd = "printf 'complete\\n'; printf 'partial'; exit 17";
    *f.server.command.lock().unwrap() = Some(cmd.to_owned());
    let out = f.output(&["lab-exec", cmd, "--json"]).await;
    assert_eq!(out.status.code(), Some(17), "{out:?}");
    assert_eq!(
        parse(&out),
        json!({"exit_code":17,"stdout":"complete\npartial"})
    );
    cleanup(&f).await;
    let out = f.output(&["lab-exec", cmd]).await;
    assert_eq!(out.status.code(), Some(17));
    assert_eq!(out.stdout, b"complete\npartial");
}

#[tokio::test]
async fn lab_exec_timeout_cleans_up() {
    let f = Fixture::start().await;
    f.server.hang.store(true, SeqCst);
    let out = f.output(&["lab-exec", "true", "--timeout", "1"]).await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("timed out"));
    cleanup(&f).await;
}

#[tokio::test]
async fn lab_exec_websocket_error_cleans_up() {
    let f = Fixture::start().await;
    f.server.failure.store(true, SeqCst);
    let out = f.output(&["lab-exec", "true"]).await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("lab is unavailable"));
    cleanup(&f).await;
}

#[cfg(unix)]
#[tokio::test]
async fn vnc_preserves_binary_bytes_and_selects_active_session() {
    for (args, expected, idle) in [
        (vec![], "initial", false),
        (vec![], "started", true),
        (vec!["--session-id", "given"], "given", false),
    ] {
        let f = Fixture::start().await;
        f.server.idle.store(idle, SeqCst);
        let mut cmd = f.auth(&["vnc-proxy", "--port", "0", "--json"]);
        let mut child = cmd
            .args(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut reader = BufReader::new(child.stdout.take().unwrap()).lines();
        let line = timeout(Duration::from_secs(5), reader.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        let result: Value = serde_json::from_str(&line).unwrap();
        let mut tcp = TcpStream::connect(result["address"].as_str().unwrap())
            .await
            .unwrap();
        let mut greeting = [0; 3];
        timeout(Duration::from_secs(5), tcp.read_exact(&mut greeting))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(greeting, [0, 255, 1]);
        let bytes: Vec<u8> = (0..=255).cycle().take(65000).collect();
        tcp.write_all(&bytes).await.unwrap();
        let mut got = vec![0; bytes.len()];
        timeout(Duration::from_secs(5), tcp.read_exact(&mut got))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(got, bytes);
        assert_eq!(f.body("WS vnc"), expected);
        assert_eq!(f.calls().iter().any(|s| s.ends_with("lab/start")), idle);
        assert_eq!(
            f.calls().iter().any(|s| s.ends_with("lab/open")),
            expected != "given"
        );
        interrupt(&mut child).await;
        f.wait_for("presence exit").await;
    }
}

#[tokio::test]
async fn ai_default_status_class_quota_and_profiles() {
    let f = Fixture::start().await;
    let status = f.json(&["ai"]).await;
    assert_eq!(f.json(&["ai", "status"]).await, status);
    assert_eq!(status["settings"]["model"], "example-model");
    assert_eq!(status["settings"]["apiKeyMasked"], "***abc");
    assert_eq!(
        status["classProvider"]["assignment"]["quotaStatus"]["remainingTokens"],
        75
    );
    assert!(!status.to_string().contains("private-fixture"));
    let human = String::from_utf8(f.output(&["ai"]).await.stdout).unwrap();
    for part in [
        "example-model",
        "***abc",
        "8192",
        "low, medium, high",
        "Class AI",
        "enforced false",
        "25 / 100",
        "75 remaining",
        "2026-01-01",
    ] {
        assert!(human.contains(part), "{part} missing from {human}");
    }
    let profiles = f.json(&["ai", "profiles"]).await;
    assert_eq!(profiles["profiles"][0]["selected"], true);
    let human = String::from_utf8(f.output(&["ai", "profiles"]).await.stdout).unwrap();
    for part in [
        "profile1",
        "Personal",
        "high",
        "example-model",
        "selected=true",
        "***abc",
    ] {
        assert!(human.contains(part), "{part} missing from {human}");
    }
}

#[tokio::test]
async fn ai_use_personal_or_class_and_reject_ambiguous_input() {
    let f = Fixture::start().await;
    assert_eq!(
        f.json(&["ai", "use", "profile1"]).await["profile"]["id"],
        "profile1"
    );
    assert_eq!(
        f.json(&["ai", "use", "--class"]).await["assignment"]["profileName"],
        "Class AI"
    );
    for args in [
        vec!["ai", "use"],
        vec!["ai", "use", "--class", "profile1"],
        vec!["ai", "use", "../settings"],
    ] {
        assert!(!f.output(&args).await.status.success());
    }
    assert_eq!(
        f.calls(),
        [
            "POST /api/ai/profiles/profile1/select",
            "POST /api/ai/class-provider/select"
        ]
    );
}

#[tokio::test]
async fn ai_effort_preserves_settings_without_sending_keys() {
    let f = Fixture::start().await;
    for level in [
        "default", "minimal", "low", "medium", "high", "xhigh", "max",
    ] {
        assert_eq!(
            f.json(&["ai", "effort", level]).await["settings"]["reasoningEffort"],
            level
        );
        assert_eq!(
            f.body("PUT /api/ai/settings"),
            json!({
                "model":"example-model","baseUrl":"https://courseworks.example.edu/provider",
                "temperature":0.0,"contextWindowTokens":8192,"reasoningEffort":level
            })
        );
    }
    f.server.reply(
        "PUT /api/ai/settings",
        200,
        json!({"settings":{"configured":true,"reasoningEffort":"medium"}}),
    );
    let out = f.output(&["ai", "effort", "max", "--json"]).await;
    success(&out);
    assert_eq!(parse(&out)["settings"]["reasoningEffort"], "medium");
    assert!(String::from_utf8_lossy(&out.stderr).contains("AES returned medium"));
}

#[tokio::test]
async fn ai_effort_rejects_invalid_unconfigured_or_class_managed_profiles() {
    let f = Fixture::start().await;
    assert!(
        !f.output(&["ai", "effort", "unknown"])
            .await
            .status
            .success()
    );
    for settings in [
        json!({"configured":false}),
        json!({"configured":true,"baseUrl":"https://courseworks.example.edu/ai","model":"class","managedByClass":true}),
    ] {
        f.server
            .reply("GET /api/ai/settings", 200, json!({"settings":settings}));
        assert!(!f.output(&["ai", "effort", "high"]).await.status.success());
    }
    assert_eq!(f.calls(), ["GET /api/ai/settings", "GET /api/ai/settings"]);
}

#[tokio::test]
async fn ai_test_records_latency_and_reports_errors() {
    let f = Fixture::start().await;
    let response = f.json(&["ai", "test"]).await;
    assert_eq!(response["ok"], true);
    assert!(response["latencyMs"].is_u64());
    assert_eq!(f.body("POST /api/ai/profiles/test"), json!({}));
    f.json(&["ai", "test", "--profile", "profile1"]).await;
    assert_eq!(
        f.body("POST /api/ai/profiles/test"),
        json!({"profileId":"profile1"})
    );
    f.server.reply(
        "POST /api/ai/profiles/test",
        400,
        json!({"message":"test timeout"}),
    );
    let out = f.output(&["ai", "test", "--json"]).await;
    assert!(!out.status.success());
    assert_eq!(parse(&out)["ok"], false);
    assert!(
        parse(&out)["error"]
            .as_str()
            .unwrap()
            .contains("test timeout")
    );
}

#[tokio::test]
async fn selections_fetch_remote_text_and_slice_inclusive_lines() {
    let f = Fixture::start().await;
    f.server.reply(
        "GET /api/workspace/file",
        200,
        json!({"content":"first\r\n第二行\r\nthird\r\nlast"}),
    );
    for (spec, end, text) in [
        ("dir/source.c:2-3", 3, "第二行\nthird"),
        ("dir/source.c:2", 2, "第二行"),
    ] {
        f.json(&["run", "fix", "--poll-ms", "1", "--selection", spec])
            .await;
        assert_eq!(
            f.body("POST /api/agent/runs")["selection"],
            json!({
                "filePath":"dir/source.c","startLine":2,"endLine":end,"text":text
            })
        );
    }
    assert_eq!(
        f.calls()[..3],
        [
            "GET /api/agent/runs",
            "GET /api/workspace/file",
            "POST /api/agent/runs"
        ]
    );
}

#[tokio::test]
async fn invalid_selection_does_not_upload_or_submit() {
    let f = Fixture::start().await;
    f.server.reply(
        "GET /api/workspace/file",
        200,
        json!({"content":"a".repeat(6001)}),
    );
    for spec in ["missing", "file:0", "file:4-3", "file:2", "file:1"] {
        let out = f
            .output(&["run", "fix", "--selection", spec, "--attach", "missing"])
            .await;
        assert!(!out.status.success());
        assert!(String::from_utf8_lossy(&out.stderr).contains("selection"));
    }
    assert!(f.calls().iter().all(|call| call.starts_with("GET ")));
}

#[tokio::test]
async fn follow_uses_active_before_saved_id_and_refreshes_mirror() {
    let f = Fixture::start().await;
    fs::write(
        &f.config,
        json!({"base_url":f.url,"last_run_id":"saved"}).to_string(),
    )
    .unwrap();
    f.server.reply(
        "GET /api/agent/runs",
        200,
        json!({"runs":[
            {"id":"latest","status":"build_success","finishedAt":"now"},
            {"id":"r1","status":"planning","finishedAt":null}
        ]}),
    );
    *f.server.zip.lock().unwrap() = archive(&[("new", "content")]);
    let out = f
        .output(&["follow", "--poll-ms", "1", "--mirror-dir", "m", "--json"])
        .await;
    success(&out);
    let result = parse(&out);
    assert_eq!(result["run"]["id"], "r1");
    assert_eq!(result["trace"].as_array().unwrap().len(), 2);
    assert!(result["mirror"]["commit"].is_string());
    assert_eq!(f.saved()["last_run_id"], "r1");
    assert!(f.calls().iter().all(|call| call.starts_with("GET ")));
    let progress = String::from_utf8(out.stderr).unwrap();
    for part in [
        "Run r1 planning",
        "Run r1 completed",
        "[running] read_file",
        "patch done",
        "Mirror applying",
    ] {
        assert_eq!(progress.matches(part).count(), 1, "{progress}");
    }
}

#[tokio::test]
async fn follow_falls_back_to_latest_then_remembers_completed_run() {
    let f = Fixture::start().await;
    f.server.polls.store(4, SeqCst);
    f.server.reply(
        "GET /api/agent/runs",
        200,
        json!({"runs":[{"id":"r1","status":"completed"}]}),
    );
    let out = f.output(&["follow"]).await;
    success(&out);
    assert_eq!(out.stdout, b"# Done\n");
    f.server.reply(
        "GET /api/agent/runs",
        200,
        json!({"runs":[{"id":"latest","status":"completed"}]}),
    );
    assert_eq!(f.json(&["follow", "--no-mirror"]).await["run"]["id"], "r1");
    assert_eq!(f.server.polls.load(SeqCst), 6);
    assert_eq!(
        f.calls()
            .iter()
            .filter(|s| s.as_str() == "GET /api/agent/runs")
            .count(),
        2
    );
}

#[cfg(unix)]
#[tokio::test]
async fn follow_interrupt_stops_or_detaches() {
    for detach in [true, false] {
        let f = Fixture::start().await;
        f.server.hang.store(true, SeqCst);
        let mut cmd = f.auth(&["follow", "r1", "--poll-ms", "60000", "--json"]);
        if detach {
            cmd.arg("--detach-on-interrupt");
        }
        let mut child = cmd
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        f.wait_for("GET /api/agent/runs/r1/trace").await;
        interrupt(&mut child).await;
        let mut bytes = Vec::new();
        child
            .stdout
            .take()
            .unwrap()
            .read_to_end(&mut bytes)
            .await
            .unwrap();
        let payload: Value = serde_json::from_slice(&bytes).unwrap();
        if detach {
            assert_eq!(payload["detached"], true);
        } else {
            assert_eq!(payload["run"]["status"], "cancelled");
        }
        assert_eq!(
            f.calls().iter().filter(|p| p.ends_with("/stop")).count(),
            usize::from(!detach)
        );
        assert!(!f.calls().contains(&"GET /api/agent/runs".into()));
    }
}

#[cfg(unix)]
#[tokio::test]
async fn cancelling_build_smoke_and_mirror_never_stops_the_agent() {
    for (args, path) in [
        (vec!["build", "r1"], "POST /api/agent/runs/r1/build"),
        (vec!["smoke", "r1"], "POST /api/agent/runs/r1/qemu-smoke"),
        (
            vec!["mirror", "--dir", "m"],
            "GET /api/workspace/export.zip",
        ),
    ] {
        let f = Fixture::start().await;
        f.server.hang.store(true, SeqCst);
        let mut child = f
            .auth(&args)
            .stderr(Stdio::null())
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        f.wait_for(path).await;
        interrupt(&mut child).await;
        assert_eq!(f.calls(), [path]);
        assert!(!f.dir.path().join("m/.git").exists());
    }
}

#[tokio::test]
async fn analyze_uses_artifact_ids_or_resolves_newest_for_run() {
    let f = Fixture::start().await;
    let out = f.output(&["analyze", "build", "build1"]).await;
    success(&out);
    assert_eq!(out.stdout, b"# Build analysis\n");
    assert_eq!(f.calls(), ["POST /api/agent/build-runs/build1/analyze"]);
    f.server.polls.store(4, SeqCst);
    let smoke = f.json(&["analyze", "smoke", "--run", "r1"]).await;
    assert_eq!(
        smoke["qemuSmokeRun"]["analysisMarkdown"],
        "# Smoke analysis"
    );
    fs::write(
        &f.config,
        json!({"base_url":f.url,"last_run_id":"r1"}).to_string(),
    )
    .unwrap();
    assert_eq!(
        f.json(&["analyze", "build"]).await["buildRun"]["id"],
        "build1"
    );
    assert_eq!(
        f.calls()[1..],
        [
            "GET /api/agent/runs/r1",
            "POST /api/agent/qemu-smoke-runs/smoke1/analyze",
            "GET /api/agent/runs/r1",
            "POST /api/agent/build-runs/build1/analyze"
        ]
    );
}

#[tokio::test]
async fn analyze_rejects_missing_artifact_and_conflicting_flags() {
    let f = Fixture::start().await;
    f.server.reply(
        "GET /api/agent/runs/latest",
        200,
        json!({"run":{"buildRuns":[]}}),
    );
    let out = f.output(&["analyze", "build"]).await;
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no buildRun artifact"));
    assert!(
        !f.output(&["analyze", "smoke", "a", "--run", "r1"])
            .await
            .status
            .success()
    );
    assert_eq!(
        f.calls(),
        ["GET /api/agent/runs", "GET /api/agent/runs/latest"]
    );
}

async fn logged_in() -> Fixture {
    let f = Fixture::start().await;
    f.json(&["login", "--email", EMAIL, "--password", "fictional"])
        .await;
    f
}

#[tokio::test]
async fn logout_accepts_204_and_preserves_url_and_mirror_only() {
    let f = logged_in().await;
    let mut config = f.saved();
    config["mirror_dir"] = json!("review");
    config["last_run_id"] = json!("r1");
    fs::write(&f.config, config.to_string()).unwrap();
    let out = f.cli(&["logout", "--json"]).output().await.unwrap();
    success(&out);
    assert_eq!(parse(&out)["server_logout"], true);
    assert_eq!(f.calls(), ["POST /api/auth/login", "POST /api/auth/logout"]);
    let saved = f.saved();
    assert_eq!(saved["base_url"], f.url);
    assert_eq!(saved["mirror_dir"], "review");
    for key in [
        "token",
        "user_id",
        "email",
        "role",
        "class_name",
        "last_run_id",
    ] {
        assert!(saved[key].is_null());
    }
    assert!(!f.cli(&["whoami"]).output().await.unwrap().status.success());
}

#[tokio::test]
async fn logout_forgets_expired_token_and_all_removes_config() {
    let f = logged_in().await;
    f.server
        .reply("POST /api/auth/logout", 401, json!({"message":"expired"}));
    let out = f.cli(&["logout", "--json"]).output().await.unwrap();
    success(&out);
    assert_eq!(parse(&out)["server_logout"], false);
    assert_eq!(parse(&out)["local_cleared"], true);
    assert!(String::from_utf8_lossy(&out.stderr).contains("401"));
    assert!(f.saved()["token"].is_null());
    let result = f.json(&["logout", "--all"]).await;
    assert_eq!(result["config_removed"], true);
    assert!(!f.config.exists());
}

fn check<'a>(report: &'a Value, name: &str) -> &'a Value {
    report["checks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap()
}

fn ready(f: &Fixture) {
    f.server.reply(
        "GET /api/workspace/status",
        200,
        json!({"workspace":{"status":"ready"}}),
    );
    f.server.reply(
        "GET /api/auth/me",
        200,
        json!({"email":EMAIL,"role":"student","inviteCode":{"className":"Course A"}}),
    );
}

#[tokio::test]
async fn doctor_reports_six_checks_and_noncritical_warnings() {
    let f = Fixture::start().await;
    ready(&f);
    let result = f.json(&["doctor"]).await;
    assert_eq!(result["checks"].as_array().unwrap().len(), 6);
    assert!(check(&result, "server_health")["latency_ms"].is_u64());
    assert!(
        check(&result, "auth")["detail"]
            .as_str()
            .unwrap()
            .contains("Course A")
    );
    assert_eq!(check(&result, "ai_provider")["detail"], "example-model");
    assert_eq!(check(&result, "mirror")["status"], "warn");
    assert_eq!(result["ok"], true);
    *f.server.zip.lock().unwrap() = archive(&[("file", "v1")]);
    f.json(&["mirror", "--dir", "m"]).await;
    let clean = f.json(&["doctor"]).await;
    assert!(
        clean["checks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["status"] == "pass")
    );
    fs::write(f.dir.path().join("m/file"), "modified").unwrap();
    f.server.busy.store(true, SeqCst);
    let dirty = f.json(&["doctor"]).await;
    assert_eq!(check(&dirty, "mirror")["status"], "warn");
    assert_eq!(check(&dirty, "active_run")["status"], "warn");
    assert!(
        check(&dirty, "active_run")["detail"]
            .as_str()
            .unwrap()
            .contains("cw follow latest")
    );
    assert_eq!(fs::read(f.dir.path().join("m/file")).unwrap(), b"modified");
    assert!(f.calls().iter().all(|path| path.starts_with("GET ")));
}

#[tokio::test]
async fn doctor_still_probes_health_without_credentials() {
    let f = Fixture::start().await;
    let out = f
        .cli(&["doctor", "--url", &f.url, "--json"])
        .output()
        .await
        .unwrap();
    assert!(!out.status.success());
    let report = parse(&out);
    assert_eq!(check(&report, "server_health")["status"], "pass");
    assert_eq!(check(&report, "auth")["status"], "fail");
    assert_eq!(f.calls(), ["GET /api/health"]);
}

#[tokio::test]
async fn doctor_reports_independent_failures_including_unready_workspace() {
    let f = Fixture::start().await;
    f.server.reply("GET /api/health", 200, json!({"ok":false}));
    f.server
        .reply("GET /api/auth/me", 401, json!({"message":"expired"}));
    f.server.reply(
        "GET /api/ai/settings",
        200,
        json!({"settings":{"configured":false}}),
    );
    let out = f.output(&["doctor", "--json"]).await;
    assert!(!out.status.success());
    let report = parse(&out);
    assert_eq!(report["ok"], false);
    for key in ["server_health", "auth", "workspace", "ai_provider"] {
        assert_eq!(check(&report, key)["status"], "fail");
    }
    assert_eq!(check(&report, "active_run")["status"], "pass");
}

#[tokio::test]
async fn doctor_treats_low_or_empty_class_quota_as_critical_warning() {
    let f = Fixture::start().await;
    ready(&f);
    for (remaining, expected) in [(0, "exhausted"), (10, "low")] {
        f.server.reply("GET /api/ai/class-provider",200,json!({"assignment":{"enforced":true,
            "quotaStatus":{"dailyTokenLimit":100,"remainingTokens":remaining,"usedTokens":100-remaining}}}));
        let out = f.output(&["doctor", "--json"]).await;
        assert!(!out.status.success());
        let report = parse(&out);
        assert_eq!(check(&report, "ai_provider")["status"], "warn");
        assert!(
            check(&report, "ai_provider")["detail"]
                .as_str()
                .unwrap()
                .contains(expected)
        );
    }
}

#[tokio::test]
async fn a_failed_mirror_does_not_hide_the_finished_run() {
    let f = Fixture::start().await;
    f.server.polls.store(4, SeqCst);
    let out = f
        .output(&["follow", "r1", "--mirror-dir", "dest", "--json"])
        .await;
    assert!(!out.status.success());
    let result = parse(&out);
    assert_eq!(result["run"]["finalAnswerMarkdown"], "# Done");
    assert!(result["mirror"]["error"].is_string());
    assert!(String::from_utf8_lossy(&out.stderr).contains("Mirror failed"));
    assert!(f.calls().iter().all(|call| call.starts_with("GET ")));
}

#[tokio::test]
async fn invalid_follow_keeps_the_previous_id() {
    let f = Fixture::start().await;
    fs::write(
        &f.config,
        json!({"base_url":f.url,"last_run_id":"saved"}).to_string(),
    )
    .unwrap();
    let out = f.output(&["follow", "missing"]).await;
    assert!(!out.status.success());
    assert_eq!(f.saved()["last_run_id"], "saved");
    assert_eq!(f.calls(), ["GET /api/agent/runs/missing"]);
}

#[tokio::test]
async fn doctor_returns_structured_failure_for_missing_or_invalid_url() {
    let f = Fixture::start().await;
    for args in [
        vec!["doctor", "--json"],
        vec!["doctor", "--url", "file:///example", "--json"],
    ] {
        let out = f.cli(&args).output().await.unwrap();
        assert!(!out.status.success());
        let result = parse(&out);
        assert_eq!(result["checks"].as_array().unwrap().len(), 6);
        assert_eq!(check(&result, "server_health")["status"], "fail");
    }
}

#[tokio::test]
async fn tui_help_json_and_piped_input() {
    let f = Fixture::start().await;
    let out = f.output(&["tui", "--help"]).await;
    success(&out);
    let help = String::from_utf8_lossy(&out.stdout);
    assert!(
        help.contains("--mirror-dir <DIR>")
            && help.contains("--poll-ms <MS>")
            && help.contains("--refresh-secs <SECS>")
            && help.contains("[default: 5]")
            && help.contains("1000")
    );
    for (args, error) in [
        (
            &["tui", "--json"][..],
            "cw tui is interactive and does not support --json",
        ),
        (&["tui"][..], "requires an interactive TTY"),
    ] {
        let out = f.cli(args).stdin(Stdio::null()).output().await.unwrap();
        assert!(!out.status.success() && out.stdout.is_empty());
        assert!(String::from_utf8_lossy(&out.stderr).contains(error));
    }
    assert!(f.calls().is_empty());
}

#[cfg(target_os = "linux")]
mod interactive {
    use super::*;
    use tokio::{
        process::{Child, ChildStdin},
        task::JoinHandle,
        time::sleep,
    };

    struct Tui {
        child: Child,
        input: ChildStdin,
        output: JoinHandle<Vec<u8>>,
    }
    impl Tui {
        async fn open(f: &Fixture) -> Self {
            Self::with_refresh(f, 5).await
        }

        async fn with_refresh(f: &Fixture, seconds: u64) -> Self {
            let mut child = tokio::process::Command::new("script")
                .current_dir(f.dir.path())
                .env("REFRESH_SECS", seconds.to_string())
                .env("CW_URL", &f.url)
                .env("CW_TOKEN", "mock+token&=")
                .env("CW_BIN", env!("CARGO_BIN_EXE_cw"))
                .env("SHELL", "/bin/bash")
                .env("TMPDIR", f.dir.path())
                .env("VISUAL", r#"sh -c 'printf " edited" >> "$1"' editor"#)
                .args([
                    "-qfec",
                    r#"
                    stty cols 100 rows 30
                    before=$(stty -g)
                    "$CW_BIN" --config config.json tui --poll-ms 25 --refresh-secs "$REFRESH_SECS"
                    result=$?
                    test "$before" = "$(stty -g)" || exit 43
                    exit "$result"
                "#,
                    "tty.log",
                ])
                .kill_on_drop(true)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let input = child.stdin.take().unwrap();
            let mut reader = child.stdout.take().unwrap();
            let output = tokio::spawn(async move {
                let mut bytes = vec![];
                reader.read_to_end(&mut bytes).await.unwrap();
                bytes
            });
            for path in [
                "auth/me",
                "workspace/status",
                "ai/settings",
                "ai/class-provider",
                "ai/profiles",
                "agent/chat-sessions",
                "agent/chat-sessions/context-usage",
                "agent/runs",
                "workspace/tree",
                "agent/checkpoints",
            ] {
                f.wait_for(&format!("GET /api/{path}")).await;
            }
            Self {
                child,
                input,
                output,
            }
        }

        async fn keys(&mut self, keys: &[u8]) {
            self.input.write_all(keys).await.unwrap();
        }
        async fn click(&mut self, x: u16, y: u16) {
            // SGR mouse reports are 1-based and arrive through EventStream.
            self.keys(format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m").as_bytes())
                .await;
        }
        async fn exit(mut self, keys: &[u8]) -> String {
            self.keys(keys).await;
            let status = timeout(Duration::from_secs(6), self.child.wait())
                .await
                .expect("TUI hung")
                .unwrap();
            let output = String::from_utf8_lossy(&self.output.await.unwrap()).to_string();
            assert!(status.success(), "{status}: {output}");
            for mode in ["1049", "2004", "1000"] {
                let on = output.matches(&format!("\x1b[?{mode}h")).count();
                let off = output.matches(&format!("\x1b[?{mode}l")).count();
                assert!(on > 0 && on == off, "terminal mode {mode}: {on}/{off}");
            }
            output
        }
    }

    async fn wait_count(f: &Fixture, call: &str, n: usize) {
        timeout(Duration::from_secs(5), async {
            while f.calls().iter().filter(|s| *s == call).count() < n {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("missing {call}: {:?}", f.calls()));
    }

    async fn wait_screen(f: &Fixture, text: &str) {
        timeout(Duration::from_secs(5), async {
            while !fs::read_to_string(f.dir.path().join("tty.log"))
                .unwrap_or_default()
                .contains(text)
            {
                sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("screen did not contain {text}"));
    }

    #[tokio::test]
    async fn mouse_reports_switch_tabs_preview_and_add_context() {
        let f = Fixture::start().await;
        let mut tui = Tui::open(&f).await;
        tui.click(24, 3).await; // F2
        tui.click(2, 30).await; // Diff/Preview
        f.wait_for("GET /api/workspace/file").await;
        tui.click(20, 30).await; // +Context
        tui.click(3, 3).await; // F1
        tui.keys(b"explain\r").await;
        f.wait_for("POST /api/agent/runs").await;
        assert_eq!(
            f.body("POST /api/agent/runs")["openFiles"],
            json!(["dir/f"])
        );
        wait_count(&f, "GET /api/agent/runs", 3).await;
        tui.exit(b"\x11").await;
    }

    #[tokio::test]
    async fn selected_run_actions_and_remote_preview() {
        let f = Fixture::start().await;
        f.server.reply(
            "GET /api/agent/runs",
            200,
            json!({"runs":[{"id":"r1","status":"completed","prompt":"SELECTED_RUN"}]}),
        );
        f.server.polls.store(3, SeqCst);
        let mut tui = Tui::open(&f).await;
        tui.keys(b"\x1b3").await;
        wait_screen(&f, "SELECTED_RUN").await;
        tui.keys(b"\r").await;
        f.wait_for("GET /api/agent/runs/r1/trace").await;
        for (i, (key, endpoint)) in [
            (b"b".as_slice(), "agent/runs/r1/build"),
            (b"s", "agent/runs/r1/qemu-smoke"),
            (b"Ab", "agent/build-runs/build1/analyze"),
            (b"As", "agent/qemu-smoke-runs/smoke1/analyze"),
        ]
        .into_iter()
        .enumerate()
        {
            tui.keys(key).await;
            f.wait_for(&format!("POST /api/{endpoint}")).await;
            wait_count(&f, "GET /api/agent/runs", i + 2).await;
        }
        tui.keys(b"\x1b2d").await;
        f.wait_for("GET /api/workspace/file").await;
        tui.exit(b"\x11").await;
    }

    #[tokio::test]
    async fn ctrl_c_stops_once_without_quitting() {
        let f = Fixture::start().await;
        f.server.hang.store(true, SeqCst);
        let mut tui = Tui::open(&f).await;
        tui.keys(b"inspect\r").await;
        f.wait_for("GET /api/agent/runs/r1/trace").await;
        tui.keys(b"\x03").await;
        f.wait_for("POST /api/agent/runs/r1/stop").await;
        wait_count(&f, "GET /api/agent/runs", 3).await;
        tui.exit(b"\x11").await;
        assert_eq!(f.calls().iter().filter(|s| s.ends_with("/stop")).count(), 1);
    }

    #[tokio::test]
    async fn disabled_idle_sync_allows_explicit_refresh_and_blocks_reset() {
        let f = Fixture::start().await;
        let mut tui = Tui::with_refresh(&f, 0).await;
        tui.keys(b"/new\r").await;
        sleep(Duration::from_millis(1100)).await;
        assert_eq!(f.calls().len(), 10, "{:?}", f.calls());
        tui.keys(b"\x12").await;
        wait_count(&f, "GET /api/agent/runs", 2).await;
        let output = tui.exit(b"\x11").await;
        assert!(output.contains(".eva_history"));
        assert!(f.calls().iter().all(|s| s.starts_with("GET ")));
    }

    #[tokio::test]
    async fn background_sync_is_light_and_discovers_completed_work() {
        let f = Fixture::start().await;
        let tui = Tui::with_refresh(&f, 1).await;
        f.server.reply(
            "GET /api/agent/chat-sessions",
            200,
            json!({"chat":{"history":[{"role":"assistant","content":"NEW_CHAT_TURN"}]}}),
        );
        wait_screen(&f, "NEW_CHAT_TURN").await;
        wait_count(&f, "GET /api/agent/runs", 2).await;
        wait_count(&f, "GET /api/agent/chat-sessions/context-usage", 2).await;
        assert_eq!(
            f.calls().len(),
            13,
            "unexpected idle reads: {:?}",
            f.calls()
        );
        f.server.reply(
            "GET /api/agent/runs",
            200,
            json!({"runs":[{"id":"external","status":"completed"}]}),
        );
        wait_count(&f, "GET /api/workspace/tree", 2).await;
        wait_count(&f, "GET /api/agent/checkpoints", 2).await;
        wait_count(&f, "GET /api/agent/runs", 4).await;
        tui.exit(b"\x11").await;
        let calls = f.calls();
        for (path, count) in [
            ("GET /api/ai/profiles", 1),
            ("GET /api/workspace/tree", 2),
            ("GET /api/agent/checkpoints", 2),
            ("GET /api/agent/runs/external", 0),
        ] {
            assert_eq!(
                calls.iter().filter(|s| *s == path).count(),
                count,
                "{calls:?}"
            );
        }
    }

    #[tokio::test]
    async fn periodic_sync_follows_external_run_and_keeps_conversation_fresh() {
        let f = Fixture::start().await;
        let tui = Tui::with_refresh(&f, 1).await;
        let active = json!({"id":"r1","status":"planning","prompt":"EXTERNAL_TASK"});
        f.server
            .reply("GET /api/agent/runs/r1", 200, json!({"run":active}));
        f.server
            .reply("GET /api/agent/runs", 200, json!({"runs":[active]}));
        wait_count(&f, "GET /api/agent/runs/r1/trace", 2).await;
        wait_screen(&f, "EXTERNAL_TASK").await;
        f.server.reply("GET /api/agent/runs/r1",200,json!({"run":{"id":"r1","status":"planning","currentStep":"review","responseMarkdown":"LIVE_PARTIAL"}}));
        wait_screen(&f, "LIVE_PARTIAL").await;
        f.server.reply("GET /api/agent/chat-sessions",200,json!({"chat":{"history":[{"role":"user","runId":"r1","content":"EXTERNAL_TASK"},{"role":"assistant","content":"FRESH_TURN"}]}}));
        wait_screen(&f, "FRESH_TURN").await;
        wait_count(&f, "GET /api/agent/chat-sessions/context-usage", 3).await;
        assert_eq!(
            f.calls()
                .iter()
                .filter(|s| s.as_str() == "GET /api/agent/runs")
                .count(),
            2
        );
        tui.exit(b"\x11d").await;
        assert!(f.calls().iter().all(|call| call.starts_with("GET ")));
    }

    #[tokio::test]
    async fn auto_follow_stop_or_detach_restores_tty() {
        for stop in [false, true] {
            let f = Fixture::start().await;
            f.server.reply(
                "GET /api/agent/runs",
                200,
                json!({"runs":[{"id":"r1","status":"planning"}]}),
            );
            f.server.hang.store(true, SeqCst);
            let tui = Tui::open(&f).await;
            wait_count(&f, "GET /api/agent/runs/r1/trace", 2).await;
            let output = tui.exit(if stop { b"\x11s" } else { b"\x11d" }).await;
            assert!(output.contains("read_file"));
            assert_eq!(
                f.calls()
                    .iter()
                    .filter(|s| s.as_str() == "POST /api/agent/runs/r1/stop")
                    .count(),
                usize::from(stop)
            );
            assert_eq!(f.saved()["last_run_id"], "r1");
        }
    }

    #[tokio::test]
    async fn editor_round_trip_then_graded_submit_stops_polling() {
        let f = Fixture::start().await;
        let mut tui = Tui::open(&f).await;
        tui.keys(b"/open dir/f\r\x1b[200~first\nnext\x1b[201~\x05")
            .await;
        wait_screen(&f, "edited").await;
        assert!(!f.calls().iter().any(|s| s.starts_with("POST")));
        tui.keys(b"\r").await;
        wait_count(&f, "GET /api/agent/runs/r1/trace", 3).await;
        wait_count(&f, "GET /api/agent/runs", 3).await;
        sleep(Duration::from_millis(150)).await;
        assert_eq!(f.server.polls.load(SeqCst), 3);
        assert_eq!(
            f.body("POST /api/agent/runs")["openFiles"],
            json!(["dir/f"])
        );
        assert_eq!(
            f.body("POST /api/agent/runs")["prompt"],
            "first\nnext edited"
        );
        let output = tui.exit(b"\x11").await;
        // Ratatui can replace the space between words with cursor movement.
        assert!(output.contains("patch") && output.contains("done"));
    }

    #[tokio::test]
    async fn mirror_preview_and_confirmed_checkpoint_use_official_routes() {
        let f = Fixture::start().await;
        *f.server.zip.lock().unwrap() = archive(&[("dir/f", "PREVIEW_DATA")]);
        let mut tui = Tui::open(&f).await;
        tui.keys(b"/mirror\r").await;
        wait_count(&f, "GET /api/agent/runs", 2).await;
        assert!(f.dir.path().join("cw-mirror/.git").is_dir());
        tui.keys(b"\x1b2d").await;
        wait_screen(&f, "PREVIEW_DATA").await;
        assert!(!f.calls().contains(&"GET /api/workspace/file".to_owned()));
        tui.keys(b"\x1b3cRnRy").await;
        f.wait_for("POST /api/agent/checkpoints/restore").await;
        wait_count(&f, "GET /api/workspace/export.zip", 2).await;
        wait_count(&f, "GET /api/agent/runs", 3).await;
        let output = tui.exit(b"\x11").await;
        assert_eq!(
            f.body("POST /api/agent/checkpoints/restore"),
            json!({"checkpointId":"checkpoint1"})
        );
        assert_eq!(
            f.calls().iter().filter(|s| s.starts_with("POST")).count(),
            1
        );
        assert!(output.contains("Read-only") && output.contains("Confirm checkpoint"));
    }

    #[tokio::test]
    async fn native_shell_releases_keyboard_back_to_composer() {
        let f = Fixture::start().await;
        let mut tui = Tui::open(&f).await;
        tui.keys(b"\x0c").await;
        f.wait_for("resize").await;
        tui.keys(b"x").await;
        f.wait_for("presence exit").await;
        wait_count(&f, "GET /api/agent/runs", 2).await;
        tui.keys(b"/compact\r").await;
        f.wait_for("POST /api/agent/chat-sessions/compact").await;
        let output = tui.exit(b"\x11").await;
        assert!(output.contains("shell data"));
        assert_eq!(f.body("input")["data"], "x");
        assert!(
            f.calls()
                .contains(&"DELETE /api/workspace/lab/shells/ws:shell:1".to_string())
        );
    }
}
