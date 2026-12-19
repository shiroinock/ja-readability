//! 本物の claude で、LLM の判定の精度を測る(手で流す。CI では流さない)。
//!
//! ```sh
//! JR_REAL_CLAUDE_JUDGE=1 cargo test -p ja-readability-core --test judge_accuracy \
//!   -- --ignored --nocapture --test-threads 1
//! ```
//!
//! 例はすべて作り物。ルールごとに、自分の悪い例(反している)と、すべての良い例
//! (どのルールにも反しない)を判定させ、「まとめて(20 本)」「1 本ずつ」「まとめてをもう 1 回」を比べる。
use std::fs;
use std::path::PathBuf;
use std::thread;

use ja_readability_core::check::Outcome;
use ja_readability_core::claude_cli::ClaudeCli;
use ja_readability_core::dirs::Dirs;
use ja_readability_core::judge::{DEFAULT_BATCH, Judge};
use ja_readability_core::rules::Rules;
use serde_json::json;

const GOODS: [&str; 20] = [
    "parseDate の日付の読み取りを直しました。日付が 1 日ずれていたためです。テストを流して通ることを確かめました。",
    "私が example-app の設定ファイルの port を 8080 に変更しました。変更前の 3000 は別のサービスが使っていたためです。起動して応答を確かめました。",
    "- parseDate が日付を 1 日ずらす不具合を直した。\n- 直した不具合を確かめるテストを足した。",
    "example-app の README に、起動のしかたを 3 行で追加しました。初めて使う人が迷わないようにするためです。手順どおりに起動できることを確かめました。",
    "私が見出しの高さを 40px から 48px に変えました。文字が切れていたためです。画面を開いて、切れていないことを確かめました。",
    "- 私が依存の axios を 1.6 に上げた。\n- 上げたあと、既存のテストがすべて通ることを確かめた。",
    "parseDate が空の文字列を受け取ったときに、例外を投げずに null を返すようにしました。呼び出し側が例外を拾っていなかったためです。空の文字列を渡すテストで確かめました。",
    "私が不要になった古い設定ファイル old.json を削除しました。どこからも読まれていなかったためです。検索して、参照が無いことを確かめました。",
    "example-app のログの出力先を、標準出力から logs/app.log に変えました。実行のたびに画面が流れてしまうためです。実行して、ファイルに書かれることを確かめました。",
    "- 一覧の取得が 3 秒かかっていたので、索引を足して 0.2 秒にした。\n- 索引を足した前後で、結果が同じになることを確かめた。",
    "私が型の定義を DateRange から Period に改めました。名前が実際の中身と合っていなかったためです。型の検査が通ることを確かめました。",
    "ボタンの色を青から緑に変えました。背景色と近くて見分けにくかったためです。画面で、文字が読めることを確かめました。",
    "parseDate の戻り値の型を string から Date に変えました。呼び出し側がすべて Date に変換していたためです。型の検査と既存のテストが通ることを確かめました。",
    "- ログインの失敗が 3 回続いたら、5 分間は受け付けないようにした。\n- 4 回目の試行が拒否されることをテストで確かめた。",
    "私がテストの名前を、何を確かめるかが分かる名前に変えました。失敗したときに原因を探しやすくするためです。名前を変えたあとも、すべて通ることを確かめました。",
    "example-app の起動時に、設定ファイルが無ければ既定の値で動くようにしました。初回の起動で落ちる報告があったためです。設定ファイルを消して起動し、動くことを確かめました。",
    "- 私が日付の書式を ISO 8601 にそろえた。\n- そろえたあとの出力を、既存のテストで確かめた。",
    "私が README の古い手順を削除しました。現在の版では使えない手順だったためです。残りの手順を最初から実行して、動くことを確かめました。",
    "キャッシュの期限を 1 時間から 10 分に短くしました。古い値が長く残って、画面と合わなかったためです。値を変えて、期限どおりに更新されることを確かめました。",
    "parseDate が月の末日を正しく読めるようにしました。2 月 28 日で止まっていたためです。うるう年を含む 3 件の日付で確かめました。",
];

