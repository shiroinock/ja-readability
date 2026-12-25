//! 本物の claude で、案を作る呼び出しを確かめる(手で流す。CI では流さない)。
//!
//! ```sh
//! JR_REAL_CLAUDE_IMPORT=1 cargo test -p ja-readability-core --test import_real \
//!   -- --ignored --nocapture --test-threads 1
//! ```
//!
//! 例はすべて作り物。案の内容は決まった答えが無いので、形(当てられる案か)と、
//! project・local の hook が動かないことだけを確かめ、案は人が読めるように出す。
use std::fs;

use ja_readability_core::claude_cli::ClaudeCli;
use ja_readability_core::dirs::Dirs;
use ja_readability_core::finding::{
    Comment, Extra, Finding, Project, Quote, Range, Source, Status,
};
use ja_readability_core::import::{DraftRequest, apply};
use ja_readability_core::rules::Rules;
use serde_json::json;

fn rules() -> Rules {
    serde_json::from_value(json!({
        "version": 1,
        "budget": {"maxRules": 10, "maxChars": 6000},
        "rules": [
            {"id": "R01", "title": "指示語は、指す先を名前で書く",
             "instead": "「これ」「上記」の代わりに、指す物の名前を書く。",
             "reason": "名前が無いと、読み手は指す先を探し直すことになる。",
             "bad": "上記を直した。", "good": "parseDate を直した。", "check": {"kind": "llm"}},
            {"id": "R02", "title": "矢印だけの箇条書きにしない",
             "instead": "「A → B」の代わりに「A を B にした」と書く。",
             "reason": "矢印は関係を表さないので、読み手が意味を補うことになる。",
             "bad": "- 見出し → 最初から確保", "good": "- 見出しの段は、最初から高さを確保するようにした。",
             "check": {"kind": "builtin", "name": "arrow-only-bullet"}},
            {"id": "R03", "title": "定着したカタカナ語は訳さない",
             "instead": "シードやトークンのような語は、和語に訳さずカタカナで書く。",
             "reason": "訳すと読み手が別の語と受け取る。",
             "bad": "種の値を決める。", "good": "シードの値を決める。", "pinned": true}
        ]
    }))
    .unwrap()
}

fn finding(id: &str, original: &str, quote: &str, body: &str, revised: &str) -> Finding {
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
        original.into(),
    );
    let start = original.find(quote).unwrap();
    finding.rounds[0].comments.push(Comment {
        id: "c1".into(),
        range: Range {
            start,
            end: start + quote.len(),
        },
        quote: Quote {
            exact: quote.into(),
            prefix: String::new(),
            suffix: String::new(),
        },
        body: body.into(),
        created_at: "2026-01-01T00:00:00+00:00".into(),
        extra: Extra::new(),
    });
    let mut next = finding.rounds[0].clone();
    next.n = 2;
    next.text = revised.into();
    next.comments.clear();
    finding.rounds.push(next);
    finding.status = Status::Confirmed;
    finding.tags = vec!["体言止め".into()];
    finding
}

fn temp_dirs(root: &std::path::Path) -> Dirs {
    let dirs = Dirs {
        data: root.join("data"),
        config: root.join("config"),
        state: root.join("state"),
        cache: root.join("cache"),
    };
    fs::create_dir_all(&dirs.data).unwrap();
    dirs
}

fn enabled() -> bool {
    std::env::var("JR_REAL_CLAUDE_IMPORT").as_deref() == Ok("1")
}

#[test]
#[ignore = "Claude Code の認証が要る。手で流す(JR_REAL_CLAUDE_IMPORT=1)"]
fn real_claude_drafts_applicable_proposals() {
    if !enabled() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let dirs = temp_dirs(temp.path());
    let cli = ClaudeCli::from_dirs(&dirs).unwrap();
    let rules = rules();
    let cases = [
        finding(
            "2026-01-01-0001",
            "- 日付の修正\n- 設定の見直し",
            "- 日付の修正",
            "名詞で終わっていて、何をしたのかわからない",
            "- parseDate が日付を 1 日ずらす不具合を直した。\n- 設定ファイルの port を 8080 に変えた。",
        ),
        finding(
            "2026-01-01-0002",
            "上記の変更は次の PR に入れます。",
            "上記の変更",
            "上記が何を指すのかわからない",
            "parseDate のタイムゾーンの修正は、次の PR に入れます。",
        ),
        finding(
            "2026-01-01-0003",
            "テストが追加されました。",
            "テストが追加されました",
            "誰が追加したのかわからない",
            "私が parseDate のテストを追加しました。",
        ),
    ];
    for case in &cases {
        let draft = cli
            .draft_proposals(&DraftRequest::new(case, &rules), &rules)
            .expect("案を作れる");
        println!(
            "== {} 案 {} 件、捨てた {:?}",
            case.id,
            draft.proposals.len(),
            draft.dropped
        );
        for proposal in &draft.proposals {
            println!("{}", serde_json::to_string(proposal).unwrap());
        }
        let refs: Vec<_> = draft.proposals.iter().collect();
        if !refs.is_empty() {
            apply(&rules, &refs).expect("作った案は当てられる");
        }
    }
}

