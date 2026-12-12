use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::PathBuf;

use ja_readability_core::claude_cli::ClaudeCli;
use ja_readability_core::dirs::Dirs;
use ja_readability_core::finding::{
    AnswerStatus, Comment, Finding, Findings, Project, Quote, Range, Session, Source, Status,
};
use ja_readability_core::rewrite::{
    MISSING_COMMENT_REPLY, RewriteContext, request_rewrite, rewrite_error, save_rewrite_result,
    start_saved_rewrite,
};
use serde_json::Value;

#[test]
#[ignore = "Claude Code の認証と、手元の試験用 transcript が要る"]
fn real_claude_end_to_end() {
    if env::var("JR_REAL_CLAUDE_E2E").as_deref() != Ok("1") {
        return;
    }
    let (Some(transcript), Ok(uuid)) = (
        env::var_os("JR_E2E_TRANSCRIPT"),
        env::var("JR_E2E_MESSAGE_UUID"),
    ) else {
        return;
    };
    if transcript.is_empty() || uuid.is_empty() {
        return;
    }
    let transcript = PathBuf::from(transcript);
    assert!(
        transcript.is_absolute(),
        "JR_E2E_TRANSCRIPT は絶対パスで指定してください"
    );
    let session_id = BufReader::new(File::open(&transcript).unwrap())
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(&line.unwrap()).ok())
        .find(|record| record["type"] == "assistant" && record["uuid"].as_str() == Some(&uuid))
        .and_then(|record| record["sessionId"].as_str().map(str::to_owned))
        .expect("指定した UUID のレコードに sessionId が必要です");
    assert!(ja_readability_core::transcript::is_safe_id(&session_id));

    let temp = tempfile::tempdir().unwrap();
    let dirs = Dirs {
        data: temp.path().join("data"),
        config: temp.path().join("config"),
        state: temp.path().join("state"),
        cache: temp.path().join("cache"),
    };
    fs::create_dir_all(dirs.transcripts()).unwrap();
    let copy = format!("transcripts/{session_id}.jsonl");
    fs::copy(transcript, dirs.resolve(&copy)).unwrap();
    let id = "2026-01-01-0042";
    let original = "parseDate はエラーを返します。";
    let mut finding = Finding::new_draft(
        id.into(),
        Source::ClaudeCode,
        Project {
            name: "example-app".into(),
            cwd: None,
            branch: None,
            extra: Default::default(),
        },
        Some(Session {
            session_id,
            message_uuid: uuid,
            transcript: Some(copy),
            claude_version: None,
            model: None,
            extra: Default::default(),
        }),
        original.into(),
    );
    finding.rounds[0].comments.push(Comment {
        id: "c1".into(),
        range: Range {
            start: 0,
            end: original.len(),
        },
        quote: Quote {
            exact: original.into(),
            prefix: String::new(),
            suffix: String::new(),
        },
        body: "エラーが起きる入力を本文に補ってください。".into(),
        created_at: "2026-01-01T10:00:00+09:00".into(),
        extra: Default::default(),
    });
    let store = Findings::new(&dirs);
    store.save(&finding).unwrap();
    let snapshot = start_saved_rewrite(&store, id).unwrap().unwrap();
    assert_eq!(snapshot.status, Status::Generating);
    let backend = ClaudeCli::from_dirs(&dirs).unwrap();
    let result = request_rewrite(&snapshot, &backend, RewriteContext::new(&dirs));
    save_rewrite_result(&store, &snapshot, result, |_| Ok(())).unwrap();

    let saved = store.load(id).unwrap();
    assert_eq!(
        saved.status,
        Status::Draft,
        "{}",
        rewrite_error(&saved).unwrap_or_default()
    );
    assert_eq!(saved.rounds.len(), 2);
    let generated = saved.rounds[1].generated.as_ref().unwrap();
    assert!(generated.fork.is_some(), "元の会話から分岐できませんでした");
    let answer = generated
        .answers
        .iter()
        .find(|answer| answer.comment == "c1")
        .expect("コメント c1 に対応する回答が必要です");
    assert!(
        !answer.reply.trim().is_empty(),
        "コメント c1 の回答が空です"
    );
    assert!(
        answer.status != AnswerStatus::Unknown || answer.reply.trim() != MISSING_COMMENT_REPLY,
        "コメント c1 への回答がなく、定型文で補われました"
    );
}
