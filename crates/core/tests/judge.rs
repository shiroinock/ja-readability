use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use ja_readability_core::check::{Hit, Outcome};
use ja_readability_core::claude_cli::ClaudeCli;
use ja_readability_core::dirs::Dirs;
use ja_readability_core::judge::Judge;
use ja_readability_core::proc::Runner;
use ja_readability_core::rules::Rules;
use serde_json::{Value, json};

struct Fixture {
    tmp: tempfile::TempDir,
    dirs: Dirs,
}

impl Fixture {
    /// 偽の claude。`body` は標準出力に答えを出すシェル。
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

    fn judge(&self) -> Judge {
        Judge::new(self.cli(), Some(self.dirs.cache.join("judgements.json"))).unwrap()
    }

    fn calls(&self) -> usize {
        fs::read_to_string(self.tmp.path().join("calls"))
            .map(|calls| calls.lines().count())
            .unwrap_or(0)
    }

    fn args(&self) -> Vec<String> {
        fs::read_to_string(self.tmp.path().join("args"))
            .unwrap()
            .split_terminator('\0')
            .map(str::to_owned)
            .collect()
    }
}

fn rules() -> Rules {
    serde_json::from_value(json!({
        "version": 1,
        "budget": {"maxRules": 5, "maxChars": 2000},
        "rules": [{
            "id": "R01",
            "title": "指示語は、指す先を名前で書く",
            "instead": "「これ」「上記」の代わりに、指す物の名前を書く。",
            "reason": "名前が無いと、読み手は指す先を探し直すことになる。",
            "bad": "上記を直した。",
            "good": "parseDate を直した。",
            "check": {"kind": "llm"}
        }]
    }))
    .unwrap()
}

fn texts() -> Vec<String> {
    [
        "上記を直した。",
        "parseDate を直した。",
        "これは次で入れる。",
    ]
    .map(String::from)
    .into()
}

fn inputs() -> Vec<(String, Vec<String>)> {
    vec![("R01".into(), texts())]
}

fn reply(results: Value) -> String {
    format!(
        "printf '%s\\n' '{}'",
        json!({ "structured_output": { "results": results } })
    )
}

fn answer() -> String {
    reply(json!([
        {"id": 1, "violated": true, "quotes": ["上記"], "reason": "指す先が無い"},
        {"id": 2, "violated": false, "quotes": [], "reason": "名前がある"},
        {"id": 3, "violated": true, "quotes": ["これ"], "reason": "指す先が無い"},
    ]))
}

#[test]
fn judges_a_batch_with_one_fresh_toolless_call_and_remembers_the_answers() {
    let fixture = Fixture::new(&answer());
    let rules = rules();
    let mut judge = fixture.judge();
    let plan = judge.plan(&rules, &inputs());
    assert_eq!((plan.calls, plan.pending, plan.cached), (1, 3, 0));
    judge.prepare(&rules, &inputs());
    assert_eq!(fixture.calls(), 1);

    let rule = &rules.rules[0];
    assert_eq!(
        judge.outcome(rule, "上記を直した。"),
        Outcome::Hits(vec![Hit {
            start: 0,
            end: "上記".len(),
            message: "指す先が無い".into()
        }])
    );
    assert_eq!(
        judge.outcome(rule, "parseDate を直した。"),
        Outcome::Hits(vec![])
    );

    let args = fixture.args();
    assert_eq!(
        &args[..3],
        ["-p", "--no-session-persistence", "--output-format"]
    );
    for flag in [
        "--strict-mcp-config",
        "--tools",
        "--setting-sources",
        "user",
    ] {
        assert!(args.iter().any(|arg| arg == flag), "{flag}");
    }
    let prompt = fs::read_to_string(fixture.tmp.path().join("prompt")).unwrap();
    assert!(prompt.contains("<text id=\"3\">\nこれは次で入れる。\n</text>"));

    // 控えがあれば聞き直さない。別の Judge(別の実行)でも同じ。
    let mut again = fixture.judge();
    assert_eq!(again.plan(&rules, &inputs()).calls, 0);
    again.prepare(&rules, &inputs());
    assert_eq!(fixture.calls(), 1);
    assert_eq!(
        again.outcome(rule, "これは次で入れる。"),
        judge.outcome(rule, "これは次で入れる。")
    );

    // ルールの中身が変われば、控えは使わない。
    let mut changed = rules.clone();
    changed.rules[0].instead.push('!');
    assert_eq!(again.plan(&changed, &inputs()).calls, 1);
}