/// `--setting-sources user` で、project・local の hook が動かないことを確かめる。
#[test]
#[ignore = "Claude Code の認証が要る。手で流す(JR_REAL_CLAUDE_IMPORT=1)"]
fn project_and_local_hooks_do_not_run() {
    if !enabled() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let dirs = temp_dirs(temp.path());
    let marker = temp.path().join("hook-ran");
    let hook = |name: &str| {
        json!([{ "hooks": [{ "type": "command",
            "command": format!("echo {name} >> {}", marker.display()) }] }])
    };
    let settings = json!({"hooks": {
        "SessionStart": hook("session-start"),
        "UserPromptSubmit": hook("prompt-submit"),
        "Stop": hook("stop")
    }});
    let claude_dir = dirs.data.join(".claude");
    fs::create_dir_all(&claude_dir).unwrap();
    for name in ["settings.json", "settings.local.json"] {
        fs::write(claude_dir.join(name), settings.to_string()).unwrap();
    }
    let rules = rules();
    let cli = ClaudeCli::from_dirs(&dirs).unwrap();
    let case = finding(
        "2026-01-01-0002",
        "上記の変更は次の PR に入れます。",
        "上記の変更",
        "上記が何を指すのかわからない",
        "parseDate のタイムゾーンの修正は、次の PR に入れます。",
    );
    cli.draft_proposals(&DraftRequest::new(&case, &rules), &rules)
        .expect("案を作れる");
    assert!(
        !marker.exists(),
        "project または local の hook が動いた: {}",
        fs::read_to_string(&marker).unwrap_or_default()
    );
}

/// 整える段の呼び出しを確かめる: 内容が重なる 2 つのルールと、ぶつかりを渡す。
#[test]
#[ignore = "Claude Code の認証が要る。手で流す(JR_REAL_CLAUDE_IMPORT=1)"]
fn real_claude_refines_and_hooks_do_not_run() {
    use ja_readability_core::import::{Pick, apply_with};
    use ja_readability_core::refine::{Conflict, RefineRequest};
    use std::collections::HashMap;

    if !enabled() {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let dirs = temp_dirs(temp.path());
    let marker = temp.path().join("hook-ran");
    let settings = json!({"hooks": {"UserPromptSubmit": [{ "hooks": [{ "type": "command",
        "command": format!("echo ran >> {}", marker.display()) }] }]}});
    let claude_dir = dirs.data.join(".claude");
    fs::create_dir_all(&claude_dir).unwrap();
    fs::write(claude_dir.join("settings.json"), settings.to_string()).unwrap();

    let mut rules = rules();
    let more: Rules = serde_json::from_value(json!({
        "version": 1, "budget": {"maxRules": 10, "maxChars": 6000},
        "rules": [
            {"id": "R04", "title": "「上記」「これ」を避ける",
             "instead": "「上記」「これ」の代わりに、指す物の名前を書く。",
             "reason": "指す先を探し直す手間を読み手にかけない。",
             "bad": "これを直した。", "good": "parseDate を直した。", "check": {"kind": "llm"}},
            {"id": "R05", "title": "箇条書きの各項目は文にする",
             "instead": "各項目を、単独で読んでも意味が通る文にする。",
             "reason": "名詞だけでは、した事かする事かが分からない。",
             "bad": "- 日付の修正", "good": "- 日付のずれを直した。", "check": {"kind": "llm"}}
        ]
    }))
    .unwrap();
    rules.rules.extend(more.rules);
    let conflicts = vec![Conflict {
        rule: "R03".into(),
        example_of: "R05".into(),
        text: "- シードを決める。".into(),
        check: "english-outside-code".into(),
        hits: Vec::new(),
    }];
    let cli = ClaudeCli::from_dirs(&dirs).unwrap();
    let request = RefineRequest::new(
        &rules,
        &HashMap::from([("R04".to_string(), vec![1])]),
        &conflicts,
        &[],
    );
    let draft = cli
        .refine_proposals(&request, &HashMap::from([("R04".to_string(), vec![1])]))
        .expect("整える案を作れる");
    println!(
        "整える案 {} 件、捨てた {:?}",
        draft.proposals.len(),
        draft.dropped
    );
    for proposal in &draft.proposals {
        println!("{}", serde_json::to_string(proposal).unwrap());
        let pick = Pick {
            proposal,
            pinned_reason: Some("確かめ"),
        };
        apply_with(&rules, &[pick]).expect("整える案は当てられる");
    }
    assert!(
        !marker.exists(),
        "project の hook が動いた: {}",
        fs::read_to_string(&marker).unwrap_or_default()
    );
}