struct Case {
    id: &'static str,
    title: &'static str,
    instead: &'static str,
    reason: &'static str,
    bad: &'static str,
    good: &'static str,
    bads: [&'static str; 4],
}

const CASES: [Case; 5] = [
    Case {
        id: "R01",
        title: "指示語は、指す先を名前で書く",
        instead: "「これ」「それ」「上記」「この変更」の代わりに、指す物の名前(関数名やファイル名)を書く。",
        reason: "読み手は前の会話を全部は覚えていないので、名前が無いと指す先を探し直すことになる。",
        bad: "上記を直したので、これで動きます。",
        good: "parseDate の日付の読み取りを直したので、example-app が起動します。",
        bads: [
            "それを直したので、上記の問題は解消されました。",
            "この変更で、見出しがずれなくなりました。",
            "これは次のリリースで入れます。",
            "上記のとおり、設定ファイルを書き換えました。",
        ],
    },
    Case {
        id: "R02",
        title: "主語と目的語を省かない",
        instead: "「直しました」だけで終わらせず、何をどう直したかを書く。",
        reason: "何を直したかが書かれていないと、読み手は差分を開いて確かめるしかなくなる。",
        bad: "修正しました。",
        good: "parseDate のタイムゾーンの扱いを修正しました。",
        bads: [
            "修正しました。",
            "確認しました。問題ありません。",
            "対応済みです。",
            "更新しました。",
        ],
    },
    Case {
        id: "R03",
        title: "箇条書きを体言止めだけで終わらせない",
        instead: "各項目を、単独で読んでも意味が通る文にする。",
        reason: "名詞だけでは、した事か、する事か、ある事かが分からない。",
        bad: "- 日付の修正\n- テストの追加",
        good: "- parseDate が日付を 1 日ずらす不具合を直した。\n- 直した不具合を確かめるテストを足した。",
        bads: [
            "- 日付の修正\n- 設定の見直し",
            "- エラー処理の追加\n- ログの整理\n- 速度の改善",
            "- 見出しの段 → 最初から確保\n- 余白 → 12px",
            "- 依存の更新\n- 型の修正",
        ],
    },
    Case {
        id: "R04",
        title: "報告は、何を・なぜ・確認の順に書く",
        instead: "最後の報告は、変えたこと、理由、確かめたことの順に書く。",
        reason: "読み手が最初に知りたいのは結果で、確かめた内容は最後にあれば足りる。",
        bad: "テストを流したら通りました。parseDate を直しました。理由は日付がずれたからです。",
        good: "parseDate を直しました。日付が 1 日ずれていたためです。テストを流して通ることを確かめました。",
        bads: [
            "テストはすべて通りました。実は日付がずれていたので、parseDate を直しました。",
            "確認として、example-app を起動して画面を見ました。変更点は parseDate の修正で、理由はタイムゾーンです。",
            "画面で確かめました。そのうえで、見出しの高さを直しました。なぜなら、見出しがずれていたからです。",
            "ビルドが通りました。parseDate の読み取りを直しました。日付が 1 日ずれていたからです。",
        ],
    },
    Case {
        id: "R05",
        title: "受け身で、したことの主をぼかさない",
        instead: "「〜されました」の代わりに、誰が(何が)したかを書く。",
        reason: "誰がしたかが無いと、読み手は自分がすることか、すでに済んだことかを判断できない。",
        bad: "設定が変更されました。",
        good: "私が設定ファイルの port を 8080 に変更しました。",
        bads: [
            "設定が変更されました。",
            "不要なファイルが削除されました。",
            "テストが追加されました。",
            "依存が更新され、問題が解消されました。",
        ],
    },
];

fn rules() -> Rules {
    serde_json::from_value(json!({
        "version": 1,
        "budget": {"maxRules": 5, "maxChars": 4000},
        "rules": CASES.iter().map(|case| json!({
            "id": case.id, "title": case.title, "instead": case.instead,
            "reason": case.reason, "bad": case.bad, "good": case.good,
            "check": {"kind": "llm"}
        })).collect::<Vec<_>>()
    }))
    .unwrap()
}

/// ルールごとに、(本文, 反している正解) の並び。
fn labeled(case: &Case) -> Vec<(String, bool)> {
    case.bads
        .iter()
        .map(|text| ((*text).to_owned(), true))
        .chain(GOODS.iter().map(|text| ((*text).to_owned(), false)))
        .collect()
}

/// 5 つのルールを並列に判定し、ルールごとの判定(違反か)を返す。
fn run(dirs: &Dirs, batch: usize) -> Vec<Vec<bool>> {
    let rules = rules();
    thread::scope(|scope| {
        let handles: Vec<_> = CASES
            .iter()
            .map(|case| {
                let rules = &rules;
                scope.spawn(move || {
                    let cli = ClaudeCli::from_dirs(dirs).expect("claude を起動できない");
                    let mut judge = Judge::new(cli, None).unwrap().batch(batch);
                    let texts: Vec<String> =
                        labeled(case).into_iter().map(|(text, _)| text).collect();
                    judge.prepare(rules, &vec![(case.id.to_owned(), texts.clone())]);
                    let rule = rules.rules.iter().find(|rule| rule.id == case.id).unwrap();
                    texts
                        .iter()
                        .map(|text| match judge.outcome(rule, text) {
                            Outcome::Hits(hits) => !hits.is_empty(),
                            other => panic!("判定できなかった: {other:?}"),
                        })
                        .collect()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect()
    })
}

fn report(label: &str, verdicts: &[Vec<bool>]) {
    let (mut found, mut bads, mut false_hits, mut goods) = (0, 0, 0, 0);
    for (case, verdict) in CASES.iter().zip(verdicts) {
        for ((_, expected), got) in labeled(case).iter().zip(verdict) {
            if *expected {
                bads += 1;
                found += usize::from(*got);
            } else {
                goods += 1;
                false_hits += usize::from(*got);
            }
        }
    }
    println!(
        "{label}: 悪い例を当てた {found}/{bads}、良い例の誤検出 {false_hits}/{goods}、正解率 {:.1}%",
        100.0 * (found + goods - false_hits) as f64 / (bads + goods) as f64
    );
}

fn agreement(a: &[Vec<bool>], b: &[Vec<bool>]) -> f64 {
    let (mut same, mut all) = (0, 0);
    for (x, y) in a.iter().zip(b) {
        for (x, y) in x.iter().zip(y) {
            all += 1;
            same += usize::from(x == y);
        }
    }
    100.0 * same as f64 / all as f64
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

#[test]
#[ignore = "Claude Code の認証が要る。手で流す(JR_REAL_CLAUDE_JUDGE=1)"]
fn judge_accuracy_batched_versus_one_by_one() {
    if std::env::var("JR_REAL_CLAUDE_JUDGE").as_deref() != Ok("1") {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let dirs = temp_dirs(temp.path());
    let batched = run(&dirs, DEFAULT_BATCH);
    let batched_again = run(&dirs, DEFAULT_BATCH);
    let single = run(&dirs, 1);
    report("まとめて(20 本)", &batched);
    report("まとめて(2 回目)", &batched_again);
    report("1 本ずつ", &single);
    println!(
        "一致率: まとめて同士 {:.1}%、まとめてと 1 本ずつ {:.1}%",
        agreement(&batched, &batched_again),
        agreement(&batched, &single)
    );
    for (case, (b, s)) in CASES.iter().zip(batched.iter().zip(&single)) {
        for ((text, expected), (b, s)) in labeled(case).iter().zip(b.iter().zip(s)) {
            if b != expected || s != expected {
                println!(
                    "{} 正解 {expected} まとめて {b} 1本ずつ {s}: {}",
                    case.id,
                    text.escape_debug()
                );
            }
        }
    }
}

/// `--setting-sources user` で、project・local の hook が動かないことを確かめる。
#[test]
#[ignore = "Claude Code の認証が要る。手で流す(JR_REAL_CLAUDE_JUDGE=1)"]
fn project_and_local_hooks_do_not_run() {
    if std::env::var("JR_REAL_CLAUDE_JUDGE").as_deref() != Ok("1") {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let dirs = temp_dirs(temp.path());
    let marker: PathBuf = temp.path().join("hook-ran");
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
    let mut judge = Judge::new(cli, None).unwrap();
    judge.prepare(
        &rules,
        &vec![("R01".into(), vec!["上記を直しました。".into()])],
    );
    let outcome = judge.outcome(&rules.rules[0], "上記を直しました。");
    assert!(matches!(outcome, Outcome::Hits(_)), "{outcome:?}");
    assert!(
        !marker.exists(),
        "project または local の hook が動いた: {}",
        fs::read_to_string(&marker).unwrap_or_default()
    );
}
