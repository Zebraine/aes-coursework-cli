use std::time::Instant;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use crate::api::{Api, check_id, field};
use crate::cli::AiCommand;

// Keep personal keys and class invitation codes out of both output formats.
fn sanitize(value: &mut Value) {
    match value {
        Value::Object(obj) => {
            obj.remove("apiKey");
            obj.remove("invitationCode");
            obj.values_mut().for_each(sanitize);
        }
        Value::Array(values) => values.iter_mut().for_each(sanitize),
        _ => (),
    }
}

pub async fn status(api: &Api) -> Result<Value> {
    let (settings, provider) =
        tokio::try_join!(api.get("ai/settings"), api.get("ai/class-provider"))?;
    ensure!(
        settings["settings"]["configured"].is_boolean(),
        "missing AI configuration status"
    );
    ensure!(
        provider.get("assignment").is_some(),
        "missing class assignment status"
    );
    let mut status = json!({"settings":settings["settings"],"classProvider":provider});
    sanitize(&mut status);
    Ok(status)
}

fn effort_body(settings: &Value, level: &str) -> Result<Value> {
    ensure!(
        settings["configured"] == true,
        "AI is not configured. Select a personal profile with cw ai use PROFILE_ID."
    );
    // AES reads effective settings but PUT updates the selected personal profile.
    // Copying class settings here could pair another endpoint with a personal key.
    ensure!(
        settings["managedByClass"] != true,
        "AI is managed by the class. Select a personal profile before changing effort."
    );
    let url = field(settings, "baseUrl")?;
    let model = field(settings, "model")?;
    ensure!(
        !url.trim().is_empty() && !model.trim().is_empty(),
        "AI settings need a base URL and model"
    );
    let mut body = json!({"baseUrl":url,"model":model,"reasoningEffort":level});
    for key in ["temperature", "contextWindowTokens"] {
        if !settings[key].is_null() {
            body[key] = settings[key].clone();
        }
    }
    Ok(body)
}

pub async fn execute(api: &Api, command: &AiCommand) -> Result<Value> {
    let mut result = match command {
        AiCommand::Status => return status(api).await,
        AiCommand::Profiles => api.get("ai/profiles").await?,
        AiCommand::Use { class: true, .. } => {
            api.post("ai/class-provider/select", json!({})).await?
        }
        AiCommand::Use { profile_id, .. } => {
            let id = check_id(
                profile_id
                    .as_deref()
                    .context("provide a profile ID or --class")?,
            )?;
            api.post(&format!("ai/profiles/{id}/select"), json!({}))
                .await?
        }
        AiCommand::Effort { level } => {
            let current = api.get("ai/settings").await?;
            api.put("ai/settings", effort_body(&current["settings"], level)?)
                .await?
        }
        AiCommand::Test { profile } => {
            let body = match profile {
                Some(id) => json!({"profileId":check_id(id)?}),
                None => json!({}),
            };
            let start = Instant::now();
            let response = api.post("ai/profiles/test", body).await;
            let elapsed = start.elapsed().as_millis();
            match response {
                Ok(value) => {
                    json!({"ok":true,"message":field(&value,"message")?,"latencyMs":elapsed})
                }
                Err(error) => json!({"ok":false,"error":format!("{error:#}"),"latencyMs":elapsed}),
            }
        }
    };
    sanitize(&mut result);
    Ok(result)
}

fn text(value: &Value) -> String {
    match value {
        Value::Null => "-".into(),
        Value::String(s) if s.is_empty() => "-".into(),
        Value::String(s) => s.clone(),
        Value::Array(values) => values.iter().map(text).collect::<Vec<_>>().join(", "),
        _ => value.to_string(),
    }
}

pub fn display(command: &AiCommand, result: &Value) -> Result<()> {
    match command {
        AiCommand::Status | AiCommand::Effort { .. } => {
            let settings = &result["settings"];
            if settings["configured"] == true {
                println!(
                    "Model {}  |  {}  |  key {}",
                    text(&settings["model"]),
                    text(&settings["baseUrl"]),
                    text(&settings["apiKeyMasked"])
                );
                println!(
                    "Effort {}  |  options {}  |  context {} tokens",
                    text(&settings["reasoningEffort"]),
                    text(&settings["reasoningEffortOptions"]),
                    text(&settings["contextWindowTokens"])
                );
            } else {
                println!("AI not configured");
            }
            if let Some(provider) = result.get("classProvider") {
                let assignment = &provider["assignment"];
                if assignment.is_null() {
                    println!("No class provider assigned");
                } else {
                    println!(
                        "Class provider {}  |  enforced {}  |  active {}",
                        text(&assignment["profileName"]),
                        text(&assignment["enforced"]),
                        text(&settings["managedByClass"])
                    );
                    let quota = &assignment["quotaStatus"];
                    if !quota.is_null() {
                        println!(
                            "{}  |  {} / {} tokens used  |  {} remaining",
                            text(&quota["usageDate"]),
                            text(&quota["usedTokens"]),
                            text(&quota["dailyTokenLimit"]),
                            text(&quota["remainingTokens"])
                        );
                    }
                }
            }
        }
        AiCommand::Profiles => {
            let profiles = result["profiles"].as_array().context("missing profiles")?;
            if profiles.is_empty() {
                println!("No personal profiles");
            }
            for profile in profiles {
                println!(
                    "{}  {}  {}  {}  {}  selected={}  {}",
                    text(&profile["id"]),
                    text(&profile["name"]),
                    text(&profile["model"]),
                    text(&profile["level"]),
                    text(&profile["baseUrl"]),
                    text(&profile["selected"]),
                    text(&profile["apiKeyMasked"])
                );
            }
        }
        AiCommand::Use { class: true, .. } => println!(
            "Selected class provider {}",
            text(&result["assignment"]["profileName"])
        ),
        AiCommand::Use { .. } => println!(
            "Selected {} ({})",
            text(&result["profile"]["name"]),
            text(&result["profile"]["id"])
        ),
        AiCommand::Test { .. } => {
            let key = if result["ok"] == true {
                "message"
            } else {
                "error"
            };
            println!("{} ms  {}", result["latencyMs"], text(&result[key]));
        }
    }
    Ok(())
}
