use std::collections::HashMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use ja_readability_core::backend::BackendError;
use ja_readability_core::claude_cli::ClaudeCli;
use ja_readability_core::dirs::Dirs;
use ja_readability_core::import::Op;
use ja_readability_core::proc::Runner;
use ja_readability_core::refine::RefineRequest;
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
}

fn rules() -> Rules {
    serde_json::from_value(json!({
        "version": 3,
        "budget": {"maxRules": 6, "maxChars": 4000},
        "rules": [
            {"id": "R01", "title": "指示語は名前で書く", "instead": "指す物の名前を書く。",
             "reason": "指す先を探し直さずに済む。", "bad": "上記を直した。", "good": "parseDate を直した。"},
            {"id": "R02", "title": "上記・これを避ける", "instead": "指す物の名前を書く。",
             "reason": "指す先が分からなくなる。", "bad": "これを直した。", "good": "parseDate を直した。"},
            {"id": "R03", "title": "カタカナ語は訳さない", "instead": "定着した語はカタカナで書く。",
             "reason": "訳すと読み手が戸惑う。", "bad": "種を決める。", "good": "シードを決める。",
             "pinned": true}
        ]
    }))
    .unwrap()
}

fn rule_draft() -> Value {
    json!({
        "title": "指示語は、指す先を名前で書く", "instead": "「これ」「上記」の代わりに、指す物の名前を書く。",
        "reason": "名前が無いと、読み手は指す先を探し直すことになる。",
        "bad": "上記を直した。", "good": "parseDate を直した。", "check": "llm"
    })
}

fn reply(proposals: Value) -> String {
    format!(
        "printf '%s\\n' '{}'",
        json!({ "structured_output": { "proposals": proposals } })
    )
}

fn request(rules: &Rules) -> RefineRequest {
    RefineRequest::new(
        rules,
        &HashMap::from([("R02".to_string(), vec![1])]),
        &[],
        &[],
    )
}

#[test]
fn refines_with_a_fresh_toolless_call_and_records_the_needed_proposals() {
    let fixture = Fixture::new(&reply(json!([
        {"op": "merge", "targets": ["R01", "R02"], "rule": rule_draft(), "why": "同じ内容"}
    ])));
    let rules = rules();
    let changed = HashMap::from([("R02".to_string(), vec![2, 3])]);
    let request = RefineRequest::new(&rules, &changed, &[], &["R01.instead が長い".into()]);
    let draft = fixture.cli().refine_proposals(&request, &changed).unwrap();
    assert_eq!(draft.proposals.len(), 1);
    assert_eq!(draft.proposals[0].op, Op::Merge);
    assert_eq!(draft.proposals[0].needs, [2, 3]);

    let args: Vec<String> = fixture
        .read("args")
        .split_terminator('\0')
        .map(str::to_owned)
        .collect();
    for flag in [
        "--strict-mcp-config",
        "--tools",
        "--setting-sources",
        "user",
        "--no-session-persistence",
    ] {
        assert!(args.iter().any(|arg| arg == flag), "{flag}");
    }
    assert!(!args.iter().any(|arg| arg == "--resume"));
    let prompt = fixture.read("prompt");
    assert!(prompt.contains("<rule id=\"R02\" check=\"none\" pinned=\"false\" changed=\"true\""));
    assert!(prompt.contains("<rule id=\"R03\" check=\"none\" pinned=\"true\" changed=\"false\""));
    assert!(prompt.contains("<warning>R01.instead が長い</warning>"));
}

#[test]
fn drops_proposals_that_cannot_be_applied_or_are_not_refinements() {
    let fixture = Fixture::new(&reply(json!([
        {"op": "add", "rule": rule_draft(), "why": "整える段は足さない"},
        {"op": "addExample", "targets": ["R01"], "example": {"bad": "a", "good": "b"}, "why": "例"},
        {"op": "remove", "targets": ["R09"], "why": "対象が無い"},
        {"op": "remove", "targets": ["R02"], "basis": ["R01"], "why": "R01 に含まれる"},
        {"op": "rewrite", "targets": ["R02"], "rule": rule_draft(), "why": "同じ対象で重なる"},
        {"op": "rewrite", "targets": ["R03"], "rule": rule_draft(), "why": "固定は理由つきで採る"},
    ])));
    let rules = rules();
    let draft = fixture
        .cli()
        .refine_proposals(&request(&rules), &HashMap::new())
        .unwrap();
    let ops: Vec<_> = draft
        .proposals
        .iter()
        .map(|p| (p.op, p.targets[0].as_str()))
        .collect();
    assert_eq!(ops, [(Op::Remove, "R02"), (Op::Rewrite, "R03")]);
    assert_eq!(draft.dropped.len(), 4, "{:?}", draft.dropped);
    assert!(
        draft
            .dropped
            .iter()
            .any(|reason| reason.contains("重なっている"))
    );
    assert!(draft.proposals[1].touches_pinned(&rules));
}

