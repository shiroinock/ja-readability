//! ja-readability の gpui に依らない層。
//!
//! - `dirs`: XDG の置き場
//! - `config`: `config.toml`
//! - `finding`: 指摘 1 件の形と保存
//! - `transcript`: Claude Code の transcript の読み方
//! - `inbox`: 受け箱
//! - `send`: 応答を指摘として保存し、受け箱に置く(`jr send` の本体)
//! - `rewrite`: 指摘のコメントから直し案を頼み、新しい版にする
//! - `backend`・`claude_cli`: 直し案の入出力と Claude Code の呼び出し
//! - `tags`: 確定のときのタグの案
//! - `import`: 確定した指摘からのルールの案と、採った案の当て方
//! - `refine`: 案を当てたルール全体を整える段(形・ぶつかり・まとめる・言い換える)
//! - `judge`: 機械で判定できないルールの LLM の判定

pub mod backend;
pub mod check;
pub mod claude_cli;
pub mod config;
pub mod dirs;
pub mod export;
pub mod finding;
pub mod import;
pub mod inbox;
pub mod judge;
pub mod matrix;
pub mod proc;
pub mod project;
pub mod refine;
pub mod rewrite;
pub mod rules;
pub mod send;
pub mod tags;
pub mod transcript;

mod checks;
pub(crate) mod fsutil;
mod prompt;
mod textlint;
