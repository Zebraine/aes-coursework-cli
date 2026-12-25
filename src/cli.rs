use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "cw", version, about, propagate_version = true)]
pub struct Cli {
    /// Courseworks origin, including any reverse proxy prefix
    #[arg(long, global = true, env = "CW_URL", value_name = "BASE_URL")]
    pub url: Option<String>,
    /// Bearer token (prefer CW_TOKEN to keep credentials out of process lists)
    #[arg(
        long,
        global = true,
        env = "CW_TOKEN",
        hide_env_values = true,
        value_name = "JWT"
    )]
    pub token: Option<String>,
    /// Write machine-readable results to stdout
    #[arg(long, global = true)]
    pub json: bool,
    /// Path to account and run state [default: ~/.config/cw-cli/config.json]
    #[arg(long, global = true, value_name = "PATH")]
    pub config: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Open the interactive Courseworks terminal UI (requires a TTY)
    ///
    /// Use F1–F3 for Chat, Files and Runs, /help for shortcuts, Ctrl+Q to quit.
    /// For automation, use the other commands with --json.
    Tui {
        /// Use this local Git mirror for read-only previews and automatic sync
        #[arg(long, value_name = "DIR")]
        mirror_dir: Option<PathBuf>,
        /// Time between active run polls in milliseconds
        #[arg(long, value_name = "MS", default_value_t = 1000, value_parser = clap::value_parser!(u64).range(1..))]
        poll_ms: u64,
        /// Seconds between idle conversation and run checks (0 disables idle sync)
        #[arg(long, value_name = "SECS", default_value_t = 5)]
        refresh_secs: u64,
    },
    /// Sign in and securely store the account
    Login(Login),
    /// Sign out and forget the current account locally
    Logout {
        /// Remove the active config file, including the URL and mirror path
        #[arg(long)]
        all: bool,
    },
    /// Check server, account, workspace, AI, active runs and local mirror
    Doctor,
    /// Inspect or select AI providers and adjust reasoning effort
    Ai {
        #[command(subcommand)]
        command: Option<AiCommand>,
    },
    /// Inspect the signed-in user and workspace
    Whoami {
        /// Initialize the workspace through Courseworks
        #[arg(long)]
        init_workspace: bool,
    },
    /// Submit a graded agent request and follow its trace
    Run(Run),
    /// Watch an existing run (active first, then last submitted or latest)
    Follow {
        run_id: Option<String>,
        #[command(flatten)]
        watch: Watch,
        /// Leave the server run running when interrupted
        #[arg(long)]
        detach_on_interrupt: bool,
    },
    /// List recent runs, newest first (server returns up to 20)
    Runs {
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Show run detail and trace (defaults to the last submitted or latest run)
    Trace { run_id: Option<String> },
    /// Stop a run (defaults to the last submitted or latest run)
    Stop { run_id: Option<String> },
    /// Run the server build for an agent run
    Build { run_id: Option<String> },
    /// Run the server QEMU smoke test after a successful build
    Smoke { run_id: Option<String> },
    /// Ask Courseworks to analyze an existing build or smoke result
    Analyze {
        #[arg(value_enum)]
        kind: Artifact,
        /// Build or smoke artifact ID (defaults to the latest for the run)
        artifact_id: Option<String>,
        /// Resolve the latest artifact from this agent run
        #[arg(long, conflicts_with = "artifact_id", value_name = "RUN_ID")]
        run: Option<String>,
    },
    /// Inspect the chat, token usage and course task
    Context,
    /// Compact the current conversation
    Compact,
    /// List available workspace checkpoints
    Checkpoints,
    /// Restore a server checkpoint, replacing current workspace content
    Restore {
        checkpoint_id: String,
        /// Skip the interactive confirmation
        #[arg(long)]
        yes: bool,
    },
    /// List workspace paths
    Tree,
    /// Print a text file from the workspace
    Cat { remote_path: String },
    /// Refresh a one-way local snapshot from the server ZIP
    Mirror {
        /// Set and remember the local mirror directory
        #[arg(long)]
        dir: Option<PathBuf>,
        /// Sync files without initializing Git or committing
        #[arg(long)]
        no_commit: bool,
        /// Local Git commit message
        #[arg(long, conflicts_with = "no_commit")]
        message: Option<String>,
    },
    /// Open an interactive OS Lab terminal (Ctrl+C exits)
    Shell,
    /// Execute a Bash command in a temporary OS Lab terminal
    LabExec {
        cmd: String,
        /// Maximum command duration in seconds
        #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..))]
        timeout: u64,
    },
    /// Forward a local TCP port to an OS Lab VNC listener
    VncProxy {
        #[arg(long, default_value = "127.0.0.1")]
        bind: String,
        #[arg(long, default_value_t = 5900)]
        port: u16,
        /// Connect to a specific interactive session instead of opening the lab
        #[arg(long)]
        session_id: Option<String>,
    },
}

