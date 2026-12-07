//! ja-readability の gpui に依らない層。
//!
//! - `dirs`: XDG の置き場
//! - `config`: `config.toml`
//! - `finding`: 指摘 1 件の形と保存
//! - `transcript`: Claude Code の transcript の読み方
//! - `inbox`: 受け箱
//! - `send`: 応答を指摘として保存し、受け箱に置く(`jr send` の本体)

pub mod config;
pub mod dirs;
pub mod finding;
pub mod inbox;
pub mod project;
pub mod send;
pub mod transcript;

pub(crate) mod fsutil;