#[test]
fn splits_into_batches() {
    let fixture = Fixture::new(&answer());
    let rules = rules();
    let mut judge = Judge::new(fixture.cli(), None).unwrap().batch(2);
    assert_eq!(judge.plan(&rules, &inputs()).calls, 2);
    judge.prepare(&rules, &inputs());
    assert_eq!(fixture.calls(), 2);
}

#[test]
fn a_quote_missing_from_the_text_marks_the_whole_text() {
    let fixture = Fixture::new(&reply(json!([
        {"id": 1, "violated": true, "quotes": ["存在しない"], "reason": "例"},
        {"id": 2, "violated": false, "quotes": [], "reason": "例"},
        {"id": 3, "violated": false, "quotes": [], "reason": "例"},
    ])));
    let rules = rules();
    let mut judge = fixture.judge();
    judge.prepare(&rules, &inputs());
    let Outcome::Hits(hits) = judge.outcome(&rules.rules[0], "上記を直した。") else {
        panic!()
    };
    assert_eq!((hits[0].start, hits[0].end), (0, "上記を直した。".len()));
}

#[test]
fn failures_become_unavailable_and_are_not_remembered() {
    for body in [
        "printf '%s\\n' '{\"structured_output\":{}}'".to_string(),
        reply(json!([])),
        reply(json!("形が違う")),
        "printf '%s\\n' 'example'".to_string(),
        "exit 3".to_string(),
    ] {
        let fixture = Fixture::new(&body);
        let rules = rules();
        let mut judge = fixture.judge();
        judge.prepare(&rules, &inputs());
        for text in texts() {
            assert!(
                matches!(
                    judge.outcome(&rules.rules[0], &text),
                    Outcome::Unavailable(_)
                ),
                "{body}"
            );
        }
        assert!(!fixture.dirs.cache.join("judgements.json").exists());
    }
}

#[test]
fn a_timeout_a_missing_claude_and_an_unrun_judge_are_unavailable() {
    let slow = Fixture::new("sleep 30");
    let rules = rules();
    let mut judge = slow.judge().timeout(Duration::from_millis(100));
    judge.prepare(&rules, &inputs());
    assert_eq!(
        judge.outcome(&rules.rules[0], "上記を直した。"),
        Outcome::Unavailable("LLM の判定が時間切れになった".into())
    );

    let missing = Fixture::new(&answer());
    fs::remove_file(missing.tmp.path().join("claude")).unwrap();
    let mut judge = missing.judge().batch(1);
    judge.prepare(&rules, &inputs());
    assert!(matches!(
        judge.outcome(&rules.rules[0], "上記を直した。"),
        Outcome::Unavailable(reason) if reason.contains("claude を実行できない")
    ));

    let idle = Fixture::new(&answer());
    assert!(matches!(
        idle.judge().outcome(&rules.rules[0], "上記を直した。"),
        Outcome::Unavailable(_)
    ));
    assert_eq!(idle.calls(), 0);
}

#[test]
fn a_partial_answer_remembers_only_the_answered_texts() {
    let fixture = Fixture::new(&reply(json!([
        {"id": 2, "violated": false, "quotes": [], "reason": "例"},
    ])));
    let rules = rules();
    let mut judge = fixture.judge();
    judge.prepare(&rules, &inputs());
    assert_eq!(
        judge.outcome(&rules.rules[0], "parseDate を直した。"),
        Outcome::Hits(vec![])
    );
    assert!(matches!(
        judge.outcome(&rules.rules[0], "上記を直した。"),
        Outcome::Unavailable(_)
    ));
    assert_eq!(fixture.judge().plan(&rules, &inputs()).pending, 2);
}

#[test]
fn a_cache_over_the_limit_keeps_this_runs_answers_in_memory_and_on_disk() {
    let fixture = Fixture::new(&answer());
    let junk: serde_json::Map<String, Value> = (0..20_001)
        .map(|index| {
            (
                format!("junk-{index}"),
                json!({"violated": false, "quotes": [], "reason": "古い控え"}),
            )
        })
        .collect();
    fs::create_dir_all(&fixture.dirs.cache).unwrap();
    let path = fixture.dirs.cache.join("judgements.json");
    fs::write(&path, json!({"version": 1, "entries": junk}).to_string()).unwrap();

    let rules = rules();
    let mut judge = fixture.judge();
    judge.prepare(&rules, &inputs());
    assert!(matches!(
        judge.outcome(&rules.rules[0], "上記を直した。"),
        Outcome::Hits(hits) if !hits.is_empty()
    ));
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["entries"].as_object().unwrap().len(), 3);
}

