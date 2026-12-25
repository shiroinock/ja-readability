use ja_readability_core::finding::{
    Comment, Finding, Project, Quote, Range, Round, Source, Status,
};

pub fn finding(id: &str, status: Status, source: Source, project: &str, body: &str) -> Finding {
    let mut finding = Finding::new_draft(
        id.into(),
        source,
        Project {
            name: project.into(),
            cwd: None,
            branch: None,
            extra: Default::default(),
        },
        None,
        body.into(),
    );
    finding.status = status;
    finding
}

pub fn findings() -> Vec<Finding> {
    use Source::*;
    use Status::*;

    let samples = [
        (
            Draft,
            ClaudeCode,
            "example-app",
            "parseDate に日付の検査を足しました。\n空の入力はエラーとして返します。",
            &["指示語", "指示語"][..],
        ),
        (
            Generating,
            Orca,
            "example-app",
            "formatDate の出力をそろえました。\n月と日は常に二桁にします。",
            &["用語"],
        ),
        (
            Failed,
            Chat,
            "example-app",
            "readCalendar の戻り値を配列にしました。\n呼び出し側は日付を順番に処理できます。",
            &["構成"],
        ),
        (
            Confirmed,
            ClaudeCode,
            "example-app",
            "isLeapYear の判定を共通化しました。\n2000 年と 2100 年を試験に加えました。",
            &["指示語", "構成"],
        ),
        (
            Draft,
            Other,
            "example-calendar",
            "formatWeek の引数に週番号を渡します。\n週の初日は月曜日です。",
            &["主語"],
        ),
        (
            Generating,
            ClaudeCode,
            "example-app",
            "localDate が参照するタイムゾーンを明記しました。",
            &["用語"],
        ),
        (
            Failed,
            Orca,
            "example-calendar",
            "buildMonth の試験で月末の表示を確かめました。",
            &["主語"],
        ),
        (
            Confirmed,
            Chat,
            "example-app",
            "parseDate の入力形式を説明しました。\n例では 2026-01-01 を使います。\n年・月・日の間にハイフンを入れます。",
            &["指示語"],
        ),
    ];
    samples
        .into_iter()
        .enumerate()
        .map(|(index, (status, source, project, body, tags))| {
            let id = format!("2026-01-01-{:04}", index + 1);
            let mut finding = finding(&id, status, source, project, body);
            finding.tags = tags.iter().map(|tag| (*tag).into()).collect();
            if matches!(status, Generating | Confirmed) {
                finding.rounds[0].comments.push(Comment {
                    id: "c1".into(),
                    range: Range {
                        start: 0,
                        end: body.find(' ').unwrap_or(body.len()),
                    },
                    quote: Quote {
                        exact: body.split(' ').next().unwrap_or_default().into(),
                        prefix: String::new(),
                        suffix: String::new(),
                    },
                    body: "入力と出力の例を書いてください。".into(),
                    created_at: "2026-01-01T10:30:00+09:00".into(),
                    extra: Default::default(),
                });
            }
            if status == Confirmed {
                finding.rounds.push(Round {
                    n: 2,
                    text: body.into(),
                    comments: Vec::new(),
                    generated: None,
                    extra: Default::default(),
                });
            }
            finding
        })
        .collect()
}

#[cfg(any(feature = "capture", test))]
pub fn annotation() -> Finding {
    use ja_readability_core::finding::{Answer, AnswerStatus, Generated};

    let report = "# parseDate の修正\n\n日付の検査を追加しました。\n\n\
        - 空の入力は検査で弾きます。\n\
        - 正しくない日付はエラーとして返します。\n\n\
        ```text\nparseDate(\"2026-02-30\") → InvalidDate\n```\n\n\
        前の処理はそのままです。";
    let mut finding = finding(
        "2026-01-01-0042",
        Status::Draft,
        Source::ClaudeCode,
        "example-app",
        report,
    );
    finding.rounds[0].comments = [
        (
            "検査で弾きます",
            "空の入力を渡すと、戻り値はどうなりますか？",
        ),
        ("正しくない日付", "入力の形式が違う場合も同じエラーですか？"),
        (
            "前の処理",
            "変更前から引き継いだ処理の名前を書いてください。",
        ),
    ]
    .into_iter()
    .enumerate()
    .map(|(index, (exact, body))| {
        let start = report.find(exact).unwrap();
        let range = Range {
            start,
            end: start + exact.len(),
        };
        Comment {
            id: format!("c{}", index + 1),
            quote: crate::annotate::quote(report, &range).unwrap(),
            range,
            body: body.into(),
            created_at: format!("2026-01-01T10:0{}:00+09:00", index + 1),
            extra: Default::default(),
        }
    })
    .collect();
    finding.rounds.push(Round {
        n: 2,
        text: report.replace("検査で弾きます", "`EmptyInput` エラーとして返します"),
        comments: Vec::new(),
        generated: Some(Generated {
            at: "2026-01-01T10:04:00+09:00".into(),
            backend: "example".into(),
            model: None,
            fork: None,
            answers: vec![Answer {
                comment: "c1".into(),
                status: AnswerStatus::Filled,
                reply: "空の入力を渡したときの戻り値に `EmptyInput` を明記しました。".into(),
            }],
            unknowns: Vec::new(),
            cost_usd: None,
            extra: Default::default(),
        }),
        extra: Default::default(),
    });
    finding
}

