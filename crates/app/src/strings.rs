use ja_readability_core::finding::{Source, Status};

pub const TITLE: &str = "指摘の一覧";
pub const ALL: &str = "すべて";
pub const STATUS: &str = "状態";
pub const PROJECT: &str = "プロジェクト";
pub const TAGS: &str = "タグ";
pub const UNKNOWN_PROJECT: &str = "名前のないプロジェクト";
pub const LOADING: &str = "指摘を読み込み中";
pub const EMPTY: &str = "まだ指摘がありません。Claude Code で /jr と打つと、ここに届きます。";
pub const NO_MATCH: &str = "絞り込みに合う指摘がありません。";
pub const NO_TEXT: &str = "本文なし";
pub const RESET: &str = "絞り込みを解除";
pub const WATCHING: &str = "受け箱を監視中";
pub const POLLING: &str = "受け箱を2秒おきに確認中";
pub const RECEIVED: &str = "新しい指摘を受けた";
pub const INBOX_FAILED: &str = "受け箱を読み込めません";
pub const FINDINGS_FAILED: &str = "指摘の一覧を読み込めません";
pub const OPEN_WINDOW: &str = "指摘の一覧を開けません";
pub const NO_RELOAD: &str = "読み込み前";
pub const OPEN_FINDING_FAILED: &str = "指摘を開けません";
pub const BACK_TO_LIST: &str = "一覧へ戻る";
pub const OPEN_CHECKS: &str = "ルール検査";
pub const CHECKS_TITLE: &str = "検査の結果";
pub const CHECKS_RERUN: &str = "流し直す";
pub const CHECKS_RUNNING: &str = "検査中…";
pub const CHECKS_RULE: &str =
    "良い例は、どのルールにも引っかからない。悪い例は、自分のルールに引っかかる。";
pub const CHECKS_EMPTY: &str = "ルールがありません。jr rules init --from <ファイル> で作れます。";
pub const CHECKS_FAILED: &str = "検査の結果を作れませんでした";
pub const CHECKS_UNAVAILABLE: &str = "検査できず";
pub const CHECKS_UNSUPPORTED: &str = "未対応";
pub const CHECKS_WARNINGS: &str = "未対応/検査できず";
pub const CHECKS_BUILTIN: &str = "機械";
pub const CHECKS_TEXTLINT: &str = "textlint";
pub const CHECKS_LLM: &str = "LLM";
pub const CHECKS_COL_RULE: &str = "ルール";
pub const CHECKS_COL_JUDGE: &str = "判定";
pub const CHECKS_COL_BAD: &str = "自分の悪い例";
pub const CHECKS_COL_GOOD: &str = "自分の良い例";
pub const CHECKS_COL_FINDINGS: &str = "指摘の悪い例を当てた";
pub const CHECKS_COL_FALSE_POSITIVES: &str = "良い例を誤って当てた";
pub const CHECKS_COL_ACCURACY: &str = "精度";
pub const CHECKS_HIT: &str = "○ 当たった";
pub const CHECKS_MISSED: &str = "× 当たらない";
pub const CHECKS_CLEAN: &str = "○ 無事";
pub const CHECKS_FALSE_POSITIVE: &str = "× 引っかかった";
pub const CHECKS_NO_FAILURES: &str = "落ちた例はありません";
pub const CHECKS_NO_HIT: &str = "悪い例を検出できませんでした";
pub const CHECKS_FIX: &str = "例やルールを見直してください。";

