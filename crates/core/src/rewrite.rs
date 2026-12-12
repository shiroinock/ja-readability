//! 指摘から直し案を頼み、新しい版として反映する。

use std::fmt::Display;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use rustix::io::Errno;
use rustix::process::{Pid, test_kill_process};
use serde_json::json;

use crate::backend::{Backend, DEFAULT_REWRITE_TIMEOUT, PreviousRound, RewriteRequest};
use crate::dirs::Dirs;
use crate::finding::{Answer, AnswerStatus, Extra, Finding, Findings, Generated, Round, Status};
use crate::proc::{CancelHandle, redact};

const REWRITE_ERROR: &str = "rewriteError";
const REWRITE_OWNER_PID: &str = "rewriteOwnerPid";
const CHANGED_COMMENTS: &str = "changedComments";
const SOURCE_CHANGED: &str = "作成中に依頼した版の本文が変わりました";
pub const MISSING_COMMENT_REPLY: &str =
    "Claude から答えが返らなかった。もう一度頼むか、コメントを書き直す。";

pub fn rewrite_error(finding: &Finding) -> Option<&str> {
    finding.extra.get(REWRITE_ERROR)?.get("message")?.as_str()
}

pub fn rewrite_failed_at(finding: &Finding) -> Option<&str> {
    finding.extra.get(REWRITE_ERROR)?.get("at")?.as_str()
}

pub fn reset_rewrite(finding: &mut Finding, status: Status) {
    finding.status = status;
    finding.extra.remove(REWRITE_ERROR);
    finding.extra.remove(REWRITE_OWNER_PID);
}

pub fn begin_rewrite(finding: &mut Finding, owner_pid: u32) {
    reset_rewrite(finding, Status::Generating);
    finding
        .extra
        .insert(REWRITE_OWNER_PID.into(), owner_pid.into());
}

pub fn rewrite_owner_pid(finding: &Finding) -> Option<u32> {
    let raw = finding.extra.get(REWRITE_OWNER_PID)?.as_u64()?;
    let pid = i32::try_from(raw).ok().and_then(Pid::from_raw)?;
    Some(pid.as_raw_nonzero().get() as u32)
}

pub fn rewrite_owner_is_gone(finding: &Finding) -> bool {
    // 持ち主の記録がない古い指摘と、存在を確かめられないプロセスは起動時に変更しない。
    rewrite_owner_pid(finding)
        .and_then(|pid| Pid::from_raw(pid as i32))
        .is_some_and(|pid| test_kill_process(pid) == Err(Errno::SRCH))
}

pub fn start_saved_rewrite(store: &Findings, id: &str) -> Result<Option<Finding>> {
    let mut finding = store.load(id)?;
    if !matches!(finding.status, Status::Draft | Status::Failed)
        || finding
            .rounds
            .last()
            .is_none_or(|round| round.comments.is_empty())
    {
        return Ok(None);
    }
    begin_rewrite(&mut finding, std::process::id());
    store.save(&finding)?;
    Ok(Some(finding))
}

pub fn update_active_rewrite(
    store: &Findings,
    id: &str,
    update: impl FnOnce(&mut Finding),
) -> Result<Finding> {
    let mut finding = store.load(id)?;
    // 別の操作が状態を変えていた場合は、新しい状態を保つ。
    ensure!(
        finding.status == Status::Generating
            && rewrite_owner_pid(&finding) == Some(std::process::id()),
        "{SOURCE_CHANGED}"
    );
    update(&mut finding);
    store.save(&finding)?;
    Ok(finding)
}

/// 依頼した版を読み直し、その間に保存されたコメントを保って結果を反映する。
/// 版の追加に伴う書きかけコメントの更新は、呼び出し側が渡す。
pub fn save_rewrite_result(
    store: &Findings,
    snapshot: &Finding,
    result: Result<Finding>,
    update_draft: impl FnOnce(&mut Finding) -> Result<()>,
) -> Result<Finding> {
    update_active_rewrite(store, &snapshot.id, |finding| {
        let result = result.and_then(|generated| {
            append_round(finding, snapshot, generated)?;
            update_draft(finding)?;
            reset_rewrite(finding, Status::Draft);
            Ok(())
        });
        if let Err(error) = result {
            *finding = mark_failed(finding, &error);
        }
    })
}

fn append_round(finding: &mut Finding, snapshot: &Finding, mut generated: Finding) -> Result<()> {
    let requested = snapshot.rounds.last().context(SOURCE_CHANGED)?;
    let current = finding.rounds.last().context(SOURCE_CHANGED)?;
    ensure!(
        current.n == requested.n && current.text == requested.text,
        "{SOURCE_CHANGED}"
    );
    let mut round = generated.rounds.pop().context(SOURCE_CHANGED)?;
    let mut changed = Vec::new();
    for comment in &current.comments {
        if !requested.comments.contains(comment) {
            changed.push(comment.id.as_str());
        }
    }
    for comment in &requested.comments {
        if !current.comments.iter().any(|saved| saved.id == comment.id) {
            changed.push(comment.id.as_str());
        }
    }
    if !changed.is_empty() {
        round.extra.insert(CHANGED_COMMENTS.into(), json!(changed));
    }
    finding.rounds.push(round);
    Ok(())
}

