//! `jr send --hook`: Claude Code の `UserPromptExpansion` の hook。
//!
//! 入力(標準入力の JSON)は、`session_id`・`transcript_path`・`cwd` と、打った引数
//! `command_args`(`2` なら 2 個前の応答)。出力は、展開を止める JSON を 1 行。止めるので
//! モデルには何も渡らず、トークンを使わない。ユーザーに見えるのは `reason` の 1 行だけ。
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use chrono::Local;
use ja_readability_core::config::Config;
use ja_readability_core::dirs::Dirs;
use ja_readability_core::finding::Source;
use ja_readability_core::send::{SendRequest, send};
use serde::Deserialize;
use serde_json::json;

#[derive(Deserialize)]
struct Input {
    session_id: Option<String>,
    transcript_path: Option<PathBuf>,
    cwd: Option<PathBuf>,
    #[serde(default)]
    command_args: Option<String>,
}

pub fn run(dirs: &Dirs, input: &str, source: Source) -> String {
    let reason = match try_run(dirs, input, source) {
        Ok(msg) => msg,
        Err(e) => format!("ja-readability に送れなかった: {e:#}"),
    };
    blocked_json(&reason)
}

/// 送れなかった理由を、展開を止める JSON にする。
pub fn blocked(why: &str) -> String {
    blocked_json(&format!("ja-readability に送れなかった: {why}"))
}

fn blocked_json(reason: &str) -> String {
    json!({ "decision": "block", "reason": reason }).to_string()
}

fn try_run(dirs: &Dirs, input: &str, source: Source) -> Result<String> {
    let input: Input = serde_json::from_str(input).context("hook の入力を読めない")?;
    let transcript_path = input
        .transcript_path
        .context("hook の入力に transcript_path が無い")?;
    let back = parse_back(input.command_args.as_deref())?;
    let config = Config::load(dirs)?;
    let sent = send(
        dirs,
        &config,
        &SendRequest {
            session_id: input.session_id,
            transcript_path,
            cwd: input.cwd,
            back,
            source,
        },
        Local::now(),
    )?;
    let mut msg = format!("ja-readability に送った({})", sent.finding_id);
    for w in &sent.warnings {
        msg.push_str(&format!("。警告: {w}"));
    }
    Ok(msg)
}

/// 空なら 1(直前)。数字ひとつだけを受ける。
pub(crate) fn parse_back(args: Option<&str>) -> Result<usize> {
    let args = args.unwrap_or("").trim();
    if args.is_empty() {
        return Ok(1);
    }
    match args.parse::<usize>() {
        Ok(n) if n >= 1 => Ok(n),
        _ => bail!("何個前かは 1 以上の数字で書く(/jr 2 など)。受け取ったのは「{args}」"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn back_defaults_to_one_and_rejects_the_rest() {
        assert_eq!(parse_back(None).unwrap(), 1);
        assert_eq!(parse_back(Some("  ")).unwrap(), 1);
        assert_eq!(parse_back(Some("3")).unwrap(), 3);
        assert!(parse_back(Some("0")).is_err());
        assert!(parse_back(Some("two")).is_err());
        assert!(parse_back(Some("1 2")).is_err());
    }
}