pub fn checks_failed(count: usize) -> String {
    format!("落ちた {count}")
}
pub fn checks_examples(count: usize) -> String {
    format!("例 {count}")
}
pub fn checks_unavailable(count: usize) -> String {
    format!("未対応/検査できず {count}")
}
pub fn checks_at(at: &str) -> String {
    format!("実行 {at}")
}
pub fn checks_skipped(count: usize) -> String {
    format!("試験から外した指摘の例 {count} 件")
}
pub fn checks_details(rule: &str) -> String {
    format!("{rule} の詳細")
}
pub fn checks_example(rule: &str, good: bool, finding: Option<(&str, &str)>) -> String {
    let kind = if good { "良い例" } else { "悪い例" };
    match finding {
        Some((finding, comment)) => format!("指摘の{kind}（{finding} / {comment}）"),
        None => format!("{rule} の{kind}"),
    }
}
pub fn checks_detector(rule: &str, check: &str) -> String {
    format!("{rule} の検査（{check}）")
}
pub fn checks_hit(start: usize, end: usize, message: &str) -> String {
    format!("{start}..{end} バイト　{message}")
}
pub const COMMENTS: &str = "コメント";
pub const COMMENT_BODY: &str = "コメントの本文";
pub const COMMENT_PLACEHOLDER: &str = "わかりにくい点や、補ってほしいことを書く";
pub const SEND_COMMENT: &str = "送る";
pub const SAVE_COMMENT: &str = "保存する";
pub const CANCEL: &str = "やめる";
pub const EDIT: &str = "編集";
pub const DELETE: &str = "消す";
pub const CONFIRM_DELETE: &str = "コメントを消す";
pub const DELETE_PROMPT: &str = "コメントを消しますか？";
pub const SELECT_RANGE: &str = "本文の範囲を選ぶとコメントを書けます";
pub const RANGE_MISSING: &str = "範囲が見つからない";
pub const COMMENT_AUTHOR: &str = "あなた";
pub const ANSWER_AUTHOR: &str = "Claude";
pub const REQUEST_REWRITE: &str = "直し案を作る";
pub const REWRITE_CONDITION: &str = "直し案の作成にはコメントが 1 つ以上必要です";
pub const PAST_ROUND_READ_ONLY: &str = "過去の版にはコメントできません";
pub const REWRITING: &str = "直し案を作っています…";
pub const STOP_REWRITE: &str = "中止";
pub const RESET_REWRITE: &str = "下書きに戻す";
pub const FORCE_RESET_REWRITE: &str = "強制的に下書きに戻す";
pub const CONFIRM_RESET_REWRITE: &str =
    "別のアプリが作成中の可能性があります。下書きに戻しますか？";
pub const DISCARD_COMMENT_DRAFT: &str = "下書きを捨てる";
pub const OPEN_COMMENT_DRAFT: &str = "下書きの版を開く";
pub const OPEN_LATEST_ROUND: &str = "最新の版を開く";
pub const RESOLVE_OTHER_DRAFT: &str = "先に書きかけのコメントを確認してください";
pub const RETRY_REWRITE: &str = "もう一度";
pub const REWRITE_FAILED: &str = "直し案を作れませんでした";
pub const REWRITE_SAVE_FAILED: &str = "直し案の作成状態を保存できません";
pub const REWRITE_INTERRUPTED: &str = "アプリを閉じたため中断した";
pub const COMMENT_CHANGED: &str = "直し案を頼んだあとに変わったコメント";
pub const COMMENTS_CHANGED: &str = "直し案を頼んだあとに変わったコメントがあります";
pub const NO_CONVERSATION: &str = "元の会話を分岐せずに作ったため、情報を補えないことがあります";

