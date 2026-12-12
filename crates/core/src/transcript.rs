//! Claude Code の transcript(`~/.claude/projects/<cwd>/<session_id>.jsonl`)の読み方。
//!
//! transcript は読むだけで、書き換えない。1 行 1 レコードの JSON で、`assistant`・`user` の
//! ほかに、付属物・料金・タイトルなどの行が混ざる。ここで使うのは次の項目だけ。
//!
//! - `type`: `assistant` / `user`
//! - `uuid`・`sessionId`・`cwd`・`gitBranch`・`version`・`isMeta`・`isSidechain`
//! - `message.content`: 文字列か、`{type: "text" | "tool_use" | "tool_result" …}` のブロックの並び
//! - `message.model`(assistant)
//!
//! 「応答」は、直前のユーザーの発言のあとで、最後の道具の結果より後に続く assistant の
//! text ブロックをつないだもの(作業の途中の独り言ではなく、読み手が最後に読む部分)。
use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde_json::Value;

/// セッションの id を、`<config>/projects/*/<id>.jsonl` から探す。`config` は `~/.claude`
/// (`CLAUDE_CONFIG_DIR` があればそれ)。id は英数字と `-` だけを受ける。
pub fn locate(config_dir: &Path, session_id: &str) -> Result<std::path::PathBuf> {
    if !is_safe_id(session_id) {
        bail!("セッションの id の形が違う: {session_id}");
    }
    let projects = config_dir.join("projects");
    let dirs = std::fs::read_dir(&projects)
        .with_context(|| format!("{} を読めない", projects.display()))?;
    let mut found: Vec<_> = dirs
        .filter_map(|d| d.ok())
        .map(|d| d.path().join(format!("{session_id}.jsonl")))
        .filter(|p| p.is_file())
        .collect();
    // 同じ id が複数の project にあれば、いちばん新しく書かれたものを使う。
    found.sort_by_key(|p| std::cmp::Reverse(std::fs::metadata(p).and_then(|m| m.modified()).ok()));
    found.into_iter().next().with_context(|| {
        format!(
            "セッション {session_id} の transcript が {} に無い",
            projects.display()
        )
    })
}

/// ファイル名に使える id か(パスの区切りやドットを含まない)。
pub fn is_safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

/// 読みづらかった応答 1 つ。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub text: String,
    /// 本文を持つ最後の assistant レコードの `uuid`。
    pub uuid: String,
    pub session_id: Option<String>,
    pub cwd: Option<String>,
    pub git_branch: Option<String>,
    pub claude_version: Option<String>,
    pub model: Option<String>,
}

#[derive(Default)]
struct Turn {
    /// 最後の道具の結果より後の text ブロック。
    texts: Vec<String>,
    last: Option<Meta>,
}

#[derive(Clone)]
struct Meta {
    uuid: String,
    session_id: Option<String>,
    cwd: Option<String>,
    git_branch: Option<String>,
    version: Option<String>,
    model: Option<String>,
}

/// 後ろから `back` 番目(1 が直前)の応答を返す。
pub fn nth_reply_from_end(path: &Path, back: usize) -> Result<Reply> {
    if back == 0 {
        bail!("何個前かは 1 以上で指定する");
    }
    let file = File::open(path).with_context(|| format!("{} を開けない", path.display()))?;
    let replies = replies_from_lines(BufReader::new(file).lines())?;
    let n = replies.len();
    if back > n {
        bail!("応答が {n} 個しか無く、{back} 個前は取れない");
    }
    Ok(replies.into_iter().nth(n - back).expect("範囲は確かめた"))
}

/// 対象の応答までの直近のターンから、ユーザーと assistant の文字だけを取る。
/// 対象の応答自体は指摘に保存済みの本文を使う。
pub(crate) fn turns_before(path: &Path, uuid: &str) -> Result<String> {
    const TURNS: usize = 4;
    const MAX_BYTES: usize = 16_000;
    let mut turns = VecDeque::new();
    let mut turn = String::new();
    for line in BufReader::new(File::open(path)?).lines() {
        let Ok(record) = serde_json::from_str::<Value>(&line?) else {
            continue;
        };
        if record.get("isSidechain").and_then(Value::as_bool) == Some(true)
            || record.get("isMeta").and_then(Value::as_bool) == Some(true)
        {
            continue;
        }
        let role = match record.get("type").and_then(Value::as_str) {
            Some("user") if matches!(user_kind(&record), UserKind::Prompt) => {
                if !turn.is_empty() {
                    turns.push_back(std::mem::take(&mut turn));
                    if turns.len() == TURNS {
                        turns.pop_front();
                    }
                }
                "ユーザー"
            }
            Some("assistant") if !is_synthetic(&record) => {
                if record.get("uuid").and_then(Value::as_str) == Some(uuid) {
                    turns.push_back(turn);
                    return Ok(turns.into_iter().collect());
                }
                "Claude"
            }
            _ => continue,
        };
        for text in text_blocks(&record) {
            turn.push_str(role);
            turn.push('\n');
            turn.push_str(&text);
            turn.push_str("\n\n");
            if turn.len() > MAX_BYTES {
                let start = turn.ceil_char_boundary(turn.len() - MAX_BYTES);
                turn.drain(..start);
            }
        }
    }
    Ok(String::new())
}

