//! 直し案を作るバックエンドの入出力。

use std::path::PathBuf;
use std::time::Duration;

use crate::finding::{Answer, Comment};
use crate::proc::CancelHandle;

pub const DEFAULT_REWRITE_TIMEOUT: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Debug)]
pub struct RewriteRequest {
    pub text: String,
    pub message_uuid: Option<String>,
    pub comments: Vec<Comment>,
    pub previous_rounds: Vec<PreviousRound>,
    pub rules: Option<String>,
    pub session: Option<String>,
    pub cwd: Option<PathBuf>,
    pub transcript: Option<PathBuf>,
    pub model: Option<String>,
    pub timeout: Duration,
    pub cancel: CancelHandle,
    /// 会話を分岐できないときにも伝える、元の応答の本文。
    pub original: String,
}

#[derive(Clone, Debug)]
pub struct PreviousRound {
    pub n: u32,
    pub text: String,
    pub comments: Vec<Comment>,
    /// この版のコメントへの答え。保存上は次の版の generated に入っている。
    pub answers: Vec<Answer>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RewriteResult {
    pub text: String,
    pub answers: Vec<Answer>,
    pub changes: Vec<String>,
    pub cost_usd: Option<f64>,
    pub model: Option<String>,
    pub warnings: Vec<String>,
    /// CLI が元の会話から分岐したときに限り true。
    pub forked: bool,
}

pub trait Backend: Send + Sync {
    fn rewrite(&self, req: &RewriteRequest) -> Result<RewriteResult, BackendError>;

    // ルールを取り込む段で judge と propose_rules を足す。
}

#[derive(Debug)]
pub enum BackendError {
    Failed {
        code: Option<i32>,
        stderr_tail: String,
    },
    Timeout,
    Cancelled,
    NoStructuredOutput,
    Usage {
        retry_at: Option<String>,
    },
    Io(std::io::Error),
}

impl std::fmt::Display for BackendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Failed { code, stderr_tail } => {
                f.write_str("claude が失敗した")?;
                if let Some(code) = code {
                    write!(f, " (終了コード {code})")?;
                }
                if !stderr_tail.is_empty() {
                    write!(f, "\n{}", crate::proc::redact(stderr_tail))?;
                }
                Ok(())
            }
            Self::Timeout => f.write_str("直し案の作成が時間切れになった"),
            Self::Cancelled => f.write_str("直し案の作成を取り消した"),
            Self::NoStructuredOutput => f.write_str("直し案の構造化出力を読めない"),
            Self::Usage { retry_at } => {
                f.write_str("Claude の使用量が上限に達した")?;
                if let Some(retry_at) = retry_at {
                    write!(f, " (次に試せる時刻 {})", crate::proc::redact(retry_at))?;
                }
                Ok(())
            }
            Self::Io(error) => write!(
                f,
                "claude を実行できない ({})",
                crate::proc::redact(&error.to_string())
            ),
        }
    }
}

impl std::error::Error for BackendError {}
