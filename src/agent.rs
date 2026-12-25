use std::collections::HashMap;
use std::io::Read;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tokio::time::sleep;

use crate::api::{Api, check_id, field};
use crate::cli::{Artifact, RunMode};
use crate::config::State;
use crate::events::{Cancelled, RunContext, RunEvent};
use crate::mirror;

const RUNS: &str = "agent/runs";

pub async fn list(api: &Api, limit: usize) -> Result<Value> {
    let mut result = api.get(RUNS).await?;
    result["runs"]
        .as_array_mut()
        .context("missing runs array")?
        .truncate(limit);
    Ok(result)
}

pub async fn resolve(api: &Api, state: &State, explicit: Option<String>) -> Result<String> {
    let id = match explicit.or_else(|| state.config.last_run_id.clone()) {
        Some(id) => id,
        None => field(&list(api, 1).await?["runs"][0], "id")
            .context("no recent runs available")?
            .to_owned(),
    };
    check_id(&id)?;
    Ok(id)
}

pub async fn trace(api: &Api, id: &str) -> Result<Value> {
    let mut result = api.get(&format!("{RUNS}/{id}")).await?;
    field(&result["run"], "status")?;
    let mut trace = api.get(&format!("{RUNS}/{id}/trace")).await?;
    ensure!(trace["trace"].is_array(), "missing trace array");
    result["trace"] = trace["trace"].take();
    Ok(result)
}

pub async fn action(api: &Api, id: &str, action: &str) -> Result<Value> {
    api.post(&format!("{RUNS}/{id}/{action}"), json!({})).await
}

pub(crate) fn terminal(run: &Value) -> bool {
    !run["finishedAt"].is_null()
        || matches!(
            run["status"].as_str(),
            Some("completed" | "failed" | "cancelled" | "resource_limit_exceeded" | "idle_timeout")
        )
}

fn read_attachments(paths: &[PathBuf]) -> Result<Value> {
    let mut files = Vec::new();
    let mut bytes = 0u64;
    for path in paths {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("expected a UTF-8 file name")?;
        let file =
            std::fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        ensure!(
            file.metadata()?.is_file(),
            "{} is not a regular file",
            path.display()
        );
        // AES applies a 16 MiB limit to the entire JSON request, including base64.
        let mut contents = Vec::new();
        bytes += file
            .take(12 * 1024 * 1024 - bytes)
            .read_to_end(&mut contents)? as u64;
        ensure!(
            bytes < 12 * 1024 * 1024,
            "attachments exceed the AES request size limit"
        );
        ensure!(!contents.is_empty(), "empty attachment: {}", path.display());
        files.push(json!({"name": name, "mimeType": mime_guess::from_path(path).first_or_octet_stream().essence_str(),
            "contentBase64": STANDARD.encode(contents)}));
    }
    let payload = json!({"files":files});
    ensure!(
        serde_json::to_vec(&payload)?.len() <= 16 * 1024 * 1024,
        "attachments exceed 16 MiB encoded"
    );
    Ok(payload)
}

async fn stage(api: &Api, paths: Vec<PathBuf>) -> Result<Vec<String>> {
    let count = paths.len();
    if count == 0 {
        return Ok(Vec::new());
    }
    let payload = tokio::task::spawn_blocking(move || read_attachments(&paths)).await??;
    let result = api.post("workspace/uploads", payload).await?;
    let uploads = result["uploads"]
        .as_array()
        .context("missing staged uploads")?;
    ensure!(
        uploads.len() == count,
        "server staged a different number of attachments"
    );
    uploads
        .iter()
        .map(|u| field(u, "id").map(str::to_owned))
        .collect()
}

#[derive(Debug)]
pub enum Outcome {
    Completed { payload: Value, failed: bool },
    Interrupted(Value),
    Command(Value),
}

pub struct Prompt {
    pub text: String,
    pub open_files: Vec<String>,
    pub attachments: Vec<PathBuf>,
    pub mode: RunMode,
    pub selection: Option<String>,
}

pub struct WatchOptions {
    pub interval: Duration,
    pub mirror_dir: Option<PathBuf>,
    pub detach_on_interrupt: bool,
}

pub fn active(list: &Value) -> Result<Option<&str>> {
    list["runs"]
        .as_array()
        .context("missing runs array")?
        .iter()
        .find(|run| !terminal(run))
        .map(|run| field(run, "id"))
        .transpose()
}

