//! XDG の置き場(設計書 4.1)。
//!
//! 作りは hunk-review の `crates/core/src/config.rs` の `Dirs` と同じ(相対の XDG の値は、
//! XDG の決めどおり無視する)。
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

const NAME: &str = "ja-readability";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Dirs {
    /// `$XDG_DATA_HOME/ja-readability`(指摘・ルール・会話の写し・受け箱)。
    pub data: PathBuf,
    /// `$XDG_CONFIG_HOME/ja-readability`(`config.toml`)。
    pub config: PathBuf,
    /// `$XDG_STATE_HOME/ja-readability`(ログ・ロック)。
    pub state: PathBuf,
    /// `$XDG_CACHE_HOME/ja-readability`(LLM の判定の控え)。
    pub cache: PathBuf,
}

impl Dirs {
    pub fn from_env() -> Result<Self> {
        Self::from_vars(|name| std::env::var_os(name).map(PathBuf::from))
    }

    pub fn from_vars(var: impl Fn(&str) -> Option<PathBuf>) -> Result<Self> {
        let home = var("HOME").filter(|h| h.is_absolute());
        let place = |name: &str, fallback: &str| -> Result<PathBuf> {
            match var(name).filter(|p| p.is_absolute()) {
                Some(p) => Ok(p.join(NAME)),
                None => match &home {
                    Some(h) => Ok(h.join(fallback).join(NAME)),
                    None => bail!("{name} も HOME も絶対パスで読めない"),
                },
            }
        };
        Ok(Self {
            data: place("XDG_DATA_HOME", ".local/share")?,
            config: place("XDG_CONFIG_HOME", ".config")?,
            state: place("XDG_STATE_HOME", ".local/state")?,
            cache: place("XDG_CACHE_HOME", ".cache")?,
        })
    }

    pub fn config_file(&self) -> PathBuf {
        self.config.join("config.toml")
    }

    /// 指摘 1 件 = 1 ファイル。年のフォルダに分ける。
    pub fn findings(&self) -> PathBuf {
        self.data.join("findings")
    }

    /// 送ったときに写した transcript。
    pub fn transcripts(&self) -> PathBuf {
        self.data.join("transcripts")
    }

    pub fn inbox(&self) -> PathBuf {
        self.data.join("inbox")
    }

    pub fn rules(&self) -> PathBuf {
        self.data.join("rules")
    }

    pub fn rules_file(&self) -> PathBuf {
        self.rules().join("rules.json")
    }

    pub fn backups(&self) -> PathBuf {
        self.data.join("backups")
    }

    /// データのフォルダからの相対パス(指摘の JSON に書く形)を、絶対パスにする。
    pub fn resolve(&self, relative: &str) -> PathBuf {
        self.data.join(Path::new(relative))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<PathBuf> {
        let pairs: Vec<(String, String)> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |name| {
            pairs
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| PathBuf::from(v))
        }
    }

    #[test]
    fn xdg_values_win() {
        let d = Dirs::from_vars(vars(&[
            ("HOME", "/home/u"),
            ("XDG_DATA_HOME", "/x/data"),
            ("XDG_CONFIG_HOME", "/x/config"),
            ("XDG_STATE_HOME", "/x/state"),
            ("XDG_CACHE_HOME", "/x/cache"),
        ]))
        .unwrap();
        assert_eq!(d.data, PathBuf::from("/x/data/ja-readability"));
        assert_eq!(
            d.config_file(),
            PathBuf::from("/x/config/ja-readability/config.toml")
        );
        assert_eq!(d.state, PathBuf::from("/x/state/ja-readability"));
        assert_eq!(d.cache, PathBuf::from("/x/cache/ja-readability"));
    }

    #[test]
    fn falls_back_to_home_and_ignores_relative_xdg() {
        let d =
            Dirs::from_vars(vars(&[("HOME", "/home/u"), ("XDG_DATA_HOME", "relative")])).unwrap();
        assert_eq!(d.data, PathBuf::from("/home/u/.local/share/ja-readability"));
        assert_eq!(d.config, PathBuf::from("/home/u/.config/ja-readability"));
    }

    #[test]
    fn no_home_is_an_error() {
        assert!(Dirs::from_vars(vars(&[])).is_err());
    }
}
