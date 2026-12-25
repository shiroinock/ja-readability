use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use ja_readability_core::backend::BackendError;
use ja_readability_core::claude_cli::ClaudeCli;
use ja_readability_core::dirs::Dirs;
use ja_readability_core::finding::{
    Answer, AnswerStatus, Comment, Extra, Finding, Generated, Project, Quote, Range, Source, Status,
};
use ja_readability_core::import::{DraftRequest, Op, draft_all};
use ja_readability_core::proc::{CancelHandle, Runner};
use ja_readability_core::rules::Rules;
use serde_json::{Value, json};

struct Fixture {
    tmp: tempfile::TempDir,
    dirs: Dirs,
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
                "#!/bin/sh\nroot=${{0%/*}}\nprintf 'run\\n' >> \"$root/calls\"\nprintf '%s\\0' \"$@\" > \"$root/args\"\ncat > \"$root/prompt\" || exit 99\n{body}\n"
            ),
        )
        .unwrap();
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
        Self { tmp, dirs }
    }

    fn cli(&self) -> ClaudeCli {
        let runner = Runner::with(
            std::env::var_os("PATH").as_deref(),
            &[],
            self.dirs.data.clone(),
            None,
        );
        ClaudeCli::new(runner, self.tmp.path().join("claude"))
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.tmp.path().join(name)).unwrap()
    }

    fn calls(&self) -> usize {
        fs::read_to_string(self.tmp.path().join("calls"))
            .map(|calls| calls.lines().count())
            .unwrap_or(0)
    }
}

fn rules() -> Rules {
    serde_json::from_value(json!({
        "version": 3,
        "budget": {"maxRules": 5, "maxChars": 4000},
        "rules": [
            {"id": "R01", "title": "指示語は名前で書く", "instead": "指す物の名前を書く。",
             "reason": "指す先を探し直さずに済む。", "bad": "上記を直した。", "good": "parseDate を直した。"},
            {"id": "R02", "title": "カタカナ語は訳さない", "instead": "定着した語はカタカナで書く。",
             "reason": "訳すと読み手が戸惑う。", "bad": "種を決める。", "good": "シードを決める。",
             "pinned": true}
        ]
    }))
    .unwrap()
}