fn replies_from_lines<I>(lines: I) -> Result<Vec<Reply>>
where
    I: IntoIterator<Item = std::io::Result<String>>,
{
    let mut turns: Vec<Turn> = Vec::new();
    let mut current: Option<Turn> = None;
    for line in lines {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        // 途中で切れた行(書いている最中)や、知らない形の行は飛ばす。
        let Ok(rec) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if rec.get("isSidechain").and_then(Value::as_bool) == Some(true) {
            continue;
        }
        match rec.get("type").and_then(Value::as_str) {
            Some("user") => match user_kind(&rec) {
                UserKind::Prompt => {
                    if let Some(t) = current.take() {
                        turns.push(t);
                    }
                    current = Some(Turn::default());
                }
                UserKind::ToolResult => {
                    if let Some(t) = current.as_mut() {
                        t.texts.clear();
                    }
                }
                UserKind::Ignore => {}
            },
            Some("assistant") if is_synthetic(&rec) => {}
            Some("assistant") => {
                let t = current.get_or_insert_with(Turn::default);
                let blocks = text_blocks(&rec);
                let has_tool = has_tool_use(&rec);
                if has_tool {
                    // 道具を呼ぶ前の独り言(同じメッセージの text も)は、読み手が最後に読む部分ではない。
                    t.texts.clear();
                } else if !blocks.is_empty() {
                    t.texts.extend(blocks);
                    t.last = Some(meta_of(&rec));
                }
            }
            _ => {}
        }
    }
    if let Some(t) = current.take() {
        turns.push(t);
    }
    Ok(turns.into_iter().filter_map(reply_of).collect())
}

fn reply_of(turn: Turn) -> Option<Reply> {
    let meta = turn.last?;
    let text = turn.texts.join("\n\n");
    if text.trim().is_empty() {
        return None;
    }
    Some(Reply {
        text,
        uuid: meta.uuid,
        session_id: meta.session_id,
        cwd: meta.cwd,
        git_branch: meta.git_branch,
        claude_version: meta.version,
        model: meta.model,
    })
}

fn meta_of(rec: &Value) -> Meta {
    let s = |key: &str| rec.get(key).and_then(Value::as_str).map(str::to_string);
    Meta {
        uuid: s("uuid").unwrap_or_default(),
        session_id: s("sessionId"),
        cwd: s("cwd"),
        git_branch: s("gitBranch"),
        version: s("version"),
        model: rec
            .pointer("/message/model")
            .and_then(Value::as_str)
            .map(str::to_string),
    }
}

fn text_blocks(rec: &Value) -> Vec<String> {
    match rec.pointer("/message/content") {
        Some(Value::String(s)) if !s.trim().is_empty() => vec![s.clone()],
        Some(Value::Array(blocks)) => blocks
            .iter()
            .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|b| b.get("text").and_then(Value::as_str))
            .filter(|t| !t.trim().is_empty())
            .map(str::to_string)
            .collect(),
        _ => Vec::new(),
    }
}

/// Claude Code 自身が書く記録(API エラーの文など)は、モデルの返事ではない。
fn is_synthetic(rec: &Value) -> bool {
    rec.get("isApiErrorMessage").and_then(Value::as_bool) == Some(true)
        || rec.pointer("/message/model").and_then(Value::as_str) == Some("<synthetic>")
}

fn has_tool_use(rec: &Value) -> bool {
    rec.pointer("/message/content")
        .and_then(Value::as_array)
        .is_some_and(|bs| {
            bs.iter()
                .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_use"))
        })
}

enum UserKind {
    /// ユーザーが打った発言(新しいターンの始まり)。
    Prompt,
    /// 道具の結果(ターンの途中)。
    ToolResult,
    /// メタの行や、`/jr` 自身など、ターンの区切りにしないもの。
    Ignore,
}

