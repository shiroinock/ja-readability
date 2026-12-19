//! ルールの正本と、正本から書き出す Markdown。
use std::collections::HashSet;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Local};
use serde::{Deserialize, Deserializer, Serialize};

use crate::dirs::Dirs;
use crate::finding::Extra;
use crate::fsutil::{backup, read_optional, write_atomic, write_new_atomic};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rules {
    pub version: u32,
    pub budget: Budget,
    pub rules: Vec<Rule>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Budget {
    pub max_rules: usize,
    pub max_chars: usize,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Rule {
    pub id: String,
    pub title: String,
    pub instead: String,
    pub reason: String,
    pub bad: String,
    pub good: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(
        default,
        deserialize_with = "present_check",
        skip_serializing_if = "Option::is_none"
    )]
    pub check: Option<serde_json::Value>,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default)]
    pub from: Vec<String>,
    /// 例の試験にだけ使う、悪い例と良い例の組(`ja-readability.md` には書かない)。
    #[serde(
        default,
        rename = "testExamples",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub test_examples: Vec<TestExample>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestExample {
    pub bad: String,
    pub good: String,
}

fn present_check<'de, D: Deserializer<'de>>(
    input: D,
) -> Result<Option<serde_json::Value>, D::Error> {
    serde_json::Value::deserialize(input).map(Some)
}

pub(crate) fn sentence_count(text: &str) -> usize {
    let mut brackets = Vec::new();
    let mut count = 0;
    let mut has_text = false;
    for (index, ch) in text.char_indices() {
        let closing = match ch {
            '「' => Some('」'),
            '『' => Some('』'),
            '【' => Some('】'),
            '〔' => Some('〕'),
            '(' => Some(')'),
            '（' => Some('）'),
            _ => None,
        };
        if let Some(closing) = closing {
            brackets.push(closing);
        } else if brackets.last() == Some(&ch) {
            brackets.pop();
        } else if brackets.is_empty()
            && (matches!(ch, '。' | '！' | '？' | '!' | '?')
                || (ch == '.' && english_sentence_end(&text[index + 1..])))
        {
            count += usize::from(has_text);
            has_text = false;
        } else if !ch.is_whitespace() && !matches!(ch, '」' | '』' | '】' | '〕' | ')' | '）')
        {
            has_text = true;
        }
    }
    count + usize::from(has_text)
}

fn english_sentence_end(after: &str) -> bool {
    let trimmed = after.trim_start();
    if trimmed.is_empty() {
        return true;
    }
    if after.len() == trimmed.len() {
        return false;
    }
    let mut word = trimmed.chars().take_while(char::is_ascii_alphabetic);
    word.next().is_some_and(|first| {
        first.is_ascii_uppercase()
            && (word.clone().next().is_none() || word.any(|ch| ch.is_ascii_lowercase()))
    })
}

#[derive(Debug, PartialEq, Eq)]
pub struct Usage {
    pub rules: usize,
    pub chars: usize,
}

impl Rules {
    pub fn validate(&self) -> Result<Usage> {
        let mut issues = Vec::new();
        let mut ids = HashSet::new();
        for (index, rule) in self.rules.iter().enumerate() {
            let label = if rule.id.trim().is_empty() {
                format!("rules[{}]", index)
            } else {
                format!("rules[{}] ({})", index, rule.id)
            };
            for (field, value) in [
                ("id", &rule.id),
                ("title", &rule.title),
                ("instead", &rule.instead),
                ("reason", &rule.reason),
                ("bad", &rule.bad),
                ("good", &rule.good),
            ] {
                if value.trim().is_empty() {
                    issues.push(format!("{label}.{field} が空です"));
                } else if value.trim() != value {
                    issues.push(format!("{label}.{field} の前後に空白を入れられません"));
                }
                if field != "id" && value.contains(['\r', '\n']) {
                    issues.push(format!("{label}.{field} に改行を入れられません"));
                }
            }
            if !rule.id.trim().is_empty() && !ids.insert(rule.id.trim()) {
                issues.push(format!("{label}.id が重複しています"));
            }
            if !rule.reason.trim().is_empty() && sentence_count(&rule.reason) != 1 {
                issues.push(format!("{label}.reason は一文で書いてください"));
            }
        }
        let usage = Usage {
            rules: self.rules.len(),
            chars: render_markdown(self).chars().count(),
        };
        if usage.rules > self.budget.max_rules {
            issues.push(format!(
                "budget.maxRules を超えています ({} / {})",
                usage.rules, self.budget.max_rules
            ));
        }
        if usage.chars > self.budget.max_chars {
            issues.push(format!(
                "budget.maxChars を超えています ({} / {})",
                usage.chars, self.budget.max_chars
            ));
        }
        if !issues.is_empty() {
            bail!(issues.join("\n"));
        }
        Ok(usage)
    }

