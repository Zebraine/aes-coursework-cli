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
    /// Sign in and securely store the account
    Login(Login),
    /// Inspect the signed-in user and workspace
    Whoami {
        /// Initialize the workspace through Courseworks
        #[arg(long)]
        init_workspace: bool,
    },
    /// Submit a graded agent request and follow its trace
    Run(Run),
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
