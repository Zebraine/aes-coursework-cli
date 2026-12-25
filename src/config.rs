use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tempfile::NamedTempFile;

use crate::api::{Api, field, normalize_url};
use crate::cli::{Cli, Command, Login};

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub base_url: String,
    token: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    token_scope: Option<String>,
    email: Option<String>,
    user_id: Option<String>,
    role: Option<String>,
    class_name: Option<String>,
    pub mirror_dir: Option<PathBuf>,
    pub last_run_id: Option<String>,
}

#[derive(Clone)]
pub struct State {
    pub path: PathBuf,
    pub config: Config,
}

impl State {
    pub fn load(cli: &Cli) -> Result<(Self, Api)> {
        let mut path = match &cli.config {
            Some(path) => path.clone(),
            None => dirs::config_dir()
                .context("provide --config to select a config path")?
                .join("cw-cli/config.json"),
        };
        let mut config = read(&path)?;
        let url = cli.url.as_deref().unwrap_or(&config.base_url);
        ensure!(
            !url.is_empty(),
            "specify --url or CW_URL, or sign in with cw login"
        );
        let base = normalize_url(url)?;
        let login = matches!(cli.command, Command::Login(_));
        let server_changed =
            !config.base_url.is_empty() && normalize_url(&config.base_url)? != base;
        let scope = cli.token.as_ref().map(|token| {
            uuid::Uuid::new_v5(
                &uuid::Uuid::NAMESPACE_URL,
                format!("{base}\n{token}").as_bytes(),
            )
            .to_string()
        });
        let token_changed = matches!((&config.token, &cli.token), (Some(a),Some(b)) if a != b)
            || matches!((&config.token_scope,&scope), (Some(a),Some(b)) if a != b);
        let doctor = matches!(cli.command, Command::Doctor);
        if doctor && server_changed && scope.is_none() {
            // Probe a new origin without carrying over credentials or local mirror state.
            config = Config::default();
        } else if !login && (server_changed || token_changed) {
            // Keep temporary overrides separate from saved credentials and mirror settings.
            let scope = scope
                .as_deref()
                .context("specify --token or CW_TOKEN for this server")?;
            path = path.with_added_extension(format!("{scope}.json"));
            config = read(&path)?;
        }
        if login && server_changed {
            config = Config::default();
        }
        config.base_url = base;
        if !login && config.token.is_none() {
            config.token_scope = scope;
        }
        let token = cli
            .token
            .clone()
            .or_else(|| config.token.clone())
            .unwrap_or_default();
        ensure!(
            login || doctor || matches!(cli.command, Command::Logout { .. }) || !token.is_empty(),
            "sign in with cw login or specify CW_TOKEN"
        );
        let api = Api::new(&config.base_url, token)?;
        Ok((Self { path, config }, api))
    }

    pub fn save(&self) -> Result<()> {
        write(&self.path, &self.config)
            .with_context(|| format!("cannot save {}", self.path.display()))
    }

    pub async fn save_async(&self) -> Result<()> {
        let path = self.path.clone();
        let config = self.config.clone();
        tokio::task::spawn_blocking(move || write(&path, &config))
            .await?
            .with_context(|| format!("cannot save {}", self.path.display()))
    }

    pub fn clear_account(&mut self, all: bool) -> Result<()> {
        if all {
            return match fs::remove_file(&self.path) {
                Ok(()) => Ok(()),
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => {
                    Err(err).with_context(|| format!("cannot remove {}", self.path.display()))
                }
            };
        }
        self.config = Config {
            base_url: self.config.base_url.clone(),
            mirror_dir: self.config.mirror_dir.clone(),
            ..Config::default()
        };
        self.save()
    }

    pub async fn login(&mut self, api: &Api, args: Login, json_output: bool) -> Result<u8> {
        let password = if let Some(value) = args.password {
            value
        } else if args.password_stdin {
            let mut value = String::new();
            io::stdin().read_line(&mut value)?;
            value.trim_end_matches(['\n', '\r']).to_owned()
        } else {
            rpassword::prompt_password("Password: ")?
        };
        ensure!(!password.is_empty(), "password is empty");
        let mut body = json!({"email":args.email,"password":password});
        if let Some(id) = &args.account_id {
            body["accountId"] = json!(id);
        }
        let mut response = api.post("auth/login", body.clone()).await?;
        if response["requiresAccountSelection"] == true {
            let accounts = response["accounts"]
                .as_array()
                .context("missing account list")?;
            for account in accounts {
                let label = ["name", "role", "courseName", "className"]
                    .into_iter()
                    .filter_map(|k| account[k].as_str())
                    .collect::<Vec<_>>()
                    .join(" / ");
                eprintln!("{}  {label}", field(account, "id")?);
            }
            let id = if let Some(id) = args.account_id {
                id
            } else if io::stdin().is_terminal() && !json_output {
                prompt("Account ID: ")?
            } else {
                if json_output {
                    println!("{response}");
                }
                bail!("select an account with --account-id ID");
            };
            ensure!(accounts.iter().any(|a| a["id"] == id), "unknown account ID");
            body["accountId"] = json!(id);
            response = api.post("auth/login", body).await?;
        }
        let user = &response["user"];
        let id = field(user, "id")?;
        let token = field(&response, "token")?;
        ensure!(!token.is_empty(), "empty login token");
        let config = &mut self.config;
        if config.token_scope.is_some()
            || config
                .user_id
                .as_deref()
                .is_some_and(|previous| previous != id)
        {
            config.last_run_id = None;
            config.mirror_dir = None;
        }
        config.user_id = Some(id.to_owned());
        config.token_scope = None;
        config.token = Some(token.to_owned());
        config.email = Some(field(user, "email")?.into());
        config.role = Some(field(user, "role")?.into());
        config.class_name = user["className"].as_str().map(str::to_owned);
        self.save()?;
        if json_output {
            println!("{}", json!({"user":user}));
        } else {
            println!("Signed in as {} ({id})", field(user, "email")?);
        }
        Ok(0)
    }
}

fn read(path: &Path) -> Result<Config> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("invalid config at {}", path.display())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Config::default()),
        Err(err) => Err(err).with_context(|| format!("cannot read {}", path.display())),
    }
}

pub fn write(path: &Path, value: &impl Serialize) -> Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let mut file = NamedTempFile::new_in(parent)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.as_file()
            .set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    serde_json::to_writer_pretty(&mut file, value)?;
    writeln!(file)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

pub fn prompt(label: &str) -> Result<String> {
    eprint!("{label}");
    io::stderr().flush()?;
    let mut value = String::new();
    io::stdin().read_line(&mut value)?;
    Ok(value.trim().to_owned())
}