#[cfg(feature = "capture")]
pub fn rewrite(failed: bool) -> Finding {
    use ja_readability_core::backend::BackendError;
    use ja_readability_core::rewrite::mark_failed;

    let mut finding = annotation();
    let previous = finding.rounds[0].comments[1..].to_vec();
    let latest = finding.rounds.last_mut().unwrap();
    for (index, mut comment) in previous.into_iter().enumerate() {
        let start = latest.text.find(&comment.quote.exact).unwrap();
        comment.id = format!("c{}", index + 4);
        comment.range = Range {
            start,
            end: start + comment.quote.exact.len(),
        };
        comment.quote = crate::annotate::quote(&latest.text, &comment.range).unwrap();
        comment.created_at = format!("2026-01-01T10:0{}:00+09:00", index + 5);
        latest.comments.push(comment);
    }
    if failed {
        let mut failed = mark_failed(&finding, &BackendError::Timeout);
        failed.extra.get_mut("rewriteError").unwrap()["at"] = "2026-01-01T10:12:00+09:00".into();
        failed
    } else {
        finding.status = Status::Generating;
        finding
    }
}

#[cfg(any(feature = "capture", test))]
pub fn confirmation() -> Finding {
    let mut finding = annotation();
    let latest = finding.rounds.last_mut().unwrap();
    latest.text = latest.text.replace(
        "前の処理はそのままです。",
        "引き継いだ処理は 〔要確認:変更前の関数名〕 です。",
    );
    finding.tags = vec!["指示語".into(), "構成".into()];
    finding.note =
        Some("戻り値を判断できるよう、本文にエラー名を書く。\n変更前の関数名は要確認。".into());
    finding
}

