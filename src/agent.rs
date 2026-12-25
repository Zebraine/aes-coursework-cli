use std::collections::HashSet;
use std::io::{self, Read};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tokio::{signal, time::sleep};

use crate::api::{Api, check_id, field};
use crate::cli::{Run, RunMode};
use crate::config::State;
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

fn terminal(run: &Value) -> bool {
    !run["finishedAt"].is_null()
        || matches!(
            run["status"].as_str(),
            Some("completed" | "failed" | "cancelled" | "resource_limit_exceeded" | "idle_timeout")
        )
}

async fn stage(api: &Api, paths: &[PathBuf]) -> Result<Vec<String>> {
    if paths.is_empty() {
        return Ok(Vec::new());
    }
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
    let result = api.post("workspace/uploads", payload).await?;
    let uploads = result["uploads"]
        .as_array()
        .context("missing staged uploads")?;
    ensure!(
        uploads.len() == paths.len(),
        "server staged a different number of attachments"
    );
    uploads
        .iter()
        .map(|u| field(u, "id").map(str::to_owned))
        .collect()
}

pub fn display_trace(event: &Value) {
    eprintln!(
        "[{}] {}",
        event["stepStatus"].as_str().unwrap_or("?"),
        event["stepName"].as_str().unwrap_or("?")
    );
    for key in [
        "inputSummaryMarkdown",
        "outputSummaryMarkdown",
        "errorMarkdown",
    ] {
        if let Some(summary) = event[key].as_str().filter(|s| !s.is_empty()) {
            eprintln!("{summary}");
        }
    }
}

async fn follow(api: &Api, id: &str, delay: Duration) -> Result<Value> {
    let mut seen = HashSet::new();
    loop {
        let result = trace(api, id)
            .await
            .with_context(|| format!("failed to poll {id}, check cw trace {id}"))?;
        for (index, event) in result["trace"]
            .as_array()
            .context("missing trace")?
            .iter()
            .enumerate()
        {
            let key = event["id"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| index.to_string());
            if seen.insert((
                key,
                event["stepStatus"].as_str().unwrap_or_default().to_owned(),
            )) {
                display_trace(event);
            }
        }
        if terminal(&result["run"]) {
            return Ok(result);
        }
        sleep(delay).await;
    }
}

pub async fn run(api: &Api, state: &mut State, args: Run, json_output: bool) -> Result<u8> {
    ensure!(
        args.open_file.len() <= 12 && args.attach.len() <= 12,
        "at most 12 open files and 12 attachments"
    );
    let prompt = if let Some(text) = args.prompt {
        text
    } else if let Some(path) = args.file {
        std::fs::read_to_string(&path).with_context(|| format!("cannot read {}", path.display()))?
    } else {
        let mut text = String::new();
        io::stdin().read_to_string(&mut text)?;
        text
    };
    ensure!(!prompt.trim().is_empty(), "prompt is empty");
    ensure!(
        prompt.split_whitespace().next() != Some("/new"),
        "workspace reset is not supported"
    );
    let recent = list(api, 20).await?;
    for run in recent["runs"].as_array().context("missing runs")? {
        if !terminal(run) {
            let id = field(run, "id")?;
            bail!("active run {id}, inspect with cw trace {id} or stop with cw stop {id}");
        }
    }
    if matches!(args.run_mode, RunMode::NewSubtask) {
        eprintln!("Requesting new_subtask. Some AES versions ignore runMode.");
    }
    let ids = stage(api, &args.attach).await?;
    let body = json!({"prompt":prompt,"mode":"work","runMode":args.run_mode,
        "openFiles":args.open_file,"attachmentIds":ids});
    // Once submission starts, wait for its ID even if interrupted so we can stop that exact run.
    let submit = api.post(RUNS, body);
    let interrupt = signal::ctrl_c();
    tokio::pin!(submit, interrupt);
    let mut interrupted = false;
    let submitted = tokio::select! {
        biased;
        signal = &mut interrupt => {signal?; interrupted = true; submit.await?},
        result = &mut submit => result?,
    };
    if let Some(command) = submitted.get("command") {
        if json_output {
            println!("{submitted}");
        } else {
            println!("{}", field(command, "markdown")?);
        }
        eprintln!("Server returned a slash command. No run was created.");
        return Ok(1);
    }
    let id = check_id(field(&submitted["run"], "id")?)?;
    eprintln!("Run {id}");
    state.config.last_run_id = Some(id.to_owned());
    let save = state.save();
    if let Err(err) = &save {
        eprintln!("Warning: {err:#}. Use the explicit run ID {id}.");
    }
    let mut result = tokio::select! {
        biased;
        signal = &mut interrupt, if !interrupted => {signal?; None},
        _ = std::future::ready(()), if interrupted => None,
        result = follow(api,id,Duration::from_millis(args.poll_ms)) => Some(result?),
    };
    let Some(ref mut result) = result else {
        eprintln!("Stopping run {id}");
        let stopped = action(api, id, "stop").await?;
        if json_output {
            println!("{stopped}");
        }
        return Ok(130);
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
    eprintln!("Run {id} {status}");
    if let Some(error) = result["run"]["errorMessage"].as_str() {
        eprintln!("{error}");
    }
    if !args.no_mirror
        && let Some(dir) = args.mirror_dir.or_else(|| state.config.mirror_dir.clone())
    {
        match mirror::sync(api, dir, Some(format!("Courseworks run {id}")), &state.path).await {
            Ok(report) => result["mirror"] = json!(report),
            Err(err) => {
                eprintln!("Mirror failed: {err:#}");
                result["mirror"] = json!({"error":format!("{err:#}")});
                failed = true;
            }
        }
    }
    if json_output {
        println!("{result}");
    } else if let Some(answer) = result["run"]["finalAnswerMarkdown"]
        .as_str()
        .or_else(|| result["run"]["responseMarkdown"].as_str())
    {
        println!("{answer}");
    }
    Ok(u8::from(failed))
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
}
