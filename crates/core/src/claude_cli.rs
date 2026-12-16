//! Claude Code の CLI を使って直し案を作る。

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::backend::{Backend, BackendError, RewriteRequest, RewriteResult};
use crate::dirs::Dirs;
use crate::finding::Answer;
use crate::proc::{CancelHandle, Command, Env, RunError, Runner, redact};
use crate::prompt::Prompt;
use crate::transcript;

const REWRITE_SCHEMA: &str = include_str!("../../../schemas/rewrite.schema.json");

/// 会話を分岐せず、道具も渡さず、JSON Schema で縛った答えを 1 つもらう依頼。
#[derive(Clone, Debug)]
pub struct StructuredRequest<'a> {
    pub prompt: String,
    pub schema: &'a str,
    pub model: &'a str,
    pub timeout: Duration,
    pub cancel: CancelHandle,
}

#[derive(Clone, Debug)]
pub struct ClaudeCli {
    runner: Runner,
    claude_path: PathBuf,
}

impl ClaudeCli {
    pub fn new(runner: Runner, claude_path: PathBuf) -> Self {
        Self {
            runner,
            claude_path,
        }
    }

    pub fn from_dirs(dirs: &Dirs) -> Result<Self, BackendError> {
        let runner = Runner::new(dirs).map_err(BackendError::Io)?;
        let path = runner.resolve("claude").map_err(BackendError::Io)?;
        Ok(Self::new(runner, path))
    }

    /// 直し案でない LLM の呼び出し(タグの案など)の共通の形。元の会話を分岐せず、
    /// データのフォルダで、道具なしで流す。返すのは `structured_output` の中身で、
    /// 形の確かめは呼び出し側でする。
    pub fn structured(
        &self,
        req: StructuredRequest<'_>,
    ) -> Result<serde_json::Value, BackendError> {
        let command = self
            .command(self.runner.data_dir())
            .args([
                "--no-session-persistence",
                "--output-format",
                "json",
                "--json-schema",
                req.schema,
                "--tools",
                "",
                // --tools は組み込みの道具だけを絞る。MCP の道具は許可の設定しだいで動くので、
                // MCP サーバーを 1 つも読み込まない。
                "--strict-mcp-config",
                "--permission-mode",
                "dontAsk",
                "--setting-sources",
                "user",
                "--max-turns",
                "4",
                "--model",
                req.model,
            ])
            .stdin(req.prompt.into_bytes());
        Ok(self.invoke(&command, req.timeout, &req.cancel)?.1)
    }

    fn command(&self, cwd: &Path) -> Command {
        Command::new("claude", self.claude_path.clone())
            .cwd(cwd)
            .env(Env {
                remove: vec!["CLAUDECODE".into()],
            })
            .arg("-p")
    }

    /// 起こして返事を読む。失敗の扱いはここに 1 つにまとめる。
    fn invoke(
        &self,
        command: &Command,
        timeout: Duration,
        cancel: &CancelHandle,
    ) -> Result<(CliReply, serde_json::Value), BackendError> {
        let output = self
            .runner
            .run_output_timeout(command, timeout, cancel)
            .map_err(|error| match error {
                RunError::Cancelled => BackendError::Cancelled,
                RunError::Timeout => BackendError::Timeout,
                RunError::Spawn(error) | RunError::Io(error) => BackendError::Io(error),
            })?;

        let reply = serde_json::from_slice::<CliReply>(&output.stdout).ok();
        if let Some(reply) = &reply
            && let Some(error) = reply.usage_error()
        {
            return Err(error);
        }
        let failed = || BackendError::Failed {
            code: output.status.code(),
            stderr_tail: stderr_tail(&output.stderr),
        };
        if !output.status.success() {
            return Err(failed());
        }
        let Some(mut reply) = reply else {
            return Err(BackendError::NoStructuredOutput);
        };
        if reply.is_error {
            return Err(failed());
        }
        let structured = reply
            .structured_output
            .take()
            .ok_or(BackendError::NoStructuredOutput)?;
        Ok((reply, structured))
    }

