//! `jr send` の本体。応答を指摘(下書き)として保存し、transcript を写し、受け箱に置く。
//!
//! モデルは呼ばない(トークンを使わない)。
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Local, SecondsFormat};

use crate::config::Config;
use crate::dirs::Dirs;
use crate::finding::{Extra, Finding, Findings, Project, Session, Source};
use crate::fsutil::copy_atomic;
use crate::inbox::{Inbox, Item};
use crate::project;
use crate::transcript::{self, is_safe_id};

#[derive(Clone, Debug)]
pub struct SendRequest {
    /// 分かっていれば。無ければ transcript の中の `sessionId` を使う。
    pub session_id: Option<String>,
    pub transcript_path: PathBuf,
    /// 分かっていれば。無ければ transcript の中の `cwd` を使う。
    pub cwd: Option<PathBuf>,
    /// 何個前の応答か(1 が直前)。
    pub back: usize,
    pub source: Source,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sent {
    pub finding_id: String,
    pub transcript_copied: bool,
    pub warnings: Vec<String>,
}

pub fn send(dirs: &Dirs, config: &Config, req: &SendRequest, now: DateTime<Local>) -> Result<Sent> {
    let reply = transcript::nth_reply_from_end(&req.transcript_path, req.back)?;
    // セッションの id は、transcript のファイル名(`<id>.jsonl`)で決まる。中の記録の `sessionId` は、
    // 再開・分岐したセッションでは前の会話の id のことがあるので、比べに使わない。
    let stem = req
        .transcript_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(str::to_string);
    let session_id = match (req.session_id.clone().filter(|s| !s.is_empty()), stem) {
        (Some(given), Some(stem)) if given != stem => {
            // 別の会話のファイルを渡されて、同じ id の写しを上書きしないように。
            bail!("transcript のファイル名({stem})が指定のセッション({given})と違う")
        }
        (Some(given), _) => given,
        (None, Some(stem)) => stem,
        (None, None) => bail!("セッションの id が分からない"),
    };
    if !is_safe_id(&session_id) {
        bail!("セッションの id の形が違う: {session_id}");
    }
    let cwd = req
        .cwd
        .clone()
        .or_else(|| reply.cwd.as_deref().map(PathBuf::from));
    let project = Project {
        name: cwd
            .as_deref()
            .map(project::name_of)
            .unwrap_or_else(|| "unknown".to_string()),
        cwd: cwd.as_deref().map(|p| p.to_string_lossy().into_owned()),
        branch: reply.git_branch.clone().filter(|b| b != "HEAD"),
        extra: Extra::new(),
    };

    let mut warnings = Vec::new();
    let copied = copy_transcript(
        dirs,
        config,
        &req.transcript_path,
        &session_id,
        &mut warnings,
    )?;

    let store = Findings::new(dirs);
    let id = store.reserve(&now.format("%Y-%m-%d").to_string())?;
    let finding = Finding::new_draft(
        id.clone(),
        req.source,
        project,
        Some(Session {
            session_id: session_id.clone(),
            message_uuid: reply.uuid.clone(),
            transcript: copied.then(|| format!("transcripts/{session_id}.jsonl")),
            claude_version: reply.claude_version.clone(),
            model: reply.model.clone(),
            extra: Extra::new(),
        }),
        reply.text,
    );
    let sent_at = now.to_rfc3339_opts(SecondsFormat::Secs, false);
    let saved = store
        .save(&finding)
        .and_then(|()| Inbox::new(dirs).put(&Item::new(id.clone(), sent_at)));
    if let Err(e) = saved {
        store.discard(&id);
        return Err(e);
    }
    Ok(Sent {
        finding_id: id,
        transcript_copied: copied,
        warnings,
    })
}

/// transcript を `transcripts/<session_id>.jsonl` に写す。上限を超えたら写さず、警告を足す。
fn copy_transcript(
    dirs: &Dirs,
    config: &Config,
    from: &Path,
    session_id: &str,
    warnings: &mut Vec<String>,
) -> Result<bool> {
    let size = fs::metadata(from)
        .with_context(|| format!("{} を調べられない", from.display()))?
        .len();
    let limit = config.transcript.max_bytes;
    if size > limit {
        warnings.push(format!(
            "transcript が {size} バイトで、上限 {limit} バイトを超えるので写さなかった(直し案は元の会話なしで作ることになる)"
        ));
        return Ok(false);
    }
    copy_atomic(
        from,
        &dirs.transcripts().join(format!("{session_id}.jsonl")),
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn dirs(root: &Path) -> Dirs {
        Dirs {
            data: root.join("data"),
            config: root.join("config"),
            state: root.join("state"),
            cache: root.join("cache"),
        }
    }

    fn write_transcript(path: &Path, cwd: &Path) {
        let recs = [
            json!({"type":"user","uuid":"u1","sessionId":"s-1","message":{"role":"user","content":"parseDate を直して"}}),
            json!({"type":"assistant","uuid":"a1","sessionId":"s-1","cwd":cwd,"gitBranch":"fix/date","version":"2.0.0",
                "message":{"role":"assistant","model":"claude-example","content":[{"type":"text","text":"それを直したので、上記の問題は解消されました。"}]}}),
        ];
        let body: String = recs.iter().map(|r| format!("{r}\n")).collect();
        fs::write(path, body).unwrap();
    }

    fn request(path: PathBuf) -> SendRequest {
        SendRequest {
            session_id: Some("s-1".into()),
            transcript_path: path,
            cwd: None,
            back: 1,
            source: Source::ClaudeCode,
        }
    }

    #[test]
    fn saves_a_draft_copies_the_transcript_and_fills_the_inbox() {
        let tmp = tempfile::tempdir().unwrap();
        let d = dirs(tmp.path());
        let repo = tmp.path().join("example-app");
        fs::create_dir_all(repo.join(".git")).unwrap();
        let path = tmp.path().join("s-1.jsonl");
        write_transcript(&path, &repo);

        let sent = send(&d, &Config::default(), &request(path.clone()), Local::now()).unwrap();
        assert!(sent.transcript_copied && sent.warnings.is_empty());

        let f = Findings::new(&d).load(&sent.finding_id).unwrap();
        assert_eq!(f.original, "それを直したので、上記の問題は解消されました。");
        assert_eq!(f.rounds.len(), 1);
        assert_eq!(f.rounds[0].text, f.original);
        assert_eq!(f.project.name, "example-app");
        assert_eq!(f.project.branch.as_deref(), Some("fix/date"));
        let s = f.session.unwrap();
        assert_eq!(s.session_id, "s-1");
        assert_eq!(s.message_uuid, "a1");
        assert_eq!(s.model.as_deref(), Some("claude-example"));
        assert_eq!(s.transcript.as_deref(), Some("transcripts/s-1.jsonl"));
        assert_eq!(
            fs::read(d.resolve("transcripts/s-1.jsonl")).unwrap(),
            fs::read(&path).unwrap()
        );

        let items = Inbox::new(&d).list().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].finding_id, sent.finding_id);
    }

