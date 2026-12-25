use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use tokio::time::timeout;

use crate::{
    agent, ai,
    api::{Api, field},
    mirror,
};

#[derive(Clone, Copy, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Pass,
    Warn,
    Fail,
}

#[derive(Serialize)]
struct Check {
    name: &'static str,
    status: Status,
    detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    latency_ms: Option<u128>,
}

impl Check {
    fn new(name: &'static str, status: Status, detail: impl Into<String>) -> Self {
        Self {
            name,
            status,
            detail: detail.into(),
            latency_ms: None,
        }
    }

    async fn probe(
        name: &'static str,
        on_error: Status,
        work: impl Future<Output = Result<(Status, String)>>,
    ) -> Self {
        let start = Instant::now();
        let mut check = match timeout(Duration::from_secs(15), work).await {
            Ok(Ok((status, detail))) => Self::new(name, status, detail),
            Ok(Err(err)) => Self::new(name, on_error, format!("{err:#}")),
            Err(_) => Self::new(name, on_error, "request timed out after 15 seconds"),
        };
        if name == "server_health" {
            check.latency_ms = Some(start.elapsed().as_millis());
        }
        check
    }
}

#[derive(Serialize)]
pub struct Report {
    pub ok: bool,
    checks: Vec<Check>,
}

impl Report {
    pub fn unavailable(reason: String) -> Self {
        let checks = vec![
            Check::new("server_health", Status::Fail, reason),
            Check::new("auth", Status::Fail, "configuration unavailable"),
            Check::new("workspace", Status::Fail, "configuration unavailable"),
            Check::new("ai_provider", Status::Fail, "configuration unavailable"),
            Check::new("active_run", Status::Warn, "configuration unavailable"),
            Check::new("mirror", Status::Warn, "configuration unavailable"),
        ];
        Self { ok: false, checks }
    }

    pub fn display(&self) {
        for check in &self.checks {
            let status = match check.status {
                Status::Pass => "pass",
                Status::Warn => "warn",
                Status::Fail => "fail",
            };
            let latency = check
                .latency_ms
                .map(|ms| format!(" ({ms} ms)"))
                .unwrap_or_default();
            println!("{status}  {:<14} {}{latency}", check.name, check.detail);
        }
    }
}

async fn health(api: &Api) -> Result<(Status, String)> {
    ensure!(
        api.health().await?["ok"] == true,
        "unexpected health response"
    );
    Ok((Status::Pass, "Courseworks reachable".into()))
}

async fn auth(api: &Api) -> Result<(Status, String)> {
    ensure!(api.has_token(), "sign in with cw login or provide CW_TOKEN");
    let me = api.get("auth/me").await?;
    let class = [
        &me["currentClass"]["className"],
        &me["inviteCode"]["className"],
        &me["className"],
    ]
    .iter()
    .find_map(|v| v.as_str())
    .unwrap_or("no class");
    Ok((
        Status::Pass,
        format!(
            "{} ({}, {})",
            field(&me, "email")?,
            field(&me, "role")?,
            class
        ),
    ))
}

async fn workspace(api: &Api) -> Result<(Status, String)> {
    ensure!(api.has_token(), "authentication required");
    let result = api.get("workspace/status").await?;
    let status = field(&result["workspace"], "status")?;
    ensure!(
        status == "ready",
        "workspace {status}, check cw whoami --init-workspace"
    );
    Ok((Status::Pass, status.into()))
}

async fn provider(api: &Api) -> Result<(Status, String)> {
    ensure!(api.has_token(), "authentication required");
    let result = ai::status(api).await?;
    let settings = &result["settings"];
    ensure!(
        settings["configured"] == true,
        "AI not configured, check cw ai profiles"
    );
    let model = field(settings, "model")?;
    ensure!(!model.trim().is_empty(), "no model selected");
    let quota = &result["classProvider"]["assignment"]["quotaStatus"];
    if let (Some(limit), Some(left)) = (
        quota["dailyTokenLimit"].as_u64(),
        quota["remainingTokens"].as_u64(),
    ) && limit > 0
        && left <= limit / 10
    {
        let description = if left == 0 { "exhausted" } else { "low" };
        return Ok((
            Status::Warn,
            format!("{model}, class quota {description} ({left}/{limit} tokens remaining)"),
        ));
    }
    Ok((Status::Pass, model.to_owned()))
}

async fn active(api: &Api) -> Result<(Status, String)> {
    ensure!(api.has_token(), "authentication required");
    let runs = agent::list(api, 20).await?;
    Ok(match agent::active(&runs)? {
        Some(id) => (
            Status::Warn,
            format!("run {id} active, use cw follow {id} or cw stop {id}"),
        ),
        None => (Status::Pass, "no active run".into()),
    })
}

async fn local_mirror(dir: Option<PathBuf>) -> Result<(Status, String)> {
    let root = dir.context("no mirror configured")?;
    let path = root.display().to_string();
    let clean = mirror::clean(root)
        .await
        .with_context(|| format!("cannot check {path}"))?;
    Ok(if clean {
        (Status::Pass, format!("{path} clean"))
    } else {
        (Status::Warn, format!("{path} has local changes"))
    })
}

pub async fn diagnose(api: &Api, mirror_dir: Option<PathBuf>) -> Report {
    let (server, account, workspace, ai, runs, mirror) = tokio::join!(
        Check::probe("server_health", Status::Fail, health(api)),
        Check::probe("auth", Status::Fail, auth(api)),
        Check::probe("workspace", Status::Fail, workspace(api)),
        Check::probe("ai_provider", Status::Fail, provider(api)),
        Check::probe("active_run", Status::Warn, active(api)),
        Check::probe("mirror", Status::Warn, local_mirror(mirror_dir)),
    );
    let ok = [&server, &account, &workspace, &ai]
        .iter()
        .all(|check| check.status == Status::Pass);
    Report {
        ok,
        checks: vec![server, account, workspace, ai, runs, mirror],
    }
}