pub fn changed_comments(round: &Round) -> impl Iterator<Item = &str> {
    round
        .extra
        .get(CHANGED_COMMENTS)
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
}

pub fn mark_changed_comment(round: &mut Round, id: &str) {
    let mut ids: Vec<_> = changed_comments(round).collect();
    if !ids.contains(&id) {
        ids.push(id);
        round.extra.insert(CHANGED_COMMENTS.into(), json!(ids));
    }
}

pub struct RewriteContext<'a> {
    pub dirs: &'a Dirs,
    pub rules: Option<String>,
    pub model: Option<String>,
    pub timeout: Duration,
    pub cancel: CancelHandle,
}

impl<'a> RewriteContext<'a> {
    pub fn new(dirs: &'a Dirs) -> Self {
        Self {
            dirs,
            rules: None,
            model: None,
            timeout: DEFAULT_REWRITE_TIMEOUT,
            cancel: CancelHandle::default(),
        }
    }
}

/// 入力の指摘を保ち、成功時に編集できる下書きを返す。保存は呼び出し側で行う。
pub fn request_rewrite(
    finding: &Finding,
    backend: &dyn Backend,
    cx: RewriteContext<'_>,
) -> Result<Finding> {
    let (last, previous) = finding.rounds.split_last().context("指摘に版が無い")?;
    ensure!(!last.comments.is_empty(), "直し案を頼むにはコメントが要る");
    let n = last.n.checked_add(1).context("版の番号が上限に達した")?;
    let session = finding.session.as_ref();
    let request = RewriteRequest {
        text: last.text.clone(),
        message_uuid: session.map(|session| session.message_uuid.clone()),
        comments: last.comments.clone(),
        previous_rounds: previous
            .iter()
            .zip(finding.rounds.iter().skip(1))
            .map(|(round, next)| PreviousRound {
                n: round.n,
                text: round.text.clone(),
                comments: round.comments.clone(),
                answers: next
                    .generated
                    .as_ref()
                    .map_or_else(Vec::new, |generated| generated.answers.clone()),
            })
            .collect(),
        rules: cx.rules,
        session: session.map(|session| session.session_id.clone()),
        cwd: finding.project.cwd.as_deref().map(PathBuf::from),
        transcript: session
            .and_then(|session| session.transcript.as_deref())
            .map(|path| cx.dirs.resolve(path)),
        model: cx.model,
        timeout: cx.timeout,
        cancel: cx.cancel,
        original: finding.original.clone(),
    };
    let mut result = backend.rewrite(&request)?;
    normalize_answers(&last.comments, &mut result.answers, &mut result.warnings);
    let mut extra = Extra::new();
    if !result.changes.is_empty() {
        extra.insert("changes".into(), json!(result.changes));
    }
    if !result.warnings.is_empty() {
        extra.insert("warnings".into(), json!(result.warnings));
    }
    let unknowns = result
        .answers
        .iter()
        .filter(|answer| answer.status == AnswerStatus::Unknown)
        .map(|answer| answer.comment.clone())
        .collect();
    let mut updated = finding.clone();
    reset_rewrite(&mut updated, Status::Draft);
    let fork = session
        .filter(|_| result.forked)
        .map(|session| json!({ "from": session.session_id, "persisted": false }));
    updated.rounds.push(Round {
        n,
        text: result.text,
        comments: Vec::new(),
        generated: Some(Generated {
            at: chrono::Local::now().to_rfc3339(),
            backend: "claude-cli".into(),
            model: result.model,
            fork,
            answers: result.answers,
            unknowns,
            cost_usd: result.cost_usd,
            extra,
        }),
        extra: Extra::new(),
    });
    Ok(updated)
}

/// コメントごとに答えを 1 つにそろえる。答えの無いコメントは `unknown` で埋め、
/// 存在しないコメントへの答えと、同じコメントへの 2 つ目以降の答えは捨てる。
fn normalize_answers(
    comments: &[crate::finding::Comment],
    answers: &mut Vec<Answer>,
    warnings: &mut Vec<String>,
) {
    let before = answers.len();
    let mut seen = std::collections::HashSet::new();
    answers.retain(|answer| {
        comments.iter().any(|comment| comment.id == answer.comment)
            && seen.insert(answer.comment.clone())
    });
    if answers.len() != before {
        warnings.push("対応しないコメントへの答えか、重複した答えを捨てた".into());
    }
    for comment in comments {
        if !seen.contains(&comment.id) {
            warnings.push(format!(
                "コメント {} への答えが返らなかったので、要確認にした",
                comment.id
            ));
            answers.push(Answer {
                comment: comment.id.clone(),
                status: AnswerStatus::Unknown,
                reply: MISSING_COMMENT_REPLY.into(),
            });
        }
    }
}

/// コメントと版を保ったまま失敗の状態を返す。`Findings::save` で保存できる。
pub fn mark_failed(finding: &Finding, error: &dyn Display) -> Finding {
    let mut updated = finding.clone();
    reset_rewrite(&mut updated, Status::Failed);
    updated.extra.insert(
        REWRITE_ERROR.into(),
        json!({
            "at": chrono::Local::now().to_rfc3339(),
            "message": redact(&error.to_string()),
        }),
    );
    updated
}