pub fn rewrite_elapsed(seconds: u64) -> String {
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

pub fn rewrite_failed_at(at: &str) -> String {
    format!("停止 {at}")
}

pub fn comments_deleted_after_request(count: usize) -> String {
    format!("依頼後に削除されたコメント {count} 件")
}

pub fn comment_draft_in_round(n: u32) -> String {
    format!("版 {n} に下書きがあります。元の版で編集を続けるか、下書きを捨ててください")
}

pub fn comment_draft_range_missing(n: u32) -> String {
    format!("下書きは版 {n} にあります。最新の版で範囲を選び直すか、下書きを捨ててください")
}
pub const BACK_WITHOUT_SAVING: &str = "もう一度「一覧へ戻る」を押すと保存せずに戻ります";
pub const CLOSE_WITHOUT_SAVING: &str = "もう一度窓を閉じると保存せずに終了します";
pub const NO_SAVE_TIME: &str = "保存時刻 —";
pub const SAVE_FAILED: &str = "コメントを保存できません";
pub const COMMENT_NUMBER_FULL: &str = "コメントの連番を割り当てられません";
pub const CONFIRM: &str = "確定する";
pub const CONFIRM_TITLE: &str = "指摘の確定";
pub const DISCARD_TITLE: &str = "指摘の破棄";
pub const PREVIEW_CONFIRMED: &str = "confirmed";
pub const PREVIEW_DISCARDED: &str = "discarded";
pub const CONFIRMED_TITLE: &str = "確定した指摘";
pub const DISCARD_FINDING: &str = "捨てる";
pub const CONFIRM_DISCARD_FINDING: &str = "指摘を捨てる";
pub const DISCARD_FINDING_PROMPT: &str = "指摘を破棄しますか？";
pub const CONFIRM_SAVE_FAILED: &str = "指摘の状態を保存できません";
pub const CONFIRM_CHANGED: &str = "指摘の状態か最後の版が変わりました。指摘を開き直してください";
pub const CONFIRM_COMMENT_DRAFT: &str =
    "書きかけのコメントがあります。送るか捨ててから確定してください";
pub const DISCARD_FINDING_WITH_COMMENT_DRAFT: &str =
    "書きかけのコメントがあります。送るか捨ててから指摘を破棄してください";
pub const DISCARD_SAVED_COMMENT_DRAFT: &str = "コメントの下書きを破棄する";
pub const DISCARD_SAVED_COMMENT_DRAFT_PROMPT: &str = "コメントの下書きを破棄しますか？";
pub const CONFIRM_TAGS_FAILED: &str = "タグの設定を読み込めません";
pub const CONFIRM_TAGS_HINT: &str =
    "タグを追加するには設定ファイルの [tags] extra に書いてください";
pub const SUGGESTING_TAGS: &str = "Claude がタグの案を作っています…待たずに選んでも構いません。";
pub const SUGGESTED_TAGS: &str = "Claude の案を選んだ状態にしました。足す・外すで直してください。";
pub const SUGGESTED_NOTHING: &str =
    "Claude は当てはまるタグを挙げませんでした。手で選んでください。";
pub const SUGGEST_FAILED: &str = "タグの案を作れませんでした。手で選んでください。";
pub const SUGGESTED_MARK: &str = "案";
pub fn suggested_tag(tag: &str) -> String {
    format!("{tag}（Claude の案）")
}
pub const INITIAL_TAGS: [&str; 7] = [
    "指示語",
    "主語省略",
    "英語混在",
    "体言止め",
    "長文",
    "構成",
    "その他",
];
pub const CONFIRM_NOTE: &str = "ひとこと（任意）";
pub const NOTE_PLACEHOLDER: &str = "指摘から得た気づきなど";
pub const CONFIRM_PREVIEW: &str = "保存される形";
pub const CONFIRMED_PREVIEW: &str = "保存された内容";
pub const CONFIRM_UNKNOWN_HINT: &str = "要確認の箇所が残っていても確定できます。";
pub const CONFIRMED_UNKNOWN_HINT: &str = "本文に要確認の箇所が残っています。";
pub const EMPTY_FIELD: &str = "—";

pub fn final_round(n: u32) -> String {
    format!("最後の版（版 {n}）")
}

pub fn back_to_round(n: u32) -> String {
    format!("版 {n} に戻る")
}

pub fn unknowns(count: usize) -> String {
    format!("要確認 {count}")
}

pub fn preview_rounds(round_count: usize, comment_count: usize) -> String {
    format!("{}（{}）", rounds(round_count), comments(comment_count))
}
#[cfg(feature = "capture")]
pub const SAMPLE: &str = "受け箱 · 見本";

pub fn status(status: Status) -> &'static str {
    match status {
        Status::Draft => "下書き",
        Status::Generating => "直し案を待つ",
        Status::Failed => "失敗",
        Status::Confirmed => "確定",
        Status::Discarded => "破棄",
    }
}

pub fn source(source: Source) -> &'static str {
    match source {
        Source::ClaudeCode => "Claude Code",
        Source::Orca => "Orca",
        Source::Chat => "チャット",
        Source::Other => "その他",
    }
}

pub fn count(visible: usize, total: usize) -> String {
    format!("{visible} / {total} 件")
}

pub fn comments(count: usize) -> String {
    format!("コメント {count} 件")
}

pub fn rounds(count: usize) -> String {
    format!("{count} 版")
}

pub fn reloaded(at: &str) -> String {
    format!("最終読み込み {at}")
}

pub fn unreadable(count: usize) -> String {
    format!("読めない指摘 {count} 件")
}

pub fn finding_id(id: &str) -> String {
    format!("#{id}")
}

pub fn round(n: u32) -> String {
    format!("版 {n}")
}

pub fn saved(at: &str) -> String {
    format!("保存 {at}")
}

pub fn numbered_quote(number: usize, quote: &str) -> String {
    format!("{number} · {quote}")
}

pub const OPEN_IMPORT: &str = "ルールの取り込み";
pub const IMPORT_TITLE: &str = "ルールの取り込み";
pub const IMPORT_SELECT_HEADING: &str = "取り込む指摘(確定したもの)";
pub const IMPORT_SELECT_ALL: &str = "すべて選ぶ";
pub const IMPORT_SELECT_NONE: &str = "選びを外す";
pub const IMPORT_NO_FINDINGS: &str =
    "取り込める確定した指摘がありません(確定しても、ルールにまだ入っていない指摘だけが出ます)。";
pub const IMPORT_NO_RULES: &str =
    "rules.json がありません。先に `jr rules init` で作ってください。";
pub const IMPORT_START: &str = "案を作る";
pub const IMPORT_RUNNING: &str = "案を作っています…";
pub const IMPORT_RUNNING_REFINE: &str = "整えています…";
pub const IMPORT_FAILED: &str = "案を作れませんでした";
pub const IMPORT_PROPOSALS_HEADING: &str = "整える段の提案";
pub const IMPORT_NO_PROPOSALS: &str = "案はありませんでした。";
pub const IMPORT_PINNED: &str = "固定のルールを変える";
pub const IMPORT_PINNED_NOTE: &str =
    "固定のルールを変える案です。採るには理由が要ります。理由は rules/changes.jsonl に残ります。";