#[test]
fn caps_the_number_of_refinement_proposals() {
    // 同じ対象は重なりとして捨てられるので、対象の違う案を作る。
    let mut rules = rules();
    rules.budget.max_rules = 20;
    for n in 4..=10 {
        let mut rule = rules.rules[0].clone();
        rule.id = format!("R{n:02}");
        rules.rules.push(rule);
    }
    let proposals: Vec<Value> = (0..7)
        .map(|n| json!({"op": "remove", "targets": [format!("R{:02}", n + 4)], "basis": ["R01"], "why": "不要"}))
        .collect();
    let fixture = Fixture::new(&reply(json!(proposals)));
    let draft = fixture
        .cli()
        .refine_proposals(&request(&rules), &HashMap::new())
        .unwrap();
    assert_eq!(draft.proposals.len(), 5);
    assert_eq!(draft.dropped.len(), 2);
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
        assert!(
            matches!(
                fixture
                    .cli()
                    .refine_proposals(&request(&rules), &HashMap::new()),
                Err(BackendError::NoStructuredOutput)
            ),
            "{body}"
        );
    }
    let slow = Fixture::new("sleep 30");
    let mut slow_request = request(&rules);
    slow_request.timeout = Duration::from_secs(2);
    assert!(matches!(
        slow.cli().refine_proposals(&slow_request, &HashMap::new()),
        Err(BackendError::Timeout)
    ));
    let missing = Fixture::new(&reply(json!([])));
    fs::remove_file(missing.tmp.path().join("claude")).unwrap();
    assert!(matches!(
        missing
            .cli()
            .refine_proposals(&request(&rules), &HashMap::new()),
        Err(BackendError::Io(_))
    ));
    // 空の一覧は正しい答え。
    let empty = Fixture::new(&reply(json!([])));
    assert!(
        empty
            .cli()
            .refine_proposals(&request(&rules), &HashMap::new())
            .unwrap()
            .proposals
            .is_empty()
    );
}

#[test]
fn refinement_proposals_are_checked_without_the_budget_so_an_over_budget_set_can_shrink() {
    // 上限 3 に対して 5 件。1 件ずつの整理では 4 件で、まだ上限を超える。
    let mut rules = rules();
    rules.budget.max_rules = 3;
    for n in 4..=5 {
        let mut rule = rules.rules[0].clone();
        rule.id = format!("R{n:02}");
        rules.rules.push(rule);
    }
    let fixture = Fixture::new(&reply(json!([
        {"op": "remove", "targets": ["R04"], "basis": ["R01"], "why": "重なる"},
        {"op": "remove", "targets": ["R05"], "basis": ["R01"], "why": "重なる"},
    ])));
    let draft = fixture
        .cli()
        .refine_proposals(&request(&rules), &HashMap::new())
        .unwrap();
    assert_eq!(draft.proposals.len(), 2, "{:?}", draft.dropped);
}

#[test]
fn a_removal_depends_on_the_draft_rule_that_contains_the_removed_one() {
    // 草案の案 1 が作った R04 に含まれるので、R01 を落とす。落とす案は、案 1 にも頼る。
    let mut rules = rules();
    let mut r04 = rules.rules[0].clone();
    r04.id = "R04".into();
    rules.rules.push(r04);
    let fixture = Fixture::new(&reply(json!([
        {"op": "remove", "targets": ["R01"], "basis": ["R04", "R09", "R01"], "why": "R04 に含まれる"},
        {"op": "remove", "targets": ["R02"], "why": "含むルールを名指ししない"},
    ])));
    let changed = HashMap::from([("R04".to_string(), vec![1])]);
    let request = RefineRequest::new(&rules, &changed, &[], &[]);
    let draft = fixture.cli().refine_proposals(&request, &changed).unwrap();
    assert_eq!(draft.proposals.len(), 1, "{:?}", draft.dropped);
    // 実在しないルール(R09)と対象自身(R01)は、頼っているルールに数えない。
    assert_eq!(draft.proposals[0].basis, ["R04"]);
    assert_eq!(draft.proposals[0].needs, [1]);
    assert!(draft.dropped[0].contains("basis"), "{:?}", draft.dropped);
}

#[test]
fn refinements_depend_on_earlier_refinements_and_never_remove_each_others_basis() {
    let mut rules = rules();
    let mut r04 = rules.rules[0].clone();
    r04.id = "R04".into();
    rules.rules.push(r04);
    let fixture = Fixture::new(&reply(json!([
        {"op": "rewrite", "targets": ["R04"], "rule": rule_draft(), "why": "R01 を取り込む"},
        {"op": "remove", "targets": ["R01"], "basis": ["R04", "R04", "R03"], "why": "R04 に含まれる"},
        // 互いに落とし合う案(元の書き方が残らなくなる)は、あとの方を捨てる。
        {"op": "remove", "targets": ["R02"], "basis": ["R01"], "why": "R01 に含まれる"},
        // 前の案が頼っている R03 は、あとの案で変えない。
        {"op": "rewrite", "targets": ["R03"], "basis": [], "rule": rule_draft(), "why": "別"},
    ])));
    let mut request = request(&rules);
    request.base = 3;
    let draft = fixture
        .cli()
        .refine_proposals(&request, &HashMap::new())
        .unwrap();
    assert_eq!(draft.proposals.len(), 2, "{:?}", draft.dropped);
    // 案 4(R04 の言い換え)が、案 5(R01 を落とす。R04 に頼る)の前提になる。同じ頼るルールは 1 つにまとまる。
    assert_eq!(draft.proposals[1].needs, [4]);
    assert_eq!(draft.proposals[1].basis, ["R04", "R03"]);
    assert_eq!(draft.dropped.len(), 2, "{:?}", draft.dropped);
    assert!(
        draft
            .dropped
            .iter()
            .any(|reason| reason.contains("消える") || reason.contains("消す")),
        "{:?}",
        draft.dropped
    );
}