#[test]
fn an_answer_missing_fields_or_repeating_an_id_does_not_become_a_verdict() {
    let fixture = Fixture::new(&reply(json!([
        {"id": 1, "violated": true},
        {"id": 2, "violated": false, "quotes": [], "reason": "例"},
        {"id": 2, "violated": true, "quotes": [], "reason": "食い違う"},
        {"id": 3, "violated": false, "quotes": [], "reason": "例"},
    ])));
    let rules = rules();
    let mut judge = fixture.judge();
    judge.prepare(&rules, &inputs());
    let rule = &rules.rules[0];
    assert!(matches!(
        judge.outcome(rule, "上記を直した。"),
        Outcome::Unavailable(_)
    ));
    assert!(matches!(
        judge.outcome(rule, "parseDate を直した。"),
        Outcome::Unavailable(_)
    ));
    assert_eq!(
        judge.outcome(rule, "これは次で入れる。"),
        Outcome::Hits(vec![])
    );
    assert_eq!(fixture.judge().plan(&rules, &inputs()).pending, 2);
}

#[test]
fn the_batch_never_exceeds_the_limit() {
    let fixture = Fixture::new(&answer());
    let rules = rules();
    let many: Vec<String> = (0..21).map(|index| format!("本文 {index}")).collect();
    let inputs = vec![("R01".to_string(), many)];
    let judge = Judge::new(fixture.cli(), None).unwrap().batch(100);
    assert_eq!(judge.plan(&rules, &inputs).calls, 2);
}

#[test]
fn an_over_limit_cache_still_answers_from_cached_entries_and_merges_with_another_run() {
    let fixture = Fixture::new(&answer());
    let rules = rules();
    let rule = &rules.rules[0];
    // 先に 1 本だけ控えを作る。
    let mut first = fixture.judge();
    first.prepare(&rules, &vec![("R01".into(), vec!["上記を直した。".into()])]);
    // 控えを上限の超えに膨らませ、別の実行が書いた分も混ざっている状態にする。
    let path = fixture.dirs.cache.join("judgements.json");
    let mut saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for index in 0..20_001 {
        saved["entries"][format!("junk-{index}")] =
            json!({"violated": false, "quotes": [], "reason": "古い"});
    }
    fs::write(&path, saved.to_string()).unwrap();
    let mut second = fixture.judge();
    second.prepare(&rules, &inputs());
    // 控えにあった本文も、新しく聞いた本文も、結果が出る。
    for text in texts() {
        assert!(
            matches!(second.outcome(rule, &text), Outcome::Hits(_)),
            "{text}"
        );
    }
    let saved: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(saved["entries"].as_object().unwrap().len(), 3);

    // 別の実行が書いた分を、あとから保存した実行が消さない。
    let other = fixture.judge();
    let mut late = fixture.judge();
    let mut early = fixture.judge();
    early.prepare(&rules, &vec![("R01".into(), vec!["別の本文。".into()])]);
    late.prepare(
        &rules,
        &vec![("R01".into(), vec!["さらに別の本文。".into()])],
    );
    drop(other);
    let merged = fixture.judge();
    assert_eq!(
        merged
            .plan(
                &rules,
                &vec![(
                    "R01".into(),
                    vec!["別の本文。".into(), "さらに別の本文。".into()]
                )]
            )
            .pending,
        0
    );
}

#[test]
fn two_timeouts_in_a_row_stop_the_remaining_calls() {
    let fixture = Fixture::new("sleep 30");
    let rules = rules();
    let many: Vec<String> = (0..3).map(|index| format!("本文 {index}")).collect();
    let mut judge = Judge::new(fixture.cli(), None)
        .unwrap()
        .batch(1)
        .timeout(Duration::from_millis(800));
    judge.prepare(&rules, &vec![("R01".to_string(), many.clone())]);
    assert_eq!(fixture.calls(), 2);
    assert!(matches!(
        judge.outcome(&rules.rules[0], &many[2]),
        Outcome::Unavailable(reason) if reason.contains("時間切れ")
    ));
}