    pub fn load(dirs: &Dirs) -> Result<Option<Self>> {
        let path = dirs.rules_file();
        read_optional(&path)?
            .map(|bytes| Self::parse(&path, &bytes))
            .transpose()
    }

    pub fn save(&self, dirs: &Dirs) -> Result<()> {
        write_atomic(&dirs.rules_file(), &self.validated_json()?)
    }

    pub fn init(
        dirs: &Dirs,
        from: &Path,
        force: bool,
        now: DateTime<Local>,
    ) -> Result<Option<PathBuf>> {
        let source =
            read_optional(from)?.with_context(|| format!("{} が見つかりません", from.display()))?;
        let json = Self::parse(from, &source)?.validated_json()?;
        let path = dirs.rules_file();
        let Some(previous) = read_optional(&path)? else {
            write_new_atomic(&path, &json).context("rules.json を作れません")?;
            return Ok(None);
        };
        if !force {
            bail!(
                "{} はすでにあります。置き換える場合は --force を指定してください",
                path.display()
            );
        }
        let saved = backup(&dirs.backups(), "rules.json", &backup_stamp(now), &previous)?;
        ensure!(
            read_optional(&path)?.as_deref() == Some(previous.as_slice()),
            "rules.json が置き換えの前に変わりました"
        );
        write_atomic(&path, &json)?;
        Ok(Some(saved))
    }

    /// 検査して、いまの rules.json を `backups/` に残してから置き換える。
    /// 置き換え前に別の手で変わっていたら置き換えない。バックアップの置き場を返す。
    pub fn replace(&self, dirs: &Dirs, now: DateTime<Local>) -> Result<Option<PathBuf>> {
        self.replace_expecting(dirs, now, None)
    }

    /// `replace` の前に、いまの rules.json の版が `expected` であることを確かめる
    /// (読んでから置くまでの間に、別の取り込みが入っていないこと)。
    pub fn replace_expecting(
        &self,
        dirs: &Dirs,
        now: DateTime<Local>,
        expected: Option<u32>,
    ) -> Result<Option<PathBuf>> {
        let json = self.validated_json()?;
        let path = dirs.rules_file();
        let Some(previous) = read_optional(&path)? else {
            write_new_atomic(&path, &json).context("rules.json を作れません")?;
            return Ok(None);
        };
        if let Some(expected) = expected {
            let current = Self::parse(&path, &previous)?.version;
            ensure!(
                current == expected,
                "rules.json の版が変わりました(読んだとき {expected} / いま {current})。案を作り直してください"
            );
        }
        let saved = backup(&dirs.backups(), "rules.json", &backup_stamp(now), &previous)?;
        ensure!(
            read_optional(&path)?.as_deref() == Some(previous.as_slice()),
            "rules.json が置き換えの前に変わりました"
        );
        write_atomic(&path, &json)?;
        Ok(Some(saved))
    }

    fn parse(path: &Path, bytes: &[u8]) -> Result<Self> {
        serde_json::from_slice(bytes)
            .with_context(|| format!("{} の JSON を読めません", path.display()))
    }