fn finding(id: &str) -> Finding {
    let mut finding = Finding::new_draft(
        id.into(),
        Source::ClaudeCode,
        Project {
            name: "example-app".into(),
            cwd: None,
            branch: None,
            extra: Extra::new(),
        },
        None,
        "それを直しました。".into(),
    );
    finding.status = Status::Confirmed;
    finding.tags = vec!["指示語".into()];
    finding.rounds[0].comments.push(Comment {
        id: "c1".into(),
        range: Range { start: 0, end: 6 },
        quote: Quote {
            exact: "それ".into(),
            prefix: String::new(),
            suffix: String::new(),
        },
        body: "「それ」が何を指すのかわからない".into(),
        created_at: "2026-01-01T00:00:00+00:00".into(),
        extra: Extra::new(),
    });
    let mut next = finding.rounds[0].clone();
    next.n = 2;
    next.text = "parseDate を直しました。".into();
    next.comments.clear();
    next.generated = Some(Generated {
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
    finding
}

fn reply(proposals: Value) -> String {
    format!(
        "printf '%s\\n' '{}'",
        json!({ "structured_output": { "proposals": proposals } })
    )
}

fn good_rule() -> Value {
    json!({
        "title": "見出しは動詞で終える", "instead": "名詞で終えず、動詞で書く。",
        "reason": "名詞だけでは、した事かする事かが分からない。",
        "bad": "- 日付の修正", "good": "- 日付のずれを直した。", "check": "llm"
    })
}

#[test]
fn drafts_proposals_with_a_fresh_toolless_call_and_fills_in_the_finding() {
    let fixture = Fixture::new(&reply(json!([
        {"op": "addExample", "targets": ["R01"],
         "example": {"bad": "それを直した。", "good": "parseDate を直した。"}, "why": "指示語の例"},
        {"op": "add", "rule": good_rule(), "why": "新しい"},
    ])));
    let rules = rules();
    let request = DraftRequest::new(&finding("2026-01-02-0002"), &rules);
    let draft = fixture.cli().draft_proposals(&request, &rules).unwrap();
    assert_eq!(draft.proposals.len(), 2);
    assert!(draft.dropped.is_empty());
    assert_eq!(draft.proposals[0].op, Op::AddExample);
    // 指摘の id とタグは、LLM でなくアプリが入れる。
    for proposal in &draft.proposals {
        assert_eq!(proposal.from, ["2026-01-02-0002"]);
        assert_eq!(proposal.tags, ["指示語"]);
    }

    let args: Vec<String> = fixture
        .read("args")
        .split_terminator('\0')
        .map(str::to_owned)
        .collect();
    assert_eq!(
        args[..3],
        ["-p", "--no-session-persistence", "--output-format"]
    );
    for flag in [
        "--strict-mcp-config",
        "--tools",
        "--setting-sources",
        "user",
        "--json-schema",
    ] {
        assert!(args.iter().any(|arg| arg == flag), "{flag}");
    }
    let position = |flag: &str| args.iter().position(|arg| arg == flag).unwrap();
    assert_eq!(args[position("--tools") + 1], "");
    assert!(
        !args
            .iter()
            .any(|arg| arg == "--resume" || arg == "--fork-session")
    );
    let schema: Value = serde_json::from_str(&args[position("--json-schema") + 1]).unwrap();
    assert_eq!(
        schema["properties"]["proposals"]["items"]["properties"]["rule"]["properties"]["check"]["enum"]
            [0],
        "llm"
    );
    let prompt = fixture.read("prompt");
    assert!(prompt.contains("<original>\nそれを直しました。"));
    assert!(prompt.contains("<reply>関数名を補いました。</reply>"));
    assert!(prompt.contains("<revised>\nparseDate を直しました。"));
    assert!(prompt.contains("<rule id=\"R02\" check=\"none\" pinned=\"true\">"));
}

#[test]
fn drops_proposals_that_cannot_be_applied_and_keeps_the_rest() {
    let fixture = Fixture::new(&reply(json!([
        {"op": "remove", "targets": ["R09"], "why": "対象が無い"},
        {"op": "rewrite", "targets": ["R02"], "rule": good_rule(), "why": "固定を変える"},
        {"op": "merge", "targets": ["R01"], "rule": good_rule(), "why": "1 つだけ"},
        {"op": "add", "why": "ルールの中身が無い"},
        {"op": "add", "rule": {"title": "a", "instead": "b", "reason": "一つ目。二つ目。",
                                "bad": "c", "good": "d", "check": "llm"}, "why": "reason が 2 文"},
        {"op": "unknown", "why": "op が違う"},
        {"op": "add", "rule": good_rule(), "why": "これだけ残る"},
        {"op": "add", "rule": good_rule(), "why": "2 件目"},
        {"op": "add", "rule": good_rule(), "why": "3 件目"},
        {"op": "add", "rule": good_rule(), "why": "4 件目は上限を超える"},
    ])));
    let rules = rules();
    let draft = fixture
        .cli()
        .draft_proposals(
            &DraftRequest::new(&finding("2026-01-02-0002"), &rules),
            &rules,
        )
        .unwrap();
    assert_eq!(draft.proposals.len(), 3);
    assert_eq!(draft.dropped.len(), 7, "{:?}", draft.dropped);
    // 固定のルールを変える案は捨てず、採るときに理由を求める。
    assert_eq!(draft.proposals[0].op, Op::Rewrite);
    assert!(draft.proposals[0].touches_pinned(&rules));
    assert!(draft.dropped.iter().any(|reason| reason.contains("上限")));
}

#[test]
fn an_empty_list_is_a_valid_answer() {
    let fixture = Fixture::new(&reply(json!([])));
    let rules = rules();
    let draft = fixture
        .cli()
        .draft_proposals(
            &DraftRequest::new(&finding("2026-01-02-0002"), &rules),
            &rules,
        )
        .unwrap();
    assert!(draft.proposals.is_empty());
}

#[test]
fn a_wrong_shape_timeout_or_missing_claude_is_an_error() {
    let rules = rules();
    for body in [
        "printf '%s\\n' '{\"structured_output\":{}}'".to_string(),
        reply(json!("形が違う")),
        "printf '%s\\n' 'example'".to_string(),
    ] {
        let fixture = Fixture::new(&body);
        let request = DraftRequest::new(&finding("2026-01-02-0002"), &rules);
        assert!(
            matches!(
                fixture.cli().draft_proposals(&request, &rules),
                Err(BackendError::NoStructuredOutput)
            ),
            "{body}"
        );
    }
    let slow = Fixture::new("sleep 30");
    let mut request = DraftRequest::new(&finding("2026-01-02-0002"), &rules);
    request.timeout = Duration::from_secs(2);
    assert!(matches!(
        slow.cli().draft_proposals(&request, &rules),
        Err(BackendError::Timeout)
    ));
    let missing = Fixture::new(&reply(json!([])));
    fs::remove_file(missing.tmp.path().join("claude")).unwrap();
    let request = DraftRequest::new(&finding("2026-01-02-0002"), &rules);
    assert!(matches!(
        missing.cli().draft_proposals(&request, &rules),
        Err(BackendError::Io(_))
    ));
}

#[test]
fn draft_all_calls_once_per_finding_keeps_order_and_isolates_failures() {
    let fixture = Fixture::new(&reply(
        json!([{"op": "add", "rule": good_rule(), "why": "新しい"}]),
    ));
    let rules = rules();
    let findings: Vec<Finding> = (1..=5)
        .map(|n| finding(&format!("2026-01-02-000{n}")))
        .collect();
    let results = draft_all(&fixture.cli(), &rules, &findings, &CancelHandle::default());
    assert_eq!(fixture.calls(), 5);
    let ids: Vec<_> = results.iter().map(|(id, _)| id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "2026-01-02-0001",
            "2026-01-02-0002",
            "2026-01-02-0003",
            "2026-01-02-0004",
            "2026-01-02-0005"
        ]
    );
    for (id, result) in &results {
        assert_eq!(&result.as_ref().unwrap().proposals[0].from, &[id.clone()]);
    }

    let broken = Fixture::new("exit 3");
    let results = draft_all(
        &broken.cli(),
        &rules,
        &findings[..2],
        &CancelHandle::default(),
    );
    assert!(results.iter().all(|(_, result)| result.is_err()));
}

#[test]
fn cancelling_the_parent_handle_stops_every_running_call() {
    let fixture = Fixture::new("sleep 30");
    let rules = rules();
    let findings: Vec<Finding> = (1..=4)
        .map(|n| finding(&format!("2026-01-02-000{n}")))
        .collect();
    let cancel = CancelHandle::default();
    let stopper = cancel.clone();
    let started = std::time::Instant::now();
    let results = std::thread::scope(|scope| {
        scope.spawn(move || {
            std::thread::sleep(Duration::from_millis(1500));
            stopper.cancel();
        });
        draft_all(&fixture.cli(), &rules, &findings, &cancel)
    });
    assert!(started.elapsed() < Duration::from_secs(20));
    // 取り消したあとの塊は始めない(3 件 + 1 件のうち、最初の 3 件だけが結果になる)。
    assert_eq!(results.len(), 3);
    assert!(
        results
            .iter()
            .all(|(_, result)| matches!(result, Err(BackendError::Cancelled)))
    );
}

#[test]
fn a_proposal_that_cannot_fit_the_budget_is_dropped_when_drafting() {
    let fixture = Fixture::new(&reply(json!([
        {"op": "add", "rule": good_rule(), "why": "上限を超える"},
        {"op": "addExample", "targets": ["R01"],
         "example": {"bad": "上記のとおり", "good": "PR #41 のとおり"}, "why": "入る"},
    ])));
    let mut rules = rules();
    rules.budget.max_rules = 2;
    let draft = fixture
        .cli()
        .draft_proposals(
            &DraftRequest::new(&finding("2026-01-02-0002"), &rules),
            &rules,
        )
        .unwrap();
    assert_eq!(draft.proposals.len(), 1);
    assert_eq!(draft.proposals[0].op, Op::AddExample);
    assert!(draft.dropped[0].contains("maxRules"), "{:?}", draft.dropped);
}