#[derive(Args)]
pub struct Login {
    #[arg(long)]
    pub email: String,
    /// Password (defaults to a hidden prompt)
    #[arg(long, conflicts_with = "password_stdin", value_name = "PWD")]
    pub password: Option<String>,
    /// Read one password line from stdin
    #[arg(long)]
    pub password_stdin: bool,
    /// Select a specific account for this email address
    #[arg(long, value_name = "ID")]
    pub account_id: Option<String>,
}

#[derive(Args)]
#[command(group(ArgGroup::new("source").required(true).args(["prompt", "file", "stdin"])))]
pub struct Run {
    /// Prompt to send to the Courseworks agent
    pub prompt: Option<String>,
    /// Read the prompt from a UTF-8 file
    #[arg(long, value_name = "PATH")]
    pub file: Option<PathBuf>,
    /// Read the prompt from stdin
    #[arg(long)]
    pub stdin: bool,
    /// Include remote paths as context (up to 12)
    #[arg(long, num_args = 1.., value_name = "PATH")]
    pub open_file: Vec<String>,
    /// Stage local files as attachments (up to 12)
    #[arg(long, num_args = 1.., value_name = "LOCAL_FILE")]
    pub attach: Vec<PathBuf>,
    /// Request a subtask mode (some AES versions ignore this field)
    #[arg(long, value_enum, default_value = "continue_subtask")]
    pub run_mode: RunMode,
    /// Include a 1-based inclusive selection from the remote workspace
    #[arg(long, value_name = "REMOTE_PATH:START[-END]")]
    pub selection: Option<String>,
    #[command(flatten)]
    pub watch: Watch,
}

#[derive(Args)]
pub struct Watch {
    /// Time between polls in milliseconds
    #[arg(long, default_value_t = 1000, value_parser = clap::value_parser!(u64).range(1..))]
    pub poll_ms: u64,
    /// Override the mirror destination for this run
    #[arg(long, value_name = "DIR", conflicts_with = "no_mirror")]
    pub mirror_dir: Option<PathBuf>,
    /// Skip automatic mirroring after the run
    #[arg(long)]
    pub no_mirror: bool,
}

#[derive(Clone, Copy, ValueEnum, serde::Serialize)]
#[value(rename_all = "snake_case")]
#[serde(rename_all = "snake_case")]
pub enum RunMode {
    ContinueSubtask,
    NewSubtask,
}

#[derive(Clone, Copy, ValueEnum)]
pub enum Artifact {
    Build,
    Smoke,
}

#[derive(Subcommand)]
pub enum AiCommand {
    /// Show effective model settings, class policy and daily quota (default)
    Status,
    /// List personal AI profiles and masked keys
    Profiles,
    /// Select a personal profile or the class provider
    Use {
        #[arg(required_unless_present = "class", conflicts_with = "class")]
        profile_id: Option<String>,
        /// Use the class provider
        #[arg(long)]
        class: bool,
    },
    /// Change reasoning effort for the active personal profile
    Effort {
        #[arg(value_parser = ["default", "minimal", "low", "medium", "high", "xhigh", "max"])]
        level: String,
    },
    /// Test connectivity from Courseworks to a personal AI profile
    Test {
        #[arg(long, value_name = "PROFILE_ID")]
        profile: Option<String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_contract() {
        Cli::command().debug_assert();
        for args in [
            vec!["cw", "run"],
            vec!["cw", "run", "x", "--stdin"],
            vec!["cw", "run", "x", "--run-mode", "reset_context_then_run"],
            vec!["cw", "push"],
            vec!["cw", "import"],
            vec!["cw", "new"],
        ] {
            assert!(Cli::try_parse_from(args).is_err());
        }
    }
}
