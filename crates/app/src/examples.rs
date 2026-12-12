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

#[cfg(test)]
pub fn temporary_dirs(root: &std::path::Path) -> ja_readability_core::dirs::Dirs {
    ja_readability_core::dirs::Dirs {
        data: root.join("data"),
        config: root.join("config"),
        state: root.join("state"),
        cache: root.join("cache"),
    }
}