fn user_kind(rec: &Value) -> UserKind {
    if rec.get("isMeta").and_then(Value::as_bool) == Some(true) {
        return UserKind::Ignore;
    }
    let Some(content) = rec.pointer("/message/content") else {
        return UserKind::Ignore;
    };
    let text: String = match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => {
            if blocks
                .iter()
                .any(|b| b.get("type").and_then(Value::as_str) == Some("tool_result"))
            {
                return UserKind::ToolResult;
            }
            blocks
                .iter()
                .filter_map(|b| b.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        }
        _ => return UserKind::Ignore,
    };
    let t = text.trim_start();
    if t.starts_with("<local-command-") || is_jr_invocation(t) {
        return UserKind::Ignore;
    }
    // 画像だけの発言(文字は空)も、ユーザーの発言としてターンを区切る。
    let has_blocks = content.as_array().is_some_and(|b| !b.is_empty());
    if t.is_empty() && !has_blocks {
        return UserKind::Ignore;
    }
    UserKind::Prompt
}

/// `/jr`・`/jr 2`・`/ja-readability:jr` と、展開後の `<command-name>/jr</command-name>` を当てる。
fn is_jr_invocation(text: &str) -> bool {
    let name = if text.starts_with("<command-") {
        let rest = text.split("<command-name>").nth(1).unwrap_or("");
        rest.split("</command-name>").next().unwrap_or("")
    } else if let Some(rest) = text.strip_prefix('/') {
        rest.split_whitespace().next().unwrap_or("")
    } else {
        return false;
    };
    let name = name.trim().trim_start_matches('/');
    name == "jr" || name.ends_with(":jr")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn lines(recs: &[Value]) -> Vec<std::io::Result<String>> {
        recs.iter().map(|r| Ok(r.to_string())).collect()
    }

    fn user(text: &str) -> Value {
        json!({"type":"user","uuid":"u","sessionId":"s-1","message":{"role":"user","content":text}})
    }

    fn assistant(uuid: &str, blocks: Value) -> Value {
        json!({
            "type":"assistant","uuid":uuid,"sessionId":"s-1","cwd":"/work/example-app",
            "gitBranch":"main","version":"2.0.0",
            "message":{"role":"assistant","model":"claude-example","content":blocks}
        })
    }

    fn text(uuid: &str, t: &str) -> Value {
        assistant(uuid, json!([{"type":"text","text":t}]))
    }

    fn tool_use(uuid: &str) -> Value {
        assistant(
            uuid,
            json!([{"type":"tool_use","id":"t1","name":"Read","input":{}}]),
        )
    }

    fn tool_result() -> Value {
        json!({"type":"user","uuid":"r","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t1","content":"ok"}]}})
    }

    fn replies(recs: &[Value]) -> Vec<Reply> {
        replies_from_lines(lines(recs)).unwrap()
    }

    #[test]
    fn takes_the_last_reply_with_metadata() {
        let r = replies(&[user("直して"), text("a1", "直しました。")]);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].text, "直しました。");
        assert_eq!(r[0].uuid, "a1");
        assert_eq!(r[0].session_id.as_deref(), Some("s-1"));
        assert_eq!(r[0].cwd.as_deref(), Some("/work/example-app"));
        assert_eq!(r[0].git_branch.as_deref(), Some("main"));
        assert_eq!(r[0].claude_version.as_deref(), Some("2.0.0"));
        assert_eq!(r[0].model.as_deref(), Some("claude-example"));
    }

    #[test]
    fn joins_text_blocks_of_one_message_and_skips_thinking() {
        let a = assistant(
            "a1",
            json!([
                {"type":"thinking","thinking":"考え中"},
                {"type":"text","text":"一つ目"},
                {"type":"text","text":"二つ目"}
            ]),
        );
        let r = replies(&[user("q"), a]);
        assert_eq!(r[0].text, "一つ目\n\n二つ目");
    }

    #[test]
    fn narration_before_tools_is_not_the_reply() {
        let r = replies(&[
            user("q"),
            text("a1", "ファイルを読みます。"),
            tool_use("a2"),
            tool_result(),
            text("a3", "結果です。"),
        ]);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].text, "結果です。");
        assert_eq!(r[0].uuid, "a3");
    }

    #[test]
    fn text_in_the_same_message_as_a_tool_call_is_dropped_too() {
        let a = assistant(
            "a1",
            json!([{"type":"text","text":"読みます"},{"type":"tool_use","id":"t","name":"Read","input":{}}]),
        );
        let r = replies(&[user("q"), a, tool_result(), text("a2", "終わり")]);
        assert_eq!(r[0].text, "終わり");
    }

    #[test]
    fn back_counts_turns_and_skips_turns_without_text() {
        let recs = [
            user("1"),
            text("a1", "一つ目の応答"),
            user("2"),
            tool_use("a2"),
            tool_result(),
            user("3"),
            text("a3", "三つ目の応答"),
        ];
        let r = replies(&recs);
        let texts: Vec<_> = r.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["一つ目の応答", "三つ目の応答"]);
    }

    #[test]
    fn the_jr_command_itself_is_not_a_turn_boundary() {
        for jr in [
            "/jr",
            "/jr 2",
            "/ja-readability:jr",
            "<command-message>jr</command-message>\n<command-name>/jr</command-name>",
        ] {
            let r = replies(&[user("q"), text("a1", "応答"), user(jr)]);
            assert_eq!(r.len(), 1, "{jr}");
            assert_eq!(r[0].text, "応答");
        }
        // 別のコマンドは、ふつうの発言として区切る。
        let r = replies(&[
            user("q"),
            text("a1", "応答"),
            user("/jrx"),
            text("a2", "別"),
        ]);
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn ignores_meta_sidechain_noise_and_broken_lines() {
        let mut lines = lines(&[
            json!({"type":"ai-title","aiTitle":"t"}),
            user("q"),
            json!({"type":"user","isMeta":true,"message":{"role":"user","content":"caveat"}}),
            json!({"type":"assistant","isSidechain":true,"uuid":"x","message":{"content":[{"type":"text","text":"サブ"}]}}),
            text("a1", "本物"),
        ]);
        lines.push(Ok("{\"type\":\"assistant\",\"mess".to_string()));
        lines.push(Ok(String::new()));
        let r = replies_from_lines(lines).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].text, "本物");
    }

    #[test]
    fn nth_from_end_reads_a_file_and_rejects_bad_counts() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("s-1.jsonl");
        let body: String = [
            user("1"),
            text("a1", "古い応答"),
            user("2"),
            text("a2", "新しい応答"),
        ]
        .iter()
        .map(|r| format!("{r}\n"))
        .collect();
        std::fs::write(&path, body).unwrap();
        assert_eq!(nth_reply_from_end(&path, 1).unwrap().text, "新しい応答");
        assert_eq!(nth_reply_from_end(&path, 2).unwrap().text, "古い応答");
        assert!(nth_reply_from_end(&path, 3).is_err());
        assert!(nth_reply_from_end(&path, 0).is_err());
        assert!(nth_reply_from_end(&tmp.path().join("none.jsonl"), 1).is_err());
    }

    #[test]
    fn a_pasted_command_name_inside_a_prompt_is_a_normal_prompt() {
        let pasted = "ログ: <command-name>/jr</command-name> が出た";
        let r = replies(&[user("q"), text("a1", "A"), user(pasted), text("a2", "B")]);
        assert_eq!(r.len(), 2);
    }

    #[test]
    fn synthetic_api_error_records_are_not_replies() {
        let mut err = text("e1", "API Error: 529 overloaded");
        err["isApiErrorMessage"] = json!(true);
        let r = replies(&[user("q"), text("a1", "本物"), err]);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].text, "本物");
    }

    #[test]
    fn an_image_only_prompt_starts_a_new_turn() {
        let img = json!({"type":"user","uuid":"i","message":{"role":"user","content":[{"type":"image","source":{}}]}});
        let r = replies(&[user("q"), text("a1", "A"), img, text("a2", "B")]);
        let texts: Vec<_> = r.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["A", "B"]);
    }

    #[test]
    fn locate_prefers_the_newest_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let old = tmp.path().join("projects/-a");
        let new = tmp.path().join("projects/-b");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(old.join("s-1.jsonl"), "old").unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        std::fs::write(new.join("s-1.jsonl"), "new").unwrap();
        assert_eq!(locate(tmp.path(), "s-1").unwrap(), new.join("s-1.jsonl"));
    }

    #[test]
    fn locate_finds_the_session_and_refuses_odd_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("projects/-work-example-app");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("s-1.jsonl"), "").unwrap();
        assert_eq!(locate(tmp.path(), "s-1").unwrap(), dir.join("s-1.jsonl"));
        assert!(locate(tmp.path(), "s-2").is_err());
        assert!(locate(tmp.path(), "../s-1").is_err());
        assert!(locate(tmp.path(), "").is_err());
    }

    #[test]
    fn a_reply_without_a_preceding_prompt_still_counts() {
        // 圧縮のあとなど、ユーザーの発言が transcript の先頭に無いとき。
        let r = replies(&[text("a1", "続きの応答")]);
        assert_eq!(r[0].text, "続きの応答");
    }
}