    fn run(
        &self,
        req: &RewriteRequest,
        resume: Option<&OsStr>,
        fallback: Option<&str>,
        timeout: Duration,
    ) -> Result<RewriteResult, BackendError> {
        let mut prompt = Prompt::build(req, fallback);
        let cwd = req
            .cwd
            .as_deref()
            .filter(|cwd| cwd.is_dir())
            .unwrap_or(self.runner.data_dir());
        let mut command = self.command(cwd);
        if let Some(resume) = resume {
            command = command.arg("--resume").arg(resume).arg("--fork-session");
        }
        command = command.args([
            "--no-session-persistence",
            "--output-format",
            "json",
            "--json-schema",
            REWRITE_SCHEMA,
            "--tools",
            "Read,Grep,Glob",
            // --tools は組み込みの道具だけを絞る。本文に仕込まれた指示で MCP の道具が
            // 呼ばれないように、MCP サーバーを 1 つも読み込まない。
            "--strict-mcp-config",
            "--permission-mode",
            "dontAsk",
            // Claude Code 2.1.346 で確認。元のプロジェクトで起動しても、
            // user だけを読むと project・local の UserPromptSubmit と SessionStart は動かない。
            // 写しからの分岐と会話なしの作成に同じ設定を使う。user の hook は動く。
            // --bare は OAuth の認証も飛ばすので使わない。
            "--setting-sources",
            "user",
            "--max-turns",
            "8",
        ]);
        if let Some(model) = &req.model {
            command = command.arg("--model").arg(model);
        }
        let command = command.stdin(std::mem::take(&mut prompt.text).into_bytes());
        let (reply, structured) = self.invoke(&command, timeout, &req.cancel)?;
        let structured: Structured =
            serde_json::from_value(structured).map_err(|_| BackendError::NoStructuredOutput)?;
        let mut text = structured.text;
        let mut warnings = Vec::new();
        if fallback.is_some() {
            warnings
                .push("元の会話を分岐せずに直し案を作ったため、情報を補えないことがある".into());
        }
        if prompt.remove_markers(&mut text) {
            warnings.push("返された本文に残っていたコメント範囲の印を取り除いた".into());
        }
        let model = reply
            .model
            .or_else(|| {
                let usage = reply.model_usage?;
                if usage.len() == 1 {
                    return usage.into_iter().next().map(|(model, _)| model);
                }
                None
            })
            .or_else(|| req.model.clone());
        Ok(RewriteResult {
            text,
            answers: structured.answers,
            changes: structured
                .changes
                .into_iter()
                .map(|change| change.summary)
                .collect(),
            cost_usd: reply.total_cost_usd,
            model,
            warnings,
            forked: resume.is_some(),
        })
    }

    fn conversation_fallback(
        &self,
        req: &RewriteRequest,
        timeout: Duration,
    ) -> Result<RewriteResult, BackendError> {
        if req.cancel.is_cancelled() {
            return Err(BackendError::Cancelled);
        }
        let started = Instant::now();
        let history = req
            .message_uuid
            .as_deref()
            .filter(|uuid| !uuid.is_empty())
            .and_then(|uuid| {
                available_copy(req)
                    .and_then(|path| transcript::turns_before(path, uuid).ok())
                    .or_else(|| {
                        let path = locate_session(req.session.as_deref()?)?;
                        transcript::turns_before(&path, uuid).ok()
                    })
            })
            .unwrap_or_default();
        let remaining = timeout.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(BackendError::Timeout);
        }
        self.run(req, None, Some(&history), remaining)
    }
}

impl Backend for ClaudeCli {
    fn rewrite(&self, req: &RewriteRequest) -> Result<RewriteResult, BackendError> {
        if req.cancel.is_cancelled() {
            return Err(BackendError::Cancelled);
        }
        let resume = available_copy(req)
            .map(Path::as_os_str)
            .or_else(|| req.session.as_deref().map(OsStr::new));
        let Some(resume) = resume else {
            return self.conversation_fallback(req, req.timeout);
        };
        let started = Instant::now();
        match self.run(req, Some(resume), None, req.timeout) {
            Err(BackendError::Failed { .. }) => {
                let remaining = req.timeout.saturating_sub(started.elapsed());
                self.conversation_fallback(req, remaining)
            }
            result => result,
        }
    }
}

fn available_copy(req: &RewriteRequest) -> Option<&Path> {
    req.transcript.as_deref().filter(|path| path.is_file())
}

fn locate_session(session: &str) -> Option<PathBuf> {
    let config = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            let home = PathBuf::from(std::env::var_os("HOME")?);
            home.is_absolute().then(|| home.join(".claude"))
        })?;
    transcript::locate(&config, session).ok()
}

#[derive(Deserialize)]
struct CliReply {
    structured_output: Option<serde_json::Value>,
    total_cost_usd: Option<f64>,
    #[serde(default)]
    is_error: bool,
    result: Option<String>,
    #[serde(alias = "retryAt")]
    retry_at: Option<String>,
    model: Option<String>,
    #[serde(rename = "modelUsage")]
    model_usage: Option<serde_json::Map<String, serde_json::Value>>,
}

impl CliReply {
    fn usage_error(&self) -> Option<BackendError> {
        if !self.is_error {
            return None;
        }
        let result = self.result.as_deref()?;
        let folded = result.to_ascii_lowercase();
        let reset = folded.find("resets ").and_then(|index| {
            let time = result[index + "resets ".len()..].lines().next()?.trim();
            time.bytes()
                .any(|byte| byte.is_ascii_digit())
                .then_some(time)
        });
        if !(folded.contains("usage limit")
            || folded.contains("rate limit")
            || (folded.contains("hit your limit") && reset.is_some()))
        {
            return None;
        }
        let retry_at = self.retry_at.as_deref().or(reset);
        Some(BackendError::Usage {
            retry_at: retry_at.map(redact),
        })
    }
}

#[derive(Deserialize)]
struct Structured {
    text: String,
    answers: Vec<Answer>,
    changes: Vec<Change>,
}

#[derive(Deserialize)]
struct Change {
    summary: String,
}

fn stderr_tail(stderr: &[u8]) -> String {
    let stderr = String::from_utf8_lossy(stderr);
    let mut tail: Vec<_> = stderr.trim_end().lines().rev().take(6).collect();
    tail.reverse();
    redact(&tail.join("\n"))
}