    fn validated_json(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut bytes = serde_json::to_vec_pretty(self)?;
        bytes.push(b'\n');
        Ok(bytes)
    }
}

pub(crate) fn backup_stamp(now: DateTime<Local>) -> String {
    now.format("%Y%m%dT%H%M%S%.f%z").to_string()
}

pub fn render_markdown(rules: &Rules) -> String {
    let mut markdown = format!(
        "<!-- ja-readability が作るファイル。手で直さない。正本は rules.json(版 {}) -->\n# 日本語の書き方\n",
        rules.version,
    );
    for rule in &rules.rules {
        write!(
            markdown,
            "\n## {}\n{}\n理由:{}\n- 悪い例:{}\n- 良い例:{}\n",
            rule.title, rule.instead, rule.reason, rule.bad, rule.good,
        )
        .expect("文字列に書き込める");
    }
    markdown.truncate(markdown.trim_end_matches(['\r', '\n']).len());
    markdown.push('\n');
    markdown
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;

    use super::*;
    use serde_json::json;

    pub(crate) fn dirs(root: &Path) -> Dirs {
        Dirs {
            data: root.join("data"),
            config: root.join("config"),
            state: root.join("state"),
            cache: root.join("cache"),
        }
    }

    pub(crate) fn fixed_time() -> DateTime<Local> {
        DateTime::parse_from_rfc3339("2026-01-01T10:00:00+09:00")
            .unwrap()
            .with_timezone(&Local)
    }

    pub(crate) fn sample() -> Rules {
        serde_json::from_value(json!({
            "version": 1,
            "budget": {"maxRules": 20, "maxChars": 6000, "exampleBudget": true},
            "rules": [{
                "id": "R02",
                "title": "入力の形式を書く",
                "instead": "`parseDate` が受け取る日付の形式を書く。",
                "reason": "読み手が入力例を作れる。",
                "bad": "`parseDate` は文字列を受け取る。",
                "good": "`parseDate` は YYYY-MM-DD 形式を受け取る。",
                "check": {"example": {"items": [1, 2]}},
                "exampleRule": 2
            }],
            "exampleRoot": 1
        }))
        .unwrap()
    }

    #[test]
    fn reports_all_malformed_fields_and_both_budgets() {
        let mut rules = sample();
        let mut duplicate = rules.rules[0].clone();
        duplicate.title = "　".into();
        duplicate.instead.clear();
        duplicate.reason = "入力を決める。出力を決める。".into();
        duplicate.bad.clear();
        duplicate.good.clear();
        rules.rules.push(duplicate);
        let mut empty_id = rules.rules[0].clone();
        empty_id.id.clear();
        empty_id.reason.clear();
        rules.rules.push(empty_id);
        rules.budget.max_rules = 1;
        rules.budget.max_chars = 1;
        let error = rules.validate().unwrap_err().to_string();
        for expected in [
            "(R02).title",
            "(R02).instead",
            "(R02).reason",
            "(R02).bad",
            "(R02).good",
            "(R02).id が重複",
            "rules[2].id",
            "rules[2].reason",
            "budget.maxRules",
            "budget.maxChars",
        ] {
            assert!(error.contains(expected), "{error}");
        }
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs(tmp.path());
        assert!(rules.save(&dirs).is_err());
        assert!(Rules::load(&dirs).unwrap().is_none());
    }

    #[test]
    fn test_examples_are_optional_and_survive_a_round_trip() {
        let mut rules = sample();
        assert!(rules.rules[0].test_examples.is_empty());
        let json = serde_json::to_string(&rules).unwrap();
        assert!(!json.contains("testExamples"));
        rules.rules[0].test_examples = vec![TestExample {
            bad: "上記を直した。".into(),
            good: "parseDate を直した。".into(),
        }];
        let json = serde_json::to_string(&rules).unwrap();
        assert_eq!(serde_json::from_str::<Rules>(&json).unwrap(), rules);
        // 例は ja-readability.md に書かない。
        assert!(!render_markdown(&rules).contains("上記を直した。"));
    }

    #[test]
    fn replace_backs_up_the_previous_file_and_creates_when_missing() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs(tmp.path());
        let rules = sample();
        assert_eq!(rules.replace(&dirs, fixed_time()).unwrap(), None);
        let mut next = rules.clone();
        next.version += 1;
        let saved = next.replace(&dirs, fixed_time()).unwrap().unwrap();
        assert_eq!(Rules::load(&dirs).unwrap().unwrap().version, next.version);
        let before: Rules = serde_json::from_slice(&std::fs::read(saved).unwrap()).unwrap();
        assert_eq!(before, rules);
    }

    #[test]
    fn replace_expecting_refuses_when_the_version_changed_after_reading() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs(tmp.path());
        let rules = sample();
        rules.replace(&dirs, fixed_time()).unwrap();
        let mut other = rules.clone();
        other.version += 1;
        other.replace(&dirs, fixed_time()).unwrap();
        let mut stale = rules.clone();
        stale.version += 1;
        let error = stale
            .replace_expecting(&dirs, fixed_time(), Some(rules.version))
            .unwrap_err()
            .to_string();
        assert!(error.contains("版が変わりました"), "{error}");
        assert_eq!(Rules::load(&dirs).unwrap().unwrap(), other);
    }

    #[test]
    fn preserves_unknown_fields_and_check_when_saved() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs(tmp.path());
        let rules = sample();
        rules.save(&dirs).unwrap();
        let saved = Rules::load(&dirs).unwrap().unwrap();
        assert_eq!(saved, rules);
        let json: serde_json::Value =
            serde_json::from_slice(&fs::read(dirs.rules_file()).unwrap()).unwrap();
        assert_eq!(json["exampleRoot"], 1);
        assert_eq!(json["budget"]["exampleBudget"], true);
        assert_eq!(json["rules"][0]["exampleRule"], 2);
        assert_eq!(json["rules"][0]["check"]["example"]["items"], json!([1, 2]));
    }

    #[test]
    fn distinguishes_null_from_an_absent_check() {
        let mut json = serde_json::to_value(sample()).unwrap();
        let rules = json["rules"].as_array_mut().unwrap();
        let mut missing = rules[0].clone();
        missing.as_object_mut().unwrap().remove("check");
        rules[0]["check"] = serde_json::Value::Null;
        rules.push(missing);
        let parsed: Rules = serde_json::from_value(json).unwrap();
        assert_eq!(parsed.rules[0].check, Some(serde_json::Value::Null));
        assert_eq!(parsed.rules[1].check, None);
        let written = serde_json::to_value(parsed).unwrap();
        assert_eq!(
            written["rules"][0].get("check"),
            Some(&serde_json::Value::Null)
        );
        assert_eq!(written["rules"][1].get("check"), None);
    }

    #[test]
    fn requires_one_line_and_no_padding_in_each_written_field() {
        let mut rules = sample();
        let rule = &mut rules.rules[0];
        rule.title = " 日付\r形式".into();
        rule.instead = "入力\n形式 ".into();
        rule.reason = "　記述\r例。".into();
        rule.bad = "日付\n全般\t".into();
        rule.good = " YYYY-MM-DD\r形式".into();
        let error = rules.validate().unwrap_err().to_string();
        for field in ["title", "instead", "reason", "bad", "good"] {
            assert!(error.contains(&format!(".{field} に改行")), "{error}");
            assert!(error.contains(&format!(".{field} の前後に空白")), "{error}");
        }
    }

    #[test]
    fn separates_japanese_and_english_sentences_with_no_extra_trailing_sentence() {
        let mut rules = sample();
        for one in [
            "入力を定義する",
            "入力を定義する！？",
            "Use example.com.",
            "Keep 2.5 minutes.",
            "Use one example?!",
            "「なぜ？」と聞かれずに済む。",
            "「なぜ？（詳しく！）」と聞かれずに済む。",
            "例『入力？』と【形式！】と〔値。〕を示せる。",
            "Use a format, e.g. YYYY-MM-DD.",
            "Use a delimiter (e.g. a hyphen!).",
            "Use a date, i.e. 2026-01-01.",
            "Show a date, an offset, etc. in the example.",
            "『入力を決める。』",
        ] {
            rules.rules[0].reason = one.into();
            assert!(rules.validate().is_ok(), "{one}");
        }
        for mark in ['。', '！', '？', '!', '?', '.'] {
            rules.rules[0].reason = format!("Write the format{mark} Write an example.");
            let error = rules.validate().unwrap_err().to_string();
            assert!(error.contains(".reason は一文"), "{error}");
        }
        rules.rules[0].reason = "入力は何か？日付です。".into();
        assert!(rules.validate().is_err());
        rules.rules[0].reason = "Use a delimiter (e.g. a hyphen!). Add an example.".into();
        assert!(rules.validate().is_err());
        rules.rules[0].reason = "？".into();
        assert!(rules.validate().is_err());
    }

    #[test]
    fn markdown_is_stable_and_uses_input_order_and_character_budget() {
        let mut rules = sample();
        let md = render_markdown(&rules);
        assert_eq!(
            md,
            concat!(
                "<!-- ja-readability が作るファイル。手で直さない。正本は rules.json(版 1) -->\n",
                "# 日本語の書き方\n\n",
                "## 入力の形式を書く\n",
                "`parseDate` が受け取る日付の形式を書く。\n",
                "理由:読み手が入力例を作れる。\n",
                "- 悪い例:`parseDate` は文字列を受け取る。\n",
                "- 良い例:`parseDate` は YYYY-MM-DD 形式を受け取る。\n"
            )
        );
        rules.budget.max_chars = md.chars().count();
        assert_eq!(rules.validate().unwrap().chars, rules.budget.max_chars);
        let mut second = rules.rules[0].clone();
        second.id = "R01".into();
        second.title = "戻り値を書く".into();
        second.good.push_str("\n\n");
        rules.rules.push(second);
        let md = render_markdown(&rules);
        assert!(md.find("## 入力").unwrap() < md.find("## 戻り値").unwrap());
        assert!(md.ends_with("。\n"));
        assert_eq!(md, render_markdown(&rules));
    }

    #[test]
    fn initializes_refuses_to_replace_and_preserves_backups_on_force() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = dirs(tmp.path());
        let source = tmp.path().join("example-rules.json");
        let mut rules = sample();
        fs::write(&source, serde_json::to_vec(&rules).unwrap()).unwrap();
        assert!(
            Rules::init(&dirs, &source, false, fixed_time())
                .unwrap()
                .is_none()
        );
        let first = fs::read(dirs.rules_file()).unwrap();
        rules.version = 2;
        fs::write(&source, serde_json::to_vec(&rules).unwrap()).unwrap();
        assert!(
            Rules::init(&dirs, &source, false, fixed_time())
                .unwrap_err()
                .to_string()
                .contains("--force")
        );
        assert_eq!(fs::read(dirs.rules_file()).unwrap(), first);
        let backup = Rules::init(&dirs, &source, true, fixed_time())
            .unwrap()
            .unwrap();
        assert!(backup.starts_with(dirs.backups()));
        assert_eq!(fs::read(&backup).unwrap(), first);
        rules.version = 3;
        fs::write(&source, serde_json::to_vec(&rules).unwrap()).unwrap();
        let next = Rules::init(&dirs, &source, true, fixed_time())
            .unwrap()
            .unwrap();
        assert_ne!(backup, next);
        assert_eq!(fs::read(&backup).unwrap(), first);
        assert_eq!(Rules::load(&dirs).unwrap(), Some(rules));
    }
}
