use std::ffi::OsStr;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::Duration;

use ja_readability_core::backend::{Backend, BackendError, RewriteRequest, RewriteResult};
use ja_readability_core::claude_cli::ClaudeCli;
use ja_readability_core::dirs::Dirs;
use ja_readability_core::finding::{
    Answer, AnswerStatus, Comment, Extra, Finding, Findings, Project, Quote, Range, Session,
    Source, Status,
};
use ja_readability_core::proc::Runner;
use ja_readability_core::rewrite::{RewriteContext, mark_failed, request_rewrite};
use serde_json::{Value, json};

const OK: &str = r#"printf '%s\n' '{"structured_output":{"text":"parseDate を直しました。","answers":[{"comment":"c1","status":"filled","reply":"関数名を補いました。"}],"changes":[{"summary":"関数名を補う"}]},"total_cost_usd":0.12,"modelUsage":{"claude-example":{}}}'"#;

struct Fixture {
    tmp: tempfile::TempDir,
    dirs: Dirs,
    cli: ClaudeCli,
}

impl Fixture {
    fn new(body: &str) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs::from_vars(|name| (name == "HOME").then(|| tmp.path().into())).unwrap();
        fs::create_dir_all(&dirs.data).unwrap();
        let script = tmp.path().join("claude");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\nroot=${{0%/*}}\nprintf 'run\\n' >> \"$root/calls\"\nprintf '%s\\0' \"$@\" > \"$root/args\"\npwd -P > \"$root/cwd\"\n{body}\n"
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let runner = Runner::with(
            Some(OsStr::new("/usr/bin:/bin")),
            &[],
            dirs.data.clone(),
            Some(tmp.path().join("log")),
        );
        let cli = ClaudeCli::new(runner, script);
        Self { tmp, dirs, cli }
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.tmp.path().join(name)).unwrap()
    }

    fn args(&self) -> Vec<String> {
        self.read("args")
            .split_terminator('\0')
            .map(str::to_owned)
            .collect()
    }
}

fn comment() -> Comment {
    Comment {
        id: "c1".into(),
        range: Range { start: 1, end: 4 },
        quote: Quote {
            exact: "この関数".into(),
            prefix: String::new(),
            suffix: String::new(),
        },
        body: "parseDate のように関数名を書いてください。".into(),
        created_at: "2026-01-01T00:00:00+00:00".into(),
        extra: Extra::new(),
    }
}

fn request() -> RewriteRequest {
    let text = "この関数を直しました。".to_string();
    RewriteRequest {
        original: text.clone(),
        text,
        message_uuid: Some("example-reply".into()),
        comments: vec![comment()],
        previous_rounds: Vec::new(),
        rules: Some("関数名を書く。".into()),
        session: None,
        cwd: None,
        transcript: None,
        model: None,
        timeout: Duration::from_secs(5),
    }
}

#[test]
fn passes_the_transcript_and_flags_in_order_and_falls_back_to_data_cwd() {
    let fixture = Fixture::new(OK);
    let mut req = request();
    let transcript = fixture.tmp.path().join("example session.jsonl");
    req.transcript = Some(transcript.clone());
    req.session = Some("example-session".into());
    req.cwd = Some(fixture.tmp.path().join("example-app"));
    req.model = Some("example-model".into());

    let result = fixture.cli.rewrite(&req).unwrap();
    let args = fixture.args();
    assert_eq!(
        &args[..8],
        [
            "-p",
            "--resume",
            transcript.to_str().unwrap(),
            "--fork-session",
            "--no-session-persistence",
            "--output-format",
            "json",
            "--json-schema",
        ]
    );
    let schema: Value = serde_json::from_str(&args[8]).unwrap();
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(
        schema["properties"]["answers"]["items"]["required"],
        json!(["comment", "status", "reply"])
    );
    assert_eq!(
        &args[9..17],
        [
            "--tools",
            "Read,Grep,Glob",
            "--permission-mode",
            "dontAsk",
            "--max-turns",
            "8",
            "--model",
            "example-model",
        ]
    );
    assert_eq!(args.len(), 18);
    assert!(args[17].contains("<target uuid=\"example-reply\">"));
    assert!(args[17].contains("⟦c1⟧この関数⟦/c1⟧"));
    assert!(args[17].contains("<rules>\n関数名を書く。"));
    assert!(!args[17].contains("<conversation_fallback>"));
    assert_eq!(
        Path::new(fixture.read("cwd").trim()),
        fixture.dirs.data.canonicalize().unwrap()
    );
    assert_eq!(fixture.read("log"), "claude 0\n");
    assert_eq!(result.cost_usd, Some(0.12));
    assert_eq!(result.model.as_deref(), Some("claude-example"));
    assert_eq!(result.changes, ["関数名を補う"]);

    let cwd = req.cwd.as_ref().unwrap();
    fs::create_dir(cwd).unwrap();
    req.transcript = None;
    fixture.cli.rewrite(&req).unwrap();
    assert_eq!(
        &fixture.args()[1..4],
        ["--resume", "example-session", "--fork-session"]
    );
    assert_eq!(
        Path::new(fixture.read("cwd").trim()),
        cwd.canonicalize().unwrap()
    );
}

#[test]
fn missing_structured_output_and_usage_stop_without_retrying() {
    let missing = Fixture::new("printf '%s\\n' '{\"is_error\":false,\"result\":\"example-app\"}'");
    let mut req = request();
    req.session = Some("example-session".into());
    assert!(matches!(
        missing.cli.rewrite(&req),
        Err(BackendError::NoStructuredOutput)
    ));
    assert_eq!(missing.read("calls"), "run\n");

    let usage = Fixture::new(
        "printf '%s\\n' '{\"is_error\":true,\"result\":\"Usage limit · resets 8pm (Asia/Tokyo)\"}'; exit 1",
    );
    assert!(matches!(
        usage.cli.rewrite(&req),
        Err(BackendError::Usage { retry_at: Some(time) }) if time == "8pm (Asia/Tokyo)"
    ));
    assert_eq!(usage.read("calls"), "run\n");
}

#[test]
fn masks_tokens_and_retries_a_failed_fork_only_once() {
    let failure = Fixture::new(
        r#"printf '%s\n' omit a b c d e 'parseDate: ghp_example123 sk-ant-api03-example' >&2
exit 7"#,
    );
    let mut req = request();
    req.session = Some("example-session".into());
    let err = failure.cli.rewrite(&req).unwrap_err();
    let BackendError::Failed { code, stderr_tail } = err else {
        panic!("{err}")
    };
    assert_eq!(code, Some(7));
    assert_eq!(stderr_tail, "a\nb\nc\nd\ne\nparseDate: ghp_… sk-ant-…");
    assert_eq!(failure.read("calls"), "run\nrun\n");
    assert!(
        !failure
            .args()
            .iter()
            .any(|arg| arg == "--resume" || arg == "--fork-session")
    );
}

#[test]
fn timeout_does_not_retry() {
    let fixture = Fixture::new("while :; do :; done");
    let mut req = request();
    req.session = Some("example-session".into());
    req.timeout = Duration::from_secs(2);
    assert!(matches!(
        fixture.cli.rewrite(&req),
        Err(BackendError::Timeout)
    ));
    assert_eq!(fixture.read("calls"), "run\n");
}

#[test]
fn fallback_includes_the_original_and_only_turns_before_the_target() {
    let fixture = Fixture::new(&format!("if [ \"$2\" = --resume ]; then exit 7; fi\n{OK}"));
    let path = fixture.tmp.path().join("example-session.jsonl");
    let records = [
        json!({"type":"user","message":{"content":"example-app の parseDate を読みましたか？"}}),
        json!({"type":"assistant","uuid":"earlier","message":{"content":"parseDate は日付を読み取ります。"}}),
        json!({"type":"user","message":{"content":"parseDate を直してください。"}}),
        json!({"type":"assistant","uuid":"example-reply","message":{"content":"この関数を直しました。"}}),
        json!({"type":"user","message":{"content":"parseDate のあとのターンです。"}}),
    ];
    fs::write(
        &path,
        records
            .iter()
            .map(|record| format!("{record}\n"))
            .collect::<String>(),
    )
    .unwrap();
    let mut req = request();
    req.transcript = Some(path);
    let result = fixture.cli.rewrite(&req).unwrap();
    assert_eq!(fixture.read("calls"), "run\nrun\n");
    let args = fixture.args();
    assert_eq!(&args[..2], ["-p", "--no-session-persistence"]);
    assert!(
        !args
            .iter()
            .any(|arg| arg == "--resume" || arg == "--fork-session")
    );
    let prompt = args.last().unwrap();
    assert!(prompt.contains("<conversation_fallback>"));
    assert!(prompt.contains("parseDate は日付を読み取ります。"));
    assert!(prompt.contains("parseDate を直してください。"));
    assert!(prompt.contains("<original>\nこの関数を直しました。\n</original>"));
    assert!(!prompt.contains("あとのターン"));
    assert_eq!(result.warnings.len(), 1);
}

#[test]
fn removes_only_generated_markers_and_leaves_an_unmatched_quote_in_the_comments() {
    let fixture = Fixture::new(
        r#"printf '%s\n' '{"structured_output":{"text":"⟦⟦c1⟧⟧parseDate⟦⟦/c1⟧⟧ ⟦c1⟧","answers":[],"changes":[]}}'"#,
    );
    let mut req = request();
    req.text.push_str(" ⟦c1⟧");
    let mut unmatched = comment();
    unmatched.id = "c2".into();
    unmatched.quote.exact = "parseDate の別名".into();
    req.comments.push(unmatched);
    let result = fixture.cli.rewrite(&req).unwrap();
    assert_eq!(fixture.read("calls"), "run\n");
    assert_eq!(result.text, "parseDate ⟦c1⟧");
    assert_eq!(result.warnings.len(), 2);
    let prompt = fixture.args().pop().unwrap();
    assert!(prompt.contains("⟦⟦c1⟧⟧この関数⟦⟦/c1⟧⟧"));
    assert!(prompt.contains("<comment id=\"c2\" quote=\"parseDate の別名\">"));
    assert!(!prompt.contains("⟦⟦c2⟧⟧"));
}

#[test]
fn applies_a_new_round_and_includes_earlier_rounds_in_later_prompts() {
    let fixture = Fixture::new(OK);
    let mut finding = draft();
    finding.status = Status::Generating;
    finding.rounds[0].comments.push(comment());
    let updated =
        request_rewrite(&finding, &fixture.cli, RewriteContext::new(&fixture.dirs)).unwrap();
    assert_eq!(updated.status, Status::Draft);
    assert_eq!(updated.rounds[0], finding.rounds[0]);
    let round = &updated.rounds[1];
    assert_eq!(round.n, 2);
    assert_eq!(round.text, "parseDate を直しました。");
    assert!(round.comments.is_empty());
    let generated = round.generated.as_ref().unwrap();
    assert_eq!(
        generated.fork,
        Some(json!({"from":"example-session","persisted":false}))
    );
    assert_eq!(generated.cost_usd, Some(0.12));
    assert_eq!(generated.backend, "claude-cli");
    assert_eq!(generated.model.as_deref(), Some("claude-example"));
    assert_eq!(generated.extra["changes"], json!(["関数名を補う"]));
    assert!(chrono::DateTime::parse_from_rfc3339(&generated.at).is_ok());

    let mut updated = updated;
    updated.rounds[1].comments.push(comment());
    request_rewrite(&updated, &fixture.cli, RewriteContext::new(&fixture.dirs)).unwrap();
    let prompt = fixture.args().pop().unwrap();
    let previous = prompt
        .split_once("<previous_rounds>")
        .unwrap()
        .1
        .split_once("</previous_rounds>")
        .unwrap()
        .0;
    assert!(previous.contains("この関数を直しました。"));
    assert!(previous.contains("parseDate のように関数名を書いてください。"));
    assert!(previous.contains("\"reply\":\"関数名を補いました。\""));
}

struct UnknownBackend;

impl Backend for UnknownBackend {
    fn rewrite(&self, _: &RewriteRequest) -> Result<RewriteResult, BackendError> {
        Ok(RewriteResult {
            answers: vec![Answer {
                comment: "c1".into(),
                status: AnswerStatus::Unknown,
                reply: "parseDate の情報が足りません。".into(),
            }],
            ..RewriteResult::default()
        })
    }
}

#[test]
fn requires_comments_and_preserves_them_when_saving_a_failure() {
    let fixture = Fixture::new(OK);
    let mut finding = draft();
    assert!(request_rewrite(&finding, &fixture.cli, RewriteContext::new(&fixture.dirs)).is_err());
    assert!(!fixture.tmp.path().join("calls").exists());
    finding.status = Status::Generating;
    finding.rounds[0].comments.push(comment());
    let failed = mark_failed(&finding, &"parseDate ghp_example123");
    let findings = Findings::new(&fixture.dirs);
    findings.save(&failed).unwrap();
    let saved = findings.load(&finding.id).unwrap();
    assert_eq!(saved.status, Status::Failed);
    assert_eq!(saved.rounds, finding.rounds);
    assert_eq!(saved.extra["rewriteError"]["message"], "parseDate ghp_…");
    let retried =
        request_rewrite(&saved, &UnknownBackend, RewriteContext::new(&fixture.dirs)).unwrap();
    assert!(!retried.extra.contains_key("rewriteError"));
    assert_eq!(
        retried.rounds[1].generated.as_ref().unwrap().unknowns,
        ["c1"]
    );
}

fn draft() -> Finding {
    Finding::new_draft(
        "2026-01-01-0001".into(),
        Source::ClaudeCode,
        Project {
            name: "example-app".into(),
            cwd: None,
            branch: None,
            extra: Extra::new(),
        },
        Some(Session {
            session_id: "example-session".into(),
            message_uuid: "example-reply".into(),
            transcript: None,
            claude_version: None,
            model: None,
            extra: Extra::new(),
        }),
        "この関数を直しました。".into(),
    )
}
