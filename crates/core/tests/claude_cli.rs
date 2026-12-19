use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use ja_readability_core::backend::{Backend, BackendError, RewriteRequest, RewriteResult};
use ja_readability_core::claude_cli::ClaudeCli;
use ja_readability_core::dirs::Dirs;
use ja_readability_core::finding::{
    Answer, AnswerStatus, Comment, Extra, Finding, Findings, Project, Quote, Range, Session,
    Source, Status,
};
use ja_readability_core::proc::{CancelHandle, Runner};
use ja_readability_core::rewrite::{RewriteContext, mark_failed, request_rewrite};
use ja_readability_core::tags::TagRequest;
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
                "#!/bin/sh\nroot=${{0%/*}}\nprintf 'run\\n' >> \"$root/calls\"\nprintf '%s\\0' \"$@\" > \"$root/args\"\npwd -P > \"$root/cwd\"\ncat > \"$root/prompt\" || exit 99\n{body}\n"
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        let runner = Runner::with(
            std::env::var_os("PATH").as_deref(),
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
        cancel: CancelHandle::default(),
    }
}

#[test]
fn passes_the_transcript_and_flags_in_order_and_falls_back_to_data_cwd() {
    let fixture = Fixture::new(OK);
    let mut req = request();
    let transcript = fixture.tmp.path().join("example session.jsonl");
    fs::write(&transcript, "").unwrap();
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
        &args[9..],
        [
            "--tools",
            "Read,Grep,Glob",
            "--strict-mcp-config",
            "--permission-mode",
            "dontAsk",
            "--setting-sources",
            "user",
            "--max-turns",
            "8",
            "--model",
            "example-model",
        ]
    );
    let prompt = fixture.read("prompt");
    assert!(prompt.contains("<target uuid=\"example-reply\">"));
    assert!(prompt.contains("⟦c1⟧この関数⟦/c1⟧"));
    assert!(prompt.contains("<rules>\n関数名を書く。"));
    assert!(!prompt.contains("<conversation_fallback>"));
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
    fs::remove_file(&transcript).unwrap();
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
fn sends_a_large_prompt_in_full_through_stdin() {
    let fixture = Fixture::new(OK);
    let mut req = request();
    req.session = Some("example-session".into());
    let large_text = format!("{}parseDate の末尾", "a".repeat(300_000));
    req.text = large_text.clone();
    assert!(fixture.cli.rewrite(&req).unwrap().forked);
    assert_eq!(fixture.args().last().map(String::as_str), Some("8"));
    assert!(fixture.read("prompt").contains(&large_text));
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
fn context_and_turn_limits_are_failed_even_on_exit_zero() {
    for message in ["Reached the max turns limit", "Context limit exceeded"] {
        let fixture = Fixture::new(&format!(
            "printf '%s\\n' '{{\"is_error\":true,\"result\":\"{message}\"}}'"
        ));
        assert!(matches!(
            fixture.cli.rewrite(&request()),
            Err(BackendError::Failed { code: Some(0), .. })
        ));
        assert_eq!(fixture.read("calls"), "run\n");
    }
}

#[test]
fn recognizes_the_rate_limit_and_the_usage_reset_message() {
    for (message, expected) in [
        ("Rate limit exceeded", None),
        (
            "You have hit your limit · resets 8pm (Asia/Tokyo)",
            Some("8pm (Asia/Tokyo)"),
        ),
    ] {
        let fixture = Fixture::new(&format!(
            "printf '%s\\n' '{{\"is_error\":true,\"result\":\"{message}\"}}'"
        ));
        assert!(matches!(
            fixture.cli.rewrite(&request()),
            Err(BackendError::Usage { retry_at }) if retry_at.as_deref() == expected
        ));
    }
}

#[test]
fn exit_zero_with_is_error_retries_without_the_session_and_saves_a_null_fork() {
    let fixture = Fixture::new(&format!(
        "if [ \"$2\" = --resume ]; then printf '%s\\n' '{{\"is_error\":true}}'; exit 0; fi\n{OK}"
    ));
    let mut finding = draft();
    finding.rounds[0].comments.push(comment());
    let updated =
        request_rewrite(&finding, &fixture.cli, RewriteContext::new(&fixture.dirs)).unwrap();
    assert_eq!(fixture.read("calls"), "run\nrun\n");
    let generated = updated.rounds[1].generated.as_ref().unwrap();
    assert!(generated.fork.is_none());
    let json = serde_json::to_value(generated).unwrap();
    assert_eq!(json.get("fork"), Some(&Value::Null));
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
    // 他の試験が CPU を使っていても、偽の claude が起動してから時間切れになる長さにする。
    req.timeout = Duration::from_secs(6);
    assert!(matches!(
        fixture.cli.rewrite(&req),
        Err(BackendError::Timeout)
    ));
    assert_eq!(fixture.read("calls"), "run\n");
}

#[test]
fn cancellation_stops_the_running_claude() {
    check_cancellation(false);
}

#[test]
fn dropping_the_guard_stops_the_running_claude() {
    check_cancellation(true);
}

fn check_cancellation(drop_guard: bool) {
    use rustix::io::Errno;
    use rustix::process::{Pid, test_kill_process};

    let fixture =
        Fixture::new("trap '' TERM\nsleep 30 &\nprintf '%s\\n' \"$$\" > \"$root/ready\"\nwait");
    let mut req = request();
    req.session = Some("example-session".into());
    req.timeout = Duration::from_secs(8);
    let handle = req.cancel.clone();
    let guard = handle.guard();
    std::thread::scope(|scope| {
        let worker = scope.spawn(|| fixture.cli.rewrite(&req));
        let started = Instant::now();
        let ready = fixture.tmp.path().join("ready");
        let pid = loop {
            if let Some(pid) = fs::read_to_string(&ready)
                .ok()
                .and_then(|text| text.trim().parse().ok())
                .and_then(Pid::from_raw)
            {
                break pid;
            }
            assert!(
                started.elapsed() < Duration::from_secs(4),
                "偽の claude が起動しなかった"
            );
            std::thread::sleep(Duration::from_millis(10));
        };
        assert_eq!(test_kill_process(pid), Ok(()));
        if drop_guard {
            drop(guard);
        } else {
            handle.cancel();
        }
        assert!(matches!(
            worker.join().unwrap(),
            Err(BackendError::Cancelled)
        ));
        assert_eq!(test_kill_process(pid), Err(Errno::SRCH));
    });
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
        args.windows(2)
            .any(|pair| pair == ["--setting-sources", "user"])
    );
    assert!(args.iter().any(|arg| arg == "--strict-mcp-config"));
    assert!(
        !args
            .iter()
            .any(|arg| arg == "--resume" || arg == "--fork-session")
    );
    let prompt = fixture.read("prompt");
    assert!(prompt.contains("<conversation_fallback>"));
    assert!(prompt.contains("parseDate は日付を読み取ります。"));
    assert!(prompt.contains("parseDate を直してください。"));
    assert!(prompt.contains("<original>\nこの関数を直しました。\n</original>"));
    assert!(!prompt.contains("あとのターン"));
    assert_eq!(result.warnings.len(), 1);
    assert!(!result.forked);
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
    let prompt = fixture.read("prompt");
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
    let prompt = fixture.read("prompt");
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

struct PartialBackend;

impl Backend for PartialBackend {
    fn rewrite(&self, _: &RewriteRequest) -> Result<RewriteResult, BackendError> {
        let answer = |comment: &str| Answer {
            comment: comment.into(),
            status: AnswerStatus::Filled,
            reply: "parseDate の引数を補いました。".into(),
        };
        Ok(RewriteResult {
            text: "parseDate を直しました。".into(),
            answers: vec![answer("c1"), answer("c1"), answer("zz")],
            ..RewriteResult::default()
        })
    }
}

#[test]
fn comments_without_an_answer_become_unknown() {
    let fixture = Fixture::new(OK);
    let mut finding = draft();
    let mut second = comment();
    second.id = "c2".into();
    finding.rounds[0].comments.push(comment());
    finding.rounds[0].comments.push(second);
    let updated = request_rewrite(
        &finding,
        &PartialBackend,
        RewriteContext::new(&fixture.dirs),
    )
    .unwrap();
    let generated = updated.rounds[1].generated.as_ref().unwrap();
    let ids: Vec<_> = generated
        .answers
        .iter()
        .map(|a| a.comment.as_str())
        .collect();
    assert_eq!(ids, ["c1", "c2"]);
    assert_eq!(generated.answers[0].status, AnswerStatus::Filled);
    assert_eq!(generated.answers[1].status, AnswerStatus::Unknown);
    assert_eq!(generated.unknowns, ["c2"]);
    assert_eq!(generated.extra["warnings"].as_array().unwrap().len(), 2);
}

fn tag_request() -> TagRequest {
    let mut finding = Finding::new_draft(
        "2026-01-01-0042".into(),
        Source::ClaudeCode,
        Project {
            name: "example-app".into(),
            cwd: None,
            branch: None,
            extra: Extra::new(),
        },
        None,
        "この関数を直しました。".into(),
    );
    finding.rounds[0].comments.push(comment());
    let mut next = finding.rounds[0].clone();
    next.n = 2;
    next.text = "parseDate を直しました。".into();
    next.comments.clear();
    next.generated = Some(ja_readability_core::finding::Generated {
        at: "2026-01-01T00:00:00+00:00".into(),
        backend: "claude-cli".into(),
        model: None,
        fork: None,
        answers: vec![Answer {
            comment: "c1".into(),
            status: AnswerStatus::Filled,
            reply: "関数名を補いました。".into(),
        }],
        unknowns: Vec::new(),
        cost_usd: None,
        extra: Extra::new(),
    });
    finding.rounds.push(next);
    TagRequest::new(
        &finding,
        ["指示語", "主語省略", "用語"].map(String::from).to_vec(),
    )
}

fn tags_reply(tags: Value) -> String {
    format!(
        "printf '%s\\n' '{}'",
        json!({ "structured_output": { "tags": tags } })
    )
}

#[test]
fn suggests_tags_with_a_fresh_toolless_call() {
    let fixture = Fixture::new(&tags_reply(json!(["用語", "指示語", "指示語"])));
    let tags = fixture.cli.suggest_tags(&tag_request()).unwrap();
    assert_eq!(tags, ["指示語", "用語"]);

    let args = fixture.args();
    assert_eq!(
        &args[..5],
        [
            "-p",
            "--no-session-persistence",
            "--output-format",
            "json",
            "--json-schema",
        ]
    );
    let schema: Value = serde_json::from_str(&args[5]).unwrap();
    assert_eq!(
        schema["properties"]["tags"]["items"]["enum"],
        json!(["指示語", "主語省略", "用語"])
    );
    assert_eq!(
        &args[6..],
        [
            "--tools",
            "",
            "--strict-mcp-config",
            "--permission-mode",
            "dontAsk",
            "--setting-sources",
            "user",
            "--max-turns",
            "4",
            "--model",
            "sonnet",
        ]
    );
    let prompt = fixture.read("prompt");
    assert!(prompt.contains("<original>\nこの関数を直しました。"));
    assert!(prompt.contains("<quote>この関数</quote>"));
    assert!(prompt.contains("<reply>関数名を補いました。</reply>"));
    assert!(prompt.contains("<revised>\nparseDate を直しました。"));
    assert_eq!(
        Path::new(fixture.read("cwd").trim()),
        fixture.dirs.data.canonicalize().unwrap()
    );
}

#[test]
fn drops_tags_outside_the_candidates() {
    let fixture = Fixture::new(&tags_reply(json!(["候補の外", "主語省略"])));
    assert_eq!(
        fixture.cli.suggest_tags(&tag_request()).unwrap(),
        ["主語省略"]
    );
}

#[test]
fn a_wrong_shape_timeout_or_missing_claude_is_an_error() {
    for body in [
        tags_reply(json!("指示語")),
        "printf '%s\\n' '{\"structured_output\":{}}'".into(),
        "printf '%s\\n' 'example'".into(),
        "printf '%s\\n' '{\"is_error\":false}'".into(),
    ] {
        let fixture = Fixture::new(&body);
        assert!(
            matches!(
                fixture.cli.suggest_tags(&tag_request()),
                Err(BackendError::NoStructuredOutput)
            ),
            "{body}"
        );
    }

    let slow = Fixture::new("sleep 30");
    let mut req = tag_request();
    req.timeout = Duration::from_millis(100);
    assert!(matches!(
        slow.cli.suggest_tags(&req),
        Err(BackendError::Timeout)
    ));

    let missing = Fixture::new(OK);
    fs::remove_file(missing.tmp.path().join("claude")).unwrap();
    assert!(matches!(
        missing.cli.suggest_tags(&tag_request()),
        Err(BackendError::Io(_))
    ));
}
