//! `jr`: 読みづらい応答を送り、指摘として溜める。
mod annotate;
mod app;
#[cfg(feature = "capture")]
mod capture;
mod checks;
mod confirm;
#[cfg(any(feature = "capture", test))]
mod examples;
mod hook;
mod import_flow;
mod model;
mod rules_cli;
mod strings;
mod watch;

use std::io::Read;
use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use chrono::Local;
use clap::{Parser, Subcommand};
use ja_readability_core::config::Config;
use ja_readability_core::dirs::Dirs;
use ja_readability_core::finding::Source;
use ja_readability_core::inbox::Inbox;
use ja_readability_core::send::{SendRequest, Sent, send};
use ja_readability_core::transcript;

#[derive(Parser)]
#[command(name = "jr", version, about = "読みづらい応答を送り、指摘として溜める")]
#[cfg_attr(feature = "capture", command(args_conflicts_with_subcommands = true))]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
    #[cfg(feature = "capture")]
    #[command(flatten)]
    capture: capture::Args,
}

#[derive(Subcommand)]
enum Command {
    /// 応答を指摘(下書き)として保存し、受け箱に置く。モデルは呼ばない。
    Send(SendArgs),
    /// 受け箱に置かれた物を、置かれた順に出す。
    Inbox,
    /// ルールの正本を検証し、Claude Code 用の Markdown を書き出す。
    #[command(subcommand)]
    Rules(rules_cli::Command),
}

#[derive(clap::Args)]
struct SendArgs {
    /// Claude Code の hook(`UserPromptExpansion`)として、標準入力の JSON から読む。
    /// 結果は、展開を止める JSON(`decision: "block"`)で標準出力に出す。
    #[arg(long, conflicts_with_all = ["session", "transcript", "cwd", "back", "args"])]
    hook: bool,
    /// セッションの id(無ければ環境変数 `CLAUDE_CODE_SESSION_ID`)。transcript は `~/.claude/projects/` から探す。
    #[arg(long)]
    session: Option<String>,
    /// transcript のパス(`--session` の代わり)。
    #[arg(long)]
    transcript: Option<PathBuf>,
    /// 元のセッションの cwd(無ければ transcript から読む)。
    #[arg(long)]
    cwd: Option<PathBuf>,
    /// 何個前の応答か(1 が直前)。
    #[arg(long, default_value_t = 1)]
    back: usize,
    /// `/jr` に続けて打った文字(空なら直前、`2` なら 2 個前)。スキルの控えの形が使う。
    #[arg(long, conflicts_with = "back", allow_hyphen_values = true)]
    args: Option<String>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("jr: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<()> {
    let Some(command) = cli.command else {
        #[cfg(feature = "capture")]
        if let Some(dir) = cli.capture.capture {
            return capture::run(dir, cli.capture.theme, cli.capture.page);
        }
        return app::run(Dirs::from_env()?);
    };
    if matches!(&command, Command::Send(a) if a.hook) {
        // hook は、どの失敗でも展開を止める JSON を返す(失敗を通すと、モデルが呼ばれてトークンを使う)。
        let mut input = String::new();
        let read = std::io::stdin().read_to_string(&mut input);
        let out = match (read, Dirs::from_env()) {
            (Ok(_), Ok(dirs)) => hook::run(&dirs, &input, source_from_env()),
            (Err(e), _) => hook::blocked(&format!("標準入力を読めない: {e}")),
            (_, Err(e)) => hook::blocked(&format!("{e:#}")),
        };
        println!("{out}");
        return Ok(());
    }
    let dirs = Dirs::from_env()?;
    match command {
        Command::Send(args) if args.hook => unreachable!("上で処理した"),
        Command::Send(args) => {
            let config = Config::load(&dirs)?;
            let req = request_from_args(&args)?;
            let sent = send(&dirs, &config, &req, Local::now())?;
            report_warnings(&sent);
            println!("ja-readability に送った({})", sent.finding_id);
            Ok(())
        }
        Command::Inbox => {
            for item in Inbox::new(&dirs).list()? {
                println!("{}\t{}", item.finding_id, item.sent_at);
            }
            Ok(())
        }
        Command::Rules(command) => rules_cli::run(command, &dirs),
    }
}

fn request_from_args(args: &SendArgs) -> Result<SendRequest> {
    // Bash ツールの中では `CLAUDE_CODE_SESSION_ID` でも読める。
    let session = args
        .session
        .clone()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("CLAUDE_CODE_SESSION_ID").ok())
        .filter(|s| !s.is_empty());
    let transcript_path = match (&args.transcript, &session) {
        (Some(p), _) => p.clone(),
        (None, Some(id)) => transcript::locate(&claude_config_dir()?, id)?,
        (None, None) => bail!("--session か --transcript が要る"),
    };
    Ok(SendRequest {
        // `--transcript` だけのときは None(ファイル名から決まる)。
        session_id: if args.transcript.is_some() {
            args.session.clone().filter(|s| !s.is_empty())
        } else {
            session
        },
        transcript_path,
        cwd: args.cwd.clone(),
        back: match &args.args {
            Some(a) => hook::parse_back(Some(a))?,
            None => args.back,
        },
        source: source_from_env(),
    })
}

fn report_warnings(sent: &Sent) {
    for w in &sent.warnings {
        eprintln!("jr: 警告: {w}");
    }
}

/// Orca のチャットの中の Claude Code は、Orca の環境変数を持つ。
fn source_from_env() -> Source {
    if std::env::var_os("ORCA_AGENT_SESSION_ID").is_some() {
        Source::Orca
    } else {
        Source::ClaudeCode
    }
}

fn claude_config_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("CLAUDE_CONFIG_DIR").map(PathBuf::from)
        && dir.is_absolute()
    {
        return Ok(dir);
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|h| h.is_absolute())
        .context("HOME が絶対パスで読めない")?;
    Ok(home.join(".claude"))
}
