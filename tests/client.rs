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