pub fn checks() -> crate::checks::Report {
    use ja_readability_core::check::{Check, Hit, Outcome};
    use ja_readability_core::matrix::{
        CheckStatus, Example, ExampleSource, Failure, MatrixReport, RuleReport, Tally,
    };
    use ja_readability_core::rules::{Budget, Rule, Rules};
    use serde_json::json;

    let specifications = [
        (
            "矢印の箇条書きを文にする",
            "- 日付 → 予定",
            "予定の日付を入力します。",
            json!({"kind":"builtin","name":"arrow-only-bullet"}),
        ),
        (
            "一文を短くする",
            "予定と場所を入力します。",
            "予定を入力します。",
            json!({"kind":"builtin","name":"sentence-length"}),
        ),
        (
            "読点を適度に使う",
            "日付、時刻、場所、名前、担当を選びます。",
            "日付と時刻を選びます。",
            json!({"kind":"builtin","name":"comma-count"}),
        ),
        (
            "識別子をコードで囲む",
            "parseDate を呼びます。",
            "`parseDate` で Fallback を実行します。",
            json!({"kind":"builtin","name":"english-outside-code"}),
        ),
        (
            "文末の記号をそろえる",
            "日付を保存する",
            "日付を保存します。",
            json!({"kind":"textlint","rule":"ja-technical-writing/ja-no-mixed-period"}),
        ),
        (
            "日付の表記をそろえる",
            "日附を入力します。",
            "日付を入力します。",
            json!({"kind":"textlint","rule":"prh"}),
        ),
        (
            "対象の名前を示す",
            "対象を表示します。",
            "予定の時刻を表示します。",
            json!({"kind":"llm"}),
        ),
        (
            "手順の順番を明記する",
            "保存と確認を行います。",
            "予定を確認してから保存します。",
            json!({"kind":"llm"}),
        ),
    ];
    let rules: Vec<_> = specifications
        .into_iter()
        .enumerate()
        .map(|(index, (title, bad, good, check))| Rule {
            id: format!("R{:02}", index + 1),
            title: title.into(),
            instead: good.into(),
            reason: "読み手が予定の扱いを確かめられます。".into(),
            bad: bad.into(),
            good: good.into(),
            check: Some(check),
            tags: Vec::new(),
            pinned: false,
            from: Vec::new(),
            test_examples: Vec::new(),
            extra: Default::default(),
        })
        .collect();
    let mut examples: Vec<_> = rules
        .iter()
        .flat_map(|rule| {
            [(false, &rule.bad), (true, &rule.good)].map(|(good, text)| Example {
                rule_id: rule.id.clone(),
                good,
                text: text.clone(),
                finding: None,
            })
        })
        .collect();
    for (good, text) in [
        (false, "formatDate で日付を表示します。"),
        (true, "`formatDate` で日付を表示します。"),
    ] {
        examples.push(Example {
            rule_id: "R04".into(),
            good,
            text: text.into(),
            finding: Some(ExampleSource {
                finding_id: "2026-01-01-0042".into(),
                comment_id: "c1".into(),
            }),
        });
    }
    let start = examples[7].text.find("Fallback").unwrap();
    let hit = Hit {
        start,
        end: start + "Fallback".len(),
        message: "コードの外に英単語「Fallback」があります".into(),
    };
    let failures = vec![
        Failure {
            example: 7,
            rule_id: "R04".into(),
            check: "english-outside-code".into(),
            hits: vec![hit.clone()],
        },
        Failure {
            example: 2,
            rule_id: "R02".into(),
            check: "sentence-length".into(),
            hits: vec![],
        },
    ];
    let rows = rules
        .iter()
        .enumerate()
        .map(|(index, rule)| {
            let (status, reason) = match index {
                5 => (
                    CheckStatus::Unavailable,
                    Some("textlint が辞書 example.yml を読めません".to_owned()),
                ),
                6 | 7 => (
                    CheckStatus::Unsupported,
                    Some("LLM の判定は未対応です".to_owned()),
                ),
                _ => (CheckStatus::Checked, None),
            };
            let own_hit = index != 1;
            let checked = status == CheckStatus::Checked;
            let outcomes = examples
                .iter()
                .enumerate()
                .map(|(example, item)| {
                    if let Some(reason) = &reason {
                        Outcome::Skipped(reason.clone())
                    } else if index == 3 && example == 7 {
                        Outcome::Hits(vec![hit.clone()])
                    } else if !item.good && item.rule_id == rule.id && own_hit {
                        Outcome::Hits(vec![Hit {
                            start: 0,
                            end: item.text.len(),
                            message: "ルールに当てはまる例です".into(),
                        }])
                    } else {
                        Outcome::Hits(Vec::new())
                    }
                })
                .collect();
            let finding = usize::from(index == 3);
            RuleReport {
                rule_id: rule.id.clone(),
                check: Check::parse(rule.check.as_ref()).name().map(str::to_owned),
                status,
                reason,
                outcomes,
                own_bad_hit: checked.then_some(own_hit),
                own_good_clean: Some(index != 3),
                finding_bad: Tally {
                    hits: finding,
                    total: finding,
                },
                finding_good_false_positives: 0,
                accuracy: Tally {
                    hits: usize::from(checked && own_hit) + finding,
                    total: usize::from(checked) + finding,
                },
            }
        })
        .collect();
    crate::checks::Report {
        rules: Rules {
            version: 1,
            budget: Budget {
                max_rules: 20,
                max_chars: 6000,
                extra: Default::default(),
            },
            rules,
            extra: Default::default(),
        },
        matrix: MatrixReport {
            examples,
            rules: rows,
            failures,
            skipped_finding_examples: 1,
        },
    }
}

#[cfg(test)]
pub fn temporary_dirs(root: &std::path::Path) -> ja_readability_core::dirs::Dirs {
    ja_readability_core::dirs::Dirs {
        data: root.join("data"),
        config: root.join("config"),
        state: root.join("state"),
        cache: root.join("cache"),
    }
}

