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

pub fn open_finding(id: &str) -> String {
    format!("#{id} を開く(まだ無い)")
}