pub(crate) fn selection_spec(spec: &str) -> Result<(&str, usize, usize)> {
    let (path, range) = spec
        .rsplit_once(':')
        .context("expected --selection PATH:START[-END]")?;
    ensure!(!path.trim().is_empty(), "missing remote selection path");
    let (first, last) = range.split_once('-').unwrap_or((range, range));
    let start = first.parse().context("invalid selection start line")?;
    let end = last.parse().context("invalid selection end line")?;
    ensure!(
        start >= 1 && end >= start,
        "selection requires 1 <= START <= END"
    );
    Ok((path, start, end))
}

fn selected_text(content: &str, start: usize, end: usize) -> Result<String> {
    let mut text = String::new();
    let mut units = 0;
    for (i, line) in content.lines().enumerate().skip(start - 1) {
        if i + 1 > start {
            text.push('\n');
            units += 1;
        }
        // AES calls JS String.slice(0,6000), so count UTF-16 code units.
        units += line.encode_utf16().count();
        ensure!(
            units <= 6000,
            "selection exceeds the 6,000 UTF-16 unit limit, choose fewer lines"
        );
        text.push_str(line);
        if i + 1 == end {
            return Ok(text);
        }
    }
    bail!("selection ends at line {end}, beyond the end of the remote file")
}

async fn prepare(api: &Api, prompt: Prompt, ctx: &RunContext) -> Result<Value> {
    ensure!(
        prompt.open_files.len() <= 12 && prompt.attachments.len() <= 12,
        "at most 12 open files and 12 attachments"
    );
    ensure!(!prompt.text.trim().is_empty(), "prompt is empty");
    ensure!(
        prompt.text.split_whitespace().next() != Some("/new"),
        "workspace reset is not supported"
    );
    let selection = prompt
        .selection
        .as_deref()
        .map(selection_spec)
        .transpose()?;
    if let Some(id) = active(&list(api, 20).await?)? {
        bail!("active run {id}, follow with cw follow {id} or stop with cw stop {id}");
    }
    if matches!(prompt.mode, RunMode::NewSubtask) {
        ctx.emit(RunEvent::Warning(
            "Requesting new_subtask. Some AES versions ignore runMode.".into(),
        ));
    }
    let mut body = json!({"prompt":prompt.text,"mode":"work","runMode":prompt.mode,"openFiles":prompt.open_files});
    if let Some((path, start, end)) = selection {
        let file = api.query("workspace/file", &[("path", path)]).await?;
        let text = selected_text(field(&file, "content")?, start, end)?;
        body["selection"] = json!({"filePath":path,"text":text,"startLine":start,"endLine":end});
    }
    body["attachmentIds"] = json!(stage(api, prompt.attachments).await?);
    Ok(body)
}

pub async fn run(
    api: &Api,
    state: &mut State,
    prompt: Prompt,
    options: WatchOptions,
    ctx: &RunContext,
) -> Result<Outcome> {
    let body = ctx.cancellable(prepare(api, prompt, ctx)).await?;
    // After submission, don't discard the server's reply on cancellation. We need
    // the actual ID in order to stop precisely this run.
    ctx.check()?;
    let submitted = api.post(RUNS, body).await?;
    if submitted.get("command").is_some() {
        ctx.emit(RunEvent::Warning(
            "Server returned a slash command. No run was created.".into(),
        ));
        return Ok(Outcome::Command(submitted));
    }
    let id = check_id(field(&submitted["run"], "id")?)?;
    ctx.emit(RunEvent::Submitted { run_id: id.into() });
    watch(api, state, id, options, ctx, None).await
}

pub async fn follow(
    api: &Api,
    state: &mut State,
    explicit: Option<String>,
    options: WatchOptions,
    ctx: &RunContext,
) -> Result<Outcome> {
    let id = if let Some(id) = explicit {
        id
    } else {
        let recent = ctx.cancellable(list(api, 20)).await?;
        active(&recent)?
            .or(state.config.last_run_id.as_deref())
            .or_else(|| recent["runs"][0]["id"].as_str())
            .context("no recent runs available")?
            .to_owned()
    };
    let id = check_id(&id)?;
    // Don't replace a good last_run_id on a typo or an inaccessible run.
    let first = match ctx.cancellable(trace(api, id)).await {
        Ok(result) => result,
        Err(err) if err.is::<Cancelled>() => {
            return Ok(interrupt(api, id, options.detach_on_interrupt, ctx).await);
        }
        Err(err) => return Err(err),
    };
    watch(api, state, id, options, ctx, Some(first)).await
}

#[derive(Default)]
struct Progress {
    snapshot: Value,
    steps: HashMap<String, Value>,
}

