//! `$XDG_CONFIG_HOME/ja-readability/config.toml`。無ければ既定値。
use std::fs;
use std::io::ErrorKind;

use anyhow::{Context, Result};
use serde::Deserialize;

use crate::dirs::Dirs;

/// 写す transcript の大きさの上限の既定(設計書 5.4。20 MB)。
pub const DEFAULT_MAX_TRANSCRIPT_BYTES: u64 = 20 * 1024 * 1024;

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Config {
    pub transcript: TranscriptConfig,
    pub rewrite: RewriteConfig,
    pub tags: TagsConfig,
    pub checks: ChecksConfig,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct ChecksConfig {
    pub allow: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct TagsConfig {
    #[serde(default)]
    pub extra: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct RewriteConfig {
    pub model: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct TranscriptConfig {
    /// これを超える transcript は写さず、警告を出す。
    pub max_bytes: u64,
}

impl Default for TranscriptConfig {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_TRANSCRIPT_BYTES,
        }
    }
}

impl Config {
    pub fn parse(text: &str) -> Result<Self> {
        toml::from_str(text).context("config.toml を読めない")
    }

    pub fn load(dirs: &Dirs) -> Result<Self> {
        let path = dirs.config_file();
        match fs::read_to_string(&path) {
            Ok(text) => Self::parse(&text).with_context(|| path.display().to_string()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("{} を読めない", path.display())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_is_default() {
        assert_eq!(Config::parse("").unwrap(), Config::default());
    }

    #[test]
    fn overrides_limit() {
        let c = Config::parse("[transcript]\nmax_bytes = 1000\n").unwrap();
        assert_eq!(c.transcript.max_bytes, 1000);
    }

    #[test]
    fn overrides_rewrite_model() {
        let c = Config::parse("[rewrite]\nmodel = 'example-model'\n").unwrap();
        assert_eq!(c.rewrite.model.as_deref(), Some("example-model"));
    }

    #[test]
    fn reads_extra_tags() {
        let c = Config::parse("[tags]\nextra = ['用語', '例']\n").unwrap();
        assert_eq!(c.tags.extra, ["用語", "例"]);
        assert!(Config::parse("[tags]").unwrap().tags.extra.is_empty());
    }

    #[test]
    fn reads_the_check_allow_list() {
        let config = Config::parse("[checks]\nallow = ['API', 'parseDate']").unwrap();
        assert_eq!(config.checks.allow, ["API", "parseDate"]);
        assert!(Config::parse("[checks]").unwrap().checks.allow.is_empty());
    }

    #[test]
    fn broken_toml_is_an_error() {
        assert!(Config::parse("[transcript\n").is_err());
    }
}