    #[test]
    fn a_big_transcript_is_not_copied_but_the_finding_is_kept() {
        let tmp = tempfile::tempdir().unwrap();
        let d = dirs(tmp.path());
        let path = tmp.path().join("s-1.jsonl");
        write_transcript(&path, tmp.path());
        let mut config = Config::default();
        config.transcript.max_bytes = 10;
        let sent = send(&d, &config, &request(path), Local::now()).unwrap();
        assert!(!sent.transcript_copied);
        assert_eq!(sent.warnings.len(), 1);
        let f = Findings::new(&d).load(&sent.finding_id).unwrap();
        assert_eq!(f.session.unwrap().transcript, None);
        assert!(!d.resolve("transcripts/s-1.jsonl").exists());
    }

    #[test]
    fn session_id_falls_back_to_the_file_name() {
        let tmp = tempfile::tempdir().unwrap();
        let d = dirs(tmp.path());
        let path = tmp.path().join("x.jsonl");
        write_transcript(&path, tmp.path());
        let mut req = request(path);
        req.session_id = None;
        let sent = send(&d, &Config::default(), &req, Local::now()).unwrap();
        let f = Findings::new(&d).load(&sent.finding_id).unwrap();
        assert_eq!(f.session.unwrap().session_id, "x");
    }

    #[test]
    fn a_forked_session_whose_records_carry_the_old_id_still_sends() {
        let tmp = tempfile::tempdir().unwrap();
        let d = dirs(tmp.path());
        let path = tmp.path().join("s-2.jsonl"); // 記録の sessionId は s-1(前の会話の写し)
        write_transcript(&path, tmp.path());
        let mut req = request(path);
        req.session_id = Some("s-2".into());
        let sent = send(&d, &Config::default(), &req, Local::now()).unwrap();
        assert!(d.resolve("transcripts/s-2.jsonl").is_file());
        let f = Findings::new(&d).load(&sent.finding_id).unwrap();
        assert_eq!(f.session.unwrap().session_id, "s-2");
    }

    #[test]
    fn failures_leave_nothing_behind() {
        let tmp = tempfile::tempdir().unwrap();
        let d = dirs(tmp.path());
        // 応答が無い transcript
        let path = tmp.path().join("s-1.jsonl");
        fs::write(&path, "").unwrap();
        assert!(send(&d, &Config::default(), &request(path.clone()), Local::now()).is_err());
        // 変な id
        write_transcript(&path, tmp.path());
        let mut req = request(path);
        req.session_id = Some("../evil".into());
        assert!(send(&d, &Config::default(), &req, Local::now()).is_err());
        assert!(Findings::new(&d).list().unwrap().is_empty());
        assert!(Inbox::new(&d).list().unwrap().is_empty());
        assert!(!d.transcripts().exists());
    }

    #[test]
    fn an_unwritable_inbox_leaves_no_finding() {
        let tmp = tempfile::tempdir().unwrap();
        let d = dirs(tmp.path());
        let path = tmp.path().join("s-1.jsonl");
        write_transcript(&path, tmp.path());
        // inbox の場所をファイルで塞ぐ。
        fs::create_dir_all(&d.data).unwrap();
        fs::write(d.inbox(), "").unwrap();
        assert!(send(&d, &Config::default(), &request(path), Local::now()).is_err());
        assert!(Findings::new(&d).list().unwrap().is_empty());
    }

    #[test]
    fn a_transcript_of_another_session_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let d = dirs(tmp.path());
        let path = tmp.path().join("other.jsonl");
        write_transcript(&path, tmp.path());
        let mut req = request(path);
        req.session_id = Some("s-2".into());
        assert!(send(&d, &Config::default(), &req, Local::now()).is_err());
        assert!(!d.transcripts().exists());
    }

    #[test]
    fn two_sends_get_two_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let d = dirs(tmp.path());
        let path = tmp.path().join("s-1.jsonl");
        write_transcript(&path, tmp.path());
        let a = send(&d, &Config::default(), &request(path.clone()), Local::now()).unwrap();
        let b = send(&d, &Config::default(), &request(path), Local::now()).unwrap();
        assert_ne!(a.finding_id, b.finding_id);
        assert_eq!(Inbox::new(&d).list().unwrap().len(), 2);
    }
}