const PROGRESS_FIELDS: [&str; 7] = [
    "prompt",
    "status",
    "currentStep",
    "responseMarkdown",
    "finalAnswerMarkdown",
    "errorMessage",
    "finishedAt",
];

pub(crate) fn snapshot(run: &Value, id: &str) -> Value {
    let mut snapshot = json!({"id":id});
    for key in PROGRESS_FIELDS {
        if let Some(value) = run.get(key) {
            snapshot[key] = value.clone();
        }
    }
    snapshot
}

impl Progress {
    fn update(&mut self, ctx: &RunContext, id: &str, result: &Value) -> Result<()> {
        let run = &result["run"];
        let status = field(run, "status")?;
        if self.snapshot["status"] != status {
            ctx.emit(RunEvent::StatusChanged {
                run_id: id.into(),
                status: status.into(),
            });
        }
        // Do not copy the entire detail payload (trace events, artifacts and
        // build logs) into the UI queue on each poll.
        if PROGRESS_FIELDS
            .iter()
            .any(|key| self.snapshot[*key] != run[*key])
        {
            self.snapshot = snapshot(run, id);
            ctx.emit(RunEvent::RunProgress {
                run: self.snapshot.clone(),
            });
        }
        for (index, step) in result["trace"]
            .as_array()
            .context("missing trace")?
            .iter()
            .enumerate()
        {
            let key = step["id"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| index.to_string());
            // A running step can gain output before its status changes.
            if self.steps.get(&key) != Some(step) {
                self.steps.insert(key, step.clone());
                ctx.emit(RunEvent::TraceStep(step.clone()));
            }
        }
        Ok(())
    }
}

async fn poll(
    api: &Api,
    id: &str,
    delay: Duration,
    ctx: &RunContext,
    mut first: Option<Value>,
) -> Result<Value> {
    let mut progress = Progress::default();
    loop {
        let result = match first.take() {
            Some(result) => result,
            None => trace(api, id)
                .await
                .with_context(|| format!("failed to poll {id}, check cw follow {id}"))?,
        };
        progress.update(ctx, id, &result)?;
        if terminal(&result["run"]) {
            return Ok(result);
        }
        sleep(delay).await;
    }
}

async fn interrupt(api: &Api, id: &str, detach: bool, ctx: &RunContext) -> Outcome {
    if detach {
        ctx.emit(RunEvent::Warning(format!(
            "Detached from run {id}. Resume with cw follow {id}."
        )));
        return Outcome::Interrupted(json!({"runId":id,"detached":true}));
    }
    ctx.emit(RunEvent::Stopping { run_id: id.into() });
    let stopped = match tokio::time::timeout(Duration::from_secs(15), action(api, id, "stop")).await
    {
        Ok(Ok(response)) => return Outcome::Interrupted(response),
        Ok(Err(err)) => format!("{err:#}"),
        Err(_) => "stop request timed out".into(),
    };
    ctx.emit(RunEvent::Warning(format!(
        "Could not confirm stop for {id}: {stopped}. Check cw trace {id}."
    )));
    Outcome::Interrupted(json!({"runId":id,"stopped":false,"error":stopped}))
}

async fn watch(
    api: &Api,
    state: &mut State,
    id: &str,
    options: WatchOptions,
    ctx: &RunContext,
    first: Option<Value>,
) -> Result<Outcome> {
    state.config.last_run_id = Some(id.to_owned());
    let save = state.save_async().await;
    if let Err(err) = &save {
        ctx.emit(RunEvent::Warning(format!(
            "{err:#}. Use the explicit run ID {id}."
        )));
    }
    let mut result = match ctx
        .cancellable(poll(api, id, options.interval, ctx, first))
        .await
    {
        Ok(data) => data,
        Err(err) if err.is::<Cancelled>() => {
            return Ok(interrupt(api, id, options.detach_on_interrupt, ctx).await);
        }
        Err(err) => return Err(err),
    };
    let status = field(&result["run"], "status")?;
    let mut failed = save.is_err()
        || matches!(
            status,
            "failed"
                | "cancelled"
                | "resource_limit_exceeded"
                | "idle_timeout"
                | "build_failed"
                | "qemu_failed"
        );
    let mut interrupted = false;
    if let Some(dir) = options.mirror_dir {
        match mirror::sync(
            api,
            dir,
            Some(format!("Courseworks run {id}")),
            &state.path,
            ctx,
        )
        .await
        {
            Ok(report) => result["mirror"] = json!(report),
            Err(err) => {
                result["mirror"] = json!({"error":format!("{err:#}")});
                interrupted = err.is::<Cancelled>();
                failed = true;
            }
        }
    }
    ctx.emit(RunEvent::Finished {
        run: result["run"].clone(),
        trace: result["trace"].clone(),
    });
    if interrupted {
        return Ok(Outcome::Interrupted(result));
    }
    Ok(Outcome::Completed {
        payload: result,
        failed,
    })
}