pub const IMPORT_REASON_LABEL: &str = "固定のルールを変える理由";
pub const IMPORT_REASON_PLACEHOLDER: &str = "なぜこの固定のルールを変えるか";
pub const IMPORT_ADOPT: &str = "採る";
pub const IMPORT_REMOVE_NOTE: &str = "落とす案は、既定では採りません。";
pub const IMPORT_APPROVE: &str = "差分を承認して書き出す";
pub const IMPORT_REDO: &str = "案を作り直す";
pub const IMPORT_JUDGE: &str = "LLM のルールも検査して整え直す";
pub const IMPORT_DIFF_HEADING: &str = "書き出しの差分";
pub const IMPORT_DIFF_EMPTY: &str = "書き出しで書き換えるファイルはありません。";
pub const IMPORT_NOTHING_PICKED: &str = "採る案がありません。";
pub const IMPORT_BLOCKED: &str = "いまの選びでは書き出せません";
pub const IMPORT_CONFLICTS: &str = "ぶつかり";
pub const IMPORT_NOTES: &str = "経過";
pub const IMPORT_DONE: &str = "書き出しました";
pub const IMPORT_PARTIAL: &str = "rules.json は更新しましたが、記録か書き出しが終わっていません";
pub const IMPORT_COMMIT_FAILED: &str = "書き出せませんでした";
pub const IMPORT_STALE: &str =
    "承認した差分と、書き出す差分が変わりました。画面を開き直してください。";
pub const IMPORT_EXPORT_AGAIN: &str = "書き出しだけ、`jr rules export` でやり直してください。";
pub const IMPORT_PLAN_WARNINGS: &str = "書き出しの警告";
pub const IMPORT_NOT_JUDGED: &str = "LLM のルールのぶつかりは、まだ見ていません。";

pub fn import_selected(chosen: usize, total: usize) -> String {
    format!("確定 {total} 件のうち {chosen} 件を選んだ")
}

pub fn import_calls(count: usize) -> String {
    format!("claude を {count} 回呼びます")
}

pub fn import_proposals(count: usize) -> String {
    format!("{heading}({count})", heading = IMPORT_PROPOSALS_HEADING)
}

pub fn import_counts(adopted: usize, rejected: usize) -> String {
    format!("提案:採る {adopted} · 採らない {rejected}")
}

pub fn import_version(from: u32, to: u32) -> String {
    format!("ルールの取り込み:版 {from} → 版 {to}")
}

pub fn import_rules_usage(rules: usize, max_rules: usize) -> String {
    format!("ルールの数 {rules} / {max_rules}")
}

pub fn import_chars_usage(chars: usize, max_chars: usize) -> String {
    format!("長さ {chars} / {max_chars} 字")
}

pub fn import_from(ids: &[String]) -> String {
    format!(
        "指摘 {}",
        ids.iter()
            .map(|id| format!("#{id}"))
            .collect::<Vec<_>>()
            .join("・")
    )
}

pub fn import_needs(needs: &[usize]) -> String {
    format!(
        "前提の案 {}",
        needs
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join("・")
    )
}

pub fn import_basis(basis: &[String]) -> String {
    format!("頼るルール {}", basis.join("・"))
}

pub fn import_check(label: &str) -> String {
    format!("検査:{label}")
}

pub fn import_conflict(example_of: &str, rule: &str, check: &str, text: &str) -> String {
    format!("{example_of} の良い例「{text}」が {rule}({check})に引っかかる")
}

pub fn import_failed_finding(id: &str, reason: &str) -> String {
    format!("指摘 #{id}: 案を作れなかった({reason})")
}

pub fn import_dropped(id: &str, reason: &str) -> String {
    format!("指摘 #{id}: 当てられない案を捨てた({reason})")
}

pub fn import_empty_finding(id: &str) -> String {
    format!("指摘 #{id}: 案なし")
}

pub fn import_other_failures(count: usize) -> String {
    format!("ぶつかり以外の例の試験の不一致 {count} 件(ルール検査で確かめます)")
}

pub fn import_missing_reason(numbers: &[usize]) -> String {
    format!(
        "案 {} は固定のルールを変えます。理由を書いてください。",
        numbers
            .iter()
            .map(usize::to_string)
            .collect::<Vec<_>>()
            .join("・")
    )
}

pub fn import_done(from: u32, to: u32) -> String {
    format!(
        "rules.json を版 {from} → {to} にして、ja-readability.md と CLAUDE.md を書き出しました。"
    )
}

pub fn import_backup(path: &str) -> String {
    format!("バックアップ: {path}")
}

pub fn import_stale(id: &str) -> String {
    format!("指摘 #{id}: 取り込み済みか確定でなくなったので外した")
}
