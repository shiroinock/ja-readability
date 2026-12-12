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