impl Artifact {
    pub fn key(self) -> &'static str {
        match self {
            Self::Build => "buildRun",
            Self::Smoke => "qemuSmokeRun",
        }
    }

    pub async fn execute(
        self,
        api: &Api,
        state: &State,
        run: Option<String>,
        ctx: &RunContext,
    ) -> Result<Value> {
        let id = ctx.cancellable(resolve(api, state, run)).await?;
        let (endpoint, prefix) = match self {
            Self::Build => ("build", "build"),
            Self::Smoke => ("qemu-smoke", "qemu"),
        };
        ctx.emit(RunEvent::StatusChanged {
            run_id: id.clone(),
            status: format!("{prefix}_running"),
        });
        let payload = ctx
            .cancellable(action(api, &id, endpoint))
            .await
            .inspect_err(|err| {
                if err.is::<Cancelled>() {
                    ctx.emit(RunEvent::Warning(format!(
                        "The server may still be running {endpoint}. Check cw trace {id}."
                    )));
                }
            })?;
        let status = field(&payload[self.key()], "status")?;
        ctx.emit(RunEvent::StatusChanged {
            run_id: id,
            status: format!("{prefix}_{status}"),
        });
        Ok(payload)
    }

    pub async fn analyze(
        self,
        api: &Api,
        state: &State,
        artifact: Option<String>,
        run: Option<String>,
    ) -> Result<Value> {
        let (collection, endpoint) = match self {
            Self::Build => ("buildRuns", "build-runs"),
            Self::Smoke => ("qemuSmokeRuns", "qemu-smoke-runs"),
        };
        let id = if let Some(id) = artifact {
            id
        } else {
            let id = resolve(api, state, run).await?;
            let detail = api.get(&format!("{RUNS}/{id}")).await?;
            field(&detail["run"][collection][0], "id")
                .with_context(|| format!("no {} artifact found for run {id}", self.key()))?
                .to_owned()
        };
        check_id(&id)?;
        api.post(&format!("agent/{endpoint}/{id}/analyze"), json!({}))
            .await
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn terminal_states_follow_aes() {
        for status in [
            "created",
            "planning",
            "waiting_user_confirmation",
            "build_success",
            "qemu_failed",
        ] {
            assert!(!terminal(&json!({"status":status,"finishedAt":null})));
            assert!(terminal(&json!({"status":status,"finishedAt":"now"})));
        }
        for status in [
            "completed",
            "failed",
            "cancelled",
            "resource_limit_exceeded",
            "idle_timeout",
        ] {
            assert!(terminal(&json!({"status":status})));
        }
    }

    #[test]
    fn selections_match_js_limits_and_crlf() {
        assert_eq!(selection_spec("p:a:2").unwrap(), ("p:a", 2, 2));
        for spec in ["a:0", "a:2-1", ":3", "a:1-2-3", "a:", "a:3-", "a"] {
            assert!(selection_spec(spec).is_err());
        }
        assert_eq!(selected_text("a\r\n\r\nb\n", 2, 3).unwrap(), "\nb");
        assert!(selected_text("a\n", 2, 2).is_err());
        assert!(selected_text(&"🦀".repeat(3000), 1, 1).is_ok());
        assert!(selected_text(&"🦀".repeat(3001), 1, 1).is_err());
    }

    #[test]
    fn streaming_updates_without_a_status_transition() {
        let (ctx, mut rx, _cancel) = RunContext::channel();
        let mut progress = Progress::default();
        let mut data = json!({"run":{"status":"planning","prompt":"task","buildRuns":[{"log":"large"}]},
            "trace":[{"id":"t","stepStatus":"running","stepName":"read"}]});
        progress.update(&ctx, "r", &data).unwrap();
        while rx.try_recv().is_ok() {}
        data["run"]["currentStep"] = json!("review");
        data["run"]["responseMarkdown"] = json!("first part");
        data["trace"][0]["outputSummaryMarkdown"] = json!("file loaded");
        progress.update(&ctx, "r", &data).unwrap();
        progress.update(&ctx, "r", &data).unwrap();
        let RunEvent::RunProgress { run } = rx.try_recv().unwrap() else {
            panic!()
        };
        assert_eq!(run["prompt"], "task");
        assert_eq!(run["currentStep"], "review");
        assert_eq!(run["responseMarkdown"], "first part");
        assert!(run.get("buildRuns").is_none());
        assert!(
            matches!(rx.try_recv(),Ok(RunEvent::TraceStep(step)) if step["outputSummaryMarkdown"]=="file loaded")
        );
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn events_only_report_transitions() {
        let (ctx, mut rx, _cancel) = RunContext::channel();
        let mut tracker = Progress::default();
        let mut result =
            json!({"run":{"status":"planning"},"trace":[{"id":"e","stepStatus":"running"}]});
        tracker.update(&ctx, "r", &result).unwrap();
        tracker.update(&ctx, "r", &result).unwrap();
        result["run"]["status"] = json!("completed");
        result["trace"][0]["stepStatus"] = json!("success");
        tracker.update(&ctx, "r", &result).unwrap();
        for (run_status, step_status) in [("planning", "running"), ("completed", "success")] {
            assert!(
                matches!(rx.try_recv(),Ok(RunEvent::StatusChanged{run_id,status}) if status==run_status && run_id=="r")
            );
            assert!(
                matches!(rx.try_recv(),Ok(RunEvent::RunProgress{run}) if run["status"]==run_status && run["id"]=="r")
            );
            assert!(
                matches!(rx.try_recv(),Ok(RunEvent::TraceStep(step)) if step["stepStatus"]==step_status)
            );
        }
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn service_emits_completion_or_cancels_the_exact_inflight_submission() {
        use axum::{
            Json, Router,
            routing::{get, post},
        };
        use tokio::net::TcpListener;
        for interrupted in [false, true] {
            let (ctx, mut events, cancel) = RunContext::channel();
            let app = Router::new()
                .route(
                    "/api/agent/runs",
                    get(async || Json(json!({"runs":[]}))).post(move || {
                        if interrupted {
                            cancel.send_replace(true);
                        }
                        async { Json(json!({"run":{"id":"submitted","status":"created"}})) }
                    }),
                )
                .route(
                    "/api/agent/runs/submitted",
                    get(async || Json(json!({"run":{"id":"submitted","status":"completed"}}))),
                )
                .route(
                    "/api/agent/runs/submitted/trace",
                    get(async || Json(json!({"trace":[]}))),
                )
                .route(
                    "/api/agent/runs/submitted/stop",
                    post(async || Json(json!({"run":{"id":"submitted","status":"cancelled"}}))),
                );
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let api = Api::new(
                &format!("http://{}", listener.local_addr().unwrap()),
                "fixture".into(),
            )
            .unwrap();
            let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
            let dir = tempfile::TempDir::new_in(
                std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("target"),
            )
            .unwrap();
            let mut state = State {
                path: dir.path().join("config.json"),
                config: Default::default(),
            };
            let prompt = Prompt {
                text: "check".into(),
                attachments: vec![],
                open_files: vec![],
                mode: RunMode::ContinueSubtask,
                selection: None,
            };
            let options = WatchOptions {
                interval: Duration::from_secs(1),
                mirror_dir: None,
                detach_on_interrupt: false,
            };
            let result = tokio::time::timeout(
                Duration::from_secs(5),
                run(&api, &mut state, prompt, options, &ctx),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(state.config.last_run_id.as_deref(), Some("submitted"));
            assert!(
                matches!(events.try_recv(),Ok(RunEvent::Submitted{run_id}) if run_id=="submitted")
            );
            if interrupted {
                assert!(
                    matches!(result,Outcome::Interrupted(data) if data["run"]["status"]=="cancelled")
                );
                assert!(
                    matches!(events.try_recv(),Ok(RunEvent::Stopping{run_id}) if run_id=="submitted")
                );
            } else {
                assert!(matches!(result, Outcome::Completed { failed: false, .. }));
                assert!(
                    matches!(events.try_recv(),Ok(RunEvent::StatusChanged{status,..}) if status=="completed")
                );
                assert!(
                    matches!(events.try_recv(), Ok(RunEvent::RunProgress {run}) if run["id"]=="submitted")
                );
                assert!(
                    matches!(events.try_recv(),Ok(RunEvent::Finished{run,trace}) if run["id"]=="submitted" && trace==json!([]))
                );
            }
            assert!(events.try_recv().is_err());
            server.abort();
        }
    }
}