/// 画面 05 の見本が使う、作り物の作業場所(rules.json・書き出し済みのファイル・案)。
#[cfg(any(feature = "capture", test))]
pub struct ImportWorkspace {
    pub dirs: ja_readability_core::dirs::Dirs,
    pub claude_dir: std::path::PathBuf,
    pub rules: ja_readability_core::rules::Rules,
    pub set: ja_readability_core::import::ProposalSet,
}

#[cfg(any(feature = "capture", test))]
pub fn import_workspace() -> ImportWorkspace {
    use ja_readability_core::dirs::Dirs;
    use ja_readability_core::export;
    use ja_readability_core::import::{Op, Proposal, ProposalSet, RuleDraft};
    use ja_readability_core::refine::{Conflict, Refinement, Usage};
    use ja_readability_core::rules::Rules;
    use ja_readability_core::rules::TestExample;
    use serde_json::json;

    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let root = std::env::temp_dir().join(format!(
        "jr-import-example-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst)
    ));
    let _ = std::fs::remove_dir_all(&root);
    let dirs = Dirs {
        data: root.join("data"),
        config: root.join("config"),
        state: root.join("state"),
        cache: root.join("cache"),
    };
    let claude_dir = root.join("claude");
    for dir in [
        &dirs.data,
        &dirs.config,
        &dirs.state,
        &dirs.cache,
        &claude_dir,
    ] {
        std::fs::create_dir_all(dir).expect("見本の作業場所を作れない");
    }
    let rule = |id: &str,
                title: &str,
                instead: &str,
                reason: &str,
                bad: &str,
                good: &str,
                check: serde_json::Value,
                pinned: bool| {
        json!({
            "id": id, "title": title, "instead": instead, "reason": reason,
            "bad": bad, "good": good, "check": check, "pinned": pinned
        })
    };
    let rules: Rules = serde_json::from_value(json!({
        "version": 7,
        "budget": {"maxRules": 20, "maxChars": 6000},
        "rules": [
            rule("R01", "指示語は、指す先を名前で書く", "「これ」「上記」の代わりに、指す物の名前を書く。", "読み手が、指す先を探さずに済む。",
                "この変更で、比べの見出しがずれなくなった。", "`parseDate` の変更で、見出しがずれなくなった。", json!({"kind":"llm"}), false),
            rule("R02", "一文を短くする", "一文は 60 字までに分ける。", "長い文は、主語と述語の対応が追いにくい。",
                "日付を受け取って、空なら失敗にして、そうでなければ解析して、結果を返し、呼び出し側が使えるようにした。", "日付を受け取る。空なら失敗にする。解析した結果を返す。", json!({"kind":"builtin","name":"sentence-length"}), false),
            rule("R03", "定着したカタカナ語は訳さない", "定着した語は、そのまま使う。", "訳すと、かえって探しにくくなる。",
                "コールバックを「呼び戻し関数」と書く。", "コールバックと書く。", json!({"kind":"llm"}), true),
            rule("R04", "箇条書きを体言止めで終わらせない", "体言止めの代わりに、動詞で終える。", "名詞だけでは、した事か、する事かが分からない。",
                "- 日付の検査", "- 日付を検査する。", json!({"kind":"llm"}), false),
            rule("R05", "報告は何・なぜ・確認の順に書く", "最初に何をしたか、次に理由、最後に確認方法を書く。", "読み手が、確かめる所を迷わない。",
                "試験を足した。", "`parseDate` の空入力を失敗にした。理由は呼び出し側の例外を減らすため。`cargo test` で確かめた。", json!({"kind":"llm"}), false),
            rule("R06", "読点を適度に使う", "読点は一文に 3 つまでにする。", "読点が多いと、切れ目が分からなくなる。",
                "日付、時刻、場所、名前、担当を選びます。", "日付と時刻を選びます。", json!({"kind":"builtin","name":"comma-count"}), false),
        ]
    }))
    .expect("見本のルールを読めない");
    // 案のもとの指摘(確定済み)。無いと、書き出しが「反映の記録を付けられない」警告を出す。
    let store = ja_readability_core::finding::Findings::new(&dirs);
    for (id, body) in [
        (
            "2026-01-02-0001",
            "上記の変更は次の PR に入れます。\n- 見出し → 最初から確保",
        ),
        (
            "2026-01-02-0002",
            "コールバックを「呼び戻し関数」と書いた。\n- 日付 → 予定",
        ),
    ] {
        let finding = finding(
            id,
            ja_readability_core::finding::Status::Confirmed,
            ja_readability_core::finding::Source::Chat,
            "example-app",
            body,
        );
        store.save(&finding).expect("見本の指摘を置けない");
    }
    rules
        .replace(&dirs, chrono::Local::now())
        .expect("見本の rules.json を置けない");
    let plan = export::plan_with_default(&rules, &claude_dir, &dirs, None, Some(&claude_dir))
        .expect("見本の書き出しを計画できない");
    export::apply(&plan, chrono::Local::now()).expect("見本を書き出せない");

    let draft =
        |title: &str, instead: &str, reason: &str, bad: &str, good: &str, check: &str| RuleDraft {
            title: title.into(),
            instead: instead.into(),
            reason: reason.into(),
            bad: bad.into(),
            good: good.into(),
            check: check.into(),
        };
    let proposal = |op: Op,
                    targets: &[&str],
                    rule: Option<RuleDraft>,
                    example: Option<TestExample>,
                    why: &str,
                    from: &[&str],
                    tags: &[&str]| Proposal {
        op,
        targets: targets.iter().map(|id| (*id).into()).collect(),
        rule,
        example,
        why: why.into(),
        from: from.iter().map(|id| (*id).into()).collect(),
        tags: tags.iter().map(|tag| (*tag).into()).collect(),
        id: None,
        needs: Vec::new(),
        basis: Vec::new(),
        refine: false,
    };
    let proposals = vec![
        proposal(
            Op::Add,
            &[],
            Some(draft(
                "矢印だけの箇条書きにしない",
                "「A → B」の代わりに、「A を B にした」と関係を動詞で書く。",
                "矢印だけでは、置き換えたのか、変換したのかが分からない。",
                "- 見出し → 最初から確保",
                "- 見出しの段は、最初から高さを確保するようにした。",
                "arrow-only-bullet",
            )),
            None,
            "確定した指摘で、矢印だけの箇条書きが 2 件読みにくいと指摘された。",
            &["2026-01-02-0001", "2026-01-02-0002"],
            &["構成"],
        ),
        proposal(
            Op::AddExample,
            &["R01"],
            None,
            Some(TestExample {
                bad: "上記の変更は次の PR に入れます。".into(),
                good: "`parseDate` の変更は次の PR に入れます。".into(),
            }),
            "同じ指示語でも「上記」は、既存の悪い例にない形なので、試験の例に足す。",
            &["2026-01-02-0001"],
            &["指示語"],
        ),
        proposal(
            Op::Rewrite,
            &["R03"],
            Some(draft(
                "定着したカタカナ語は訳さない",
                "ドキュメントや画面に出ている語は、そのまま使う。",
                "訳すと、読み手が画面や資料の語と結び付けにくくなる。",
                "コールバックを「呼び戻し関数」と書く。",
                "コールバックと書く。",
                "llm",
            )),
            None,
            "「定着した」の基準が曖昧なので、画面や資料に出ている語、と言い換える。",
            &["2026-01-02-0002"],
            &["用語"],
        ),
        proposal(
            Op::Remove,
            &["R05"],
            None,
            None,
            "直近 30 件の指摘で 0 件。ただし残すことを勧める。",
            &["2026-01-02-0002"],
            &[],
        ),
    ];
    let set = ProposalSet {
        version: ja_readability_core::import::SET_VERSION,
        base_rules_version: rules.version,
        created_at: "2026-01-02T10:00:00+09:00".into(),
        proposals,
        refined: Some(Refinement {
            warnings: Vec::new(),
            conflicts: vec![Conflict {
                rule: "R06".into(),
                example_of: "R07".into(),
                text: "- 日付、時刻、場所、名前、担当を選ぶ。".into(),
                check: "comma-count".into(),
                hits: Vec::new(),
            }],
            other_failures: 0,
            usage: Usage {
                rules: 7,
                max_rules: 20,
                chars: 1800,
                max_chars: 6000,
            },
            judged: false,
            notes: Vec::new(),
        }),
    };
    ImportWorkspace {
        dirs,
        claude_dir,
        rules,
        set,
    }
}
