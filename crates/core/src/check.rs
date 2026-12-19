//! ルールに付いた検査の読み込みと実行。
use std::ffi::OsStr;
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::config::ChecksConfig;
use crate::proc::{CancelHandle, Runner};

#[derive(Debug, PartialEq)]
pub enum Check {
    Builtin(Builtin),
    Textlint {
        rule: String,
        options: Map<String, Value>,
    },
    Llm,
    Unchecked(String),
}

#[derive(Debug, PartialEq)]
pub enum Builtin {
    ArrowOnlyBullet,
    SentenceLength {
        max: usize,
    },
    CommaCount {
        max: usize,
    },
    EnglishOutsideCode {
        allow: Vec<String>,
        allow_acronyms: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hit {
    pub start: usize,
    pub end: usize,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", content = "value", rename_all = "camelCase")]
pub enum Outcome {
    Hits(Vec<Hit>),
    Skipped(String),
    Unavailable(String),
}

pub struct Context<'a> {
    pub config: &'a ChecksConfig,
    pub runner: &'a Runner,
    pub rules_dir: &'a Path,
    pub textlint: Option<&'a OsStr>,
    pub timeout: Duration,
    pub cancel: Option<&'a CancelHandle>,
}

pub const TEXTLINT_TIMEOUT: Duration = Duration::from_secs(15);

impl Check {
    pub fn parse(value: Option<&Value>) -> Self {
        let Some(value) = value else {
            return Self::Unchecked("check がありません".into());
        };
        parse(value).unwrap_or_else(|reason| Self::Unchecked(reason.into()))
    }

    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Builtin(Builtin::ArrowOnlyBullet) => Some("arrow-only-bullet"),
            Self::Builtin(Builtin::SentenceLength { .. }) => Some("sentence-length"),
            Self::Builtin(Builtin::CommaCount { .. }) => Some("comma-count"),
            Self::Builtin(Builtin::EnglishOutsideCode { .. }) => Some("english-outside-code"),
            Self::Textlint { rule, .. } => Some(rule),
            Self::Llm => Some("llm"),
            Self::Unchecked(_) => None,
        }
    }
}

fn parse(value: &Value) -> Result<Check, &'static str> {
    let field = |key| {
        value
            .get(key)
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
    };
    let options = match value.get("options") {
        Some(value) => value
            .as_object()
            .cloned()
            .ok_or("check.options がオブジェクトではありません")?,
        None => Map::new(),
    };
    let max = |default| match options.get("max") {
        Some(value) => value
            .as_u64()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or("check.options.max が非負の整数ではありません"),
        None => Ok(default),
    };
    match field("kind") {
        Some("builtin") => Ok(Check::Builtin(match field("name") {
            Some("arrow-only-bullet") => Builtin::ArrowOnlyBullet,
            Some("sentence-length") => Builtin::SentenceLength { max: max(80)? },
            Some("comma-count") => Builtin::CommaCount { max: max(3)? },
            Some("english-outside-code") => {
                let allow = options
                    .get("allow")
                    .map(|value| serde_json::from_value(value.clone()))
                    .transpose()
                    .map_err(|_| "check.options.allow が文字列の配列ではありません")?
                    .unwrap_or_default();
                let allow_acronyms = match options.get("allow_acronyms") {
                    Some(value) => value
                        .as_bool()
                        .ok_or("check.options.allow_acronyms が真偽値ではありません")?,
                    None => false,
                };
                Builtin::EnglishOutsideCode {
                    allow,
                    allow_acronyms,
                }
            }
            _ => return Err("check.name が作り込みの検査器の名前ではありません"),
        })),
        Some("textlint") => Ok(Check::Textlint {
            rule: field("rule")
                .ok_or("check.rule に textlint のルール名がありません")?
                .into(),
            options,
        }),
        Some("llm") => Ok(Check::Llm),
        _ => Err("check.kind を読めません"),
    }
}

pub fn run(check: &Check, text: &str, ctx: &Context<'_>) -> Outcome {
    if ctx.cancel.is_some_and(CancelHandle::is_cancelled) {
        return Outcome::Skipped("検査を中止しました".into());
    }
    match check {
        Check::Builtin(check) => Outcome::Hits(crate::checks::run(check, text, ctx.config)),
        Check::Textlint { rule, options } => crate::textlint::run(rule, options, text, ctx),
        // ルールが要るので、`judge::Judge` を使う呼び出し側が処理する。
        Check::Llm => Outcome::Skipped("LLM の判定を流していません".into()),
        Check::Unchecked(reason) => Outcome::Skipped(reason.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_checks_and_defaults_and_rejects_bad_shapes() {
        assert_eq!(
            Check::parse(Some(&json!({"kind":"builtin","name":"sentence-length"}))),
            Check::Builtin(Builtin::SentenceLength { max: 80 })
        );
        assert_eq!(
            Check::parse(Some(
                &json!({"kind":"builtin","name":"comma-count","options":{"max":0}})
            )),
            Check::Builtin(Builtin::CommaCount { max: 0 })
        );
        assert_eq!(Check::parse(Some(&json!({"kind":"llm"}))), Check::Llm);
        for value in [
            None,
            Some(Value::Null),
            Some(json!({"kind":"textlint"})),
            Some(json!({"kind":"builtin","name":"example-missing"})),
            Some(json!({"kind":"builtin","name":"comma-count","options":{"max":-1}})),
        ] {
            assert!(matches!(Check::parse(value.as_ref()), Check::Unchecked(_)));
        }
    }
}
