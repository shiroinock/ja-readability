//! 指摘 1 件の形と保存(設計書 4.1・4.2)。
//!
//! 1 件 = 1 ファイル(`findings/<年>/<id>.json`)。書くときは同じフォルダの一時ファイルに書いて
//! rename で置き換える(hunk-review の `drafts.rs` の `Drafts::save` と同じ決め)。知らない項目は
//! `extra` に持ち、書き戻すときに消さない。
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::dirs::Dirs;
use crate::fsutil::write_atomic;

pub const VERSION: u32 = 1;

pub type Extra = BTreeMap<String, Value>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Status {
    Draft,
    Generating,
    Failed,
    Confirmed,
    Discarded,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Source {
    ClaudeCode,
    Orca,
    Chat,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub session_id: String,
    pub message_uuid: String,
    /// データのフォルダからの相対パス(写せなかったときは無い)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Range {
    pub start: usize,
    pub end: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Quote {
    pub exact: String,
    #[serde(default)]
    pub prefix: String,
    #[serde(default)]
    pub suffix: String,
}

/// 引用と前後の文脈を使い、本文で対応するバイト範囲を探す。
pub fn resolve_quote(text: &str, range: &Range, quote: &Quote) -> Option<std::ops::Range<usize>> {
    if quote.exact.is_empty() {
        return None;
    }
    let context_score = |start: usize, end: usize| {
        u8::from(!quote.prefix.is_empty() && text[..start].ends_with(&quote.prefix))
            + u8::from(!quote.suffix.is_empty() && text[end..].starts_with(&quote.suffix))
    };
    let original = range.start..range.end;
    if text.get(original.clone()) == Some(&quote.exact)
        && context_score(range.start, range.end)
            == u8::from(!quote.prefix.is_empty()) + u8::from(!quote.suffix.is_empty())
    {
        return Some(original);
    }
    let mut best = None;
    let mut score = None;
    let mut offset = 0;
    while let Some(relative) = text[offset..].find(&quote.exact) {
        let start = offset + relative;
        let end = start + quote.exact.len();
        let candidate_score = context_score(start, end);
        match score {
            Some(previous) if previous > candidate_score => {}
            Some(previous) if previous == candidate_score => best = None,
            _ => {
                score = Some(candidate_score);
                best = Some(start..end);
            }
        }
        // 一致が重なる場合も調べるため、一致の先頭から 1 字だけ進む。
        offset = start + quote.exact.chars().next()?.len_utf8();
    }
    best
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Comment {
    pub id: String,
    pub range: Range,
    pub quote: Quote,
    pub body: String,
    pub created_at: String,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AnswerStatus {
    Filled,
    Unknown,
    Declined,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub comment: String,
    pub status: AnswerStatus,
    pub reply: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Generated {
    pub at: String,
    pub backend: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub fork: Option<Value>,
    #[serde(default)]
    pub answers: Vec<Answer>,
    #[serde(default)]
    pub unknowns: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Round {
    pub n: u32,
    pub text: String,
    #[serde(default)]
    pub comments: Vec<Comment>,
    #[serde(default)]
    pub generated: Option<Generated>,
    #[serde(flatten)]
    pub extra: Extra,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedIn {
    pub rule: String,
    #[serde(rename = "rulesVersion")]
    pub rules_version: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Finding {
    pub version: u32,
    pub id: String,
    pub status: Status,
    pub source: Source,
    pub project: Project,
    /// Claude Code の外から貼った指摘には無い。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<Session>,
    pub original: String,
    pub rounds: Vec<Round>,
    #[serde(default)]
    pub tags: Vec<String>,
    /// 確定のときに Claude が出したタグの案(当たり外れの記録)。
    /// 案が出なかった指摘と、古いファイルには無い。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_tags: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_at: Option<String>,
    #[serde(default)]
    pub applied_in: Vec<AppliedIn>,
    #[serde(flatten)]
    pub extra: Extra,
}

impl Finding {
    /// 送った直後の形。1 版目は元の本文と同じで、コメントはまだ無い。
    pub fn new_draft(
        id: String,
        source: Source,
        project: Project,
        session: Option<Session>,
        original: String,
    ) -> Self {
        Self {
            version: VERSION,
            id,
            status: Status::Draft,
            source,
            project,
            session,
            rounds: vec![Round {
                n: 1,
                text: original.clone(),
                comments: Vec::new(),
                generated: None,
                extra: Extra::new(),
            }],
            original,
            tags: Vec::new(),
            suggested_tags: None,
            note: None,
            confirmed_at: None,
            applied_in: Vec::new(),
            extra: Extra::new(),
        }
    }
}

/// `findings/` の中の保存と読み出し。
pub struct Findings {
    root: PathBuf,
}

impl Findings {
    pub fn new(dirs: &Dirs) -> Self {
        Self {
            root: dirs.findings(),
        }
    }

    fn path_of(&self, id: &str) -> Result<PathBuf> {
        let year = id_year(id)?;
        Ok(self.root.join(year).join(format!("{id}.json")))
    }

    pub fn load(&self, id: &str) -> Result<Finding> {
        let path = self.path_of(id)?;
        let text =
            fs::read_to_string(&path).with_context(|| format!("{} を読めない", path.display()))?;
        let finding: Finding = serde_json::from_str(&text)
            .with_context(|| format!("{} の形が合わない", path.display()))?;
        ensure!(
            finding.version <= VERSION,
            "{} は新しい版({})の形で、この jr では読めない",
            path.display(),
            finding.version
        );
        Ok(finding)
    }

    pub fn save(&self, finding: &Finding) -> Result<()> {
        let path = self.path_of(&finding.id)?;
        let mut bytes = serde_json::to_vec_pretty(finding)?;
        bytes.push(b'\n');
        write_atomic(&path, &bytes)
    }

    /// その日の次の id(`YYYY-MM-DD-NNNN`)を取り、空の予約ファイルを置いて自分のものにする。
    /// 同時に 2 つ送っても、`create_new` で同じ id にならない。
    pub fn reserve(&self, date: &str) -> Result<String> {
        ensure!(valid_date(date), "日付の形が違う: {date}");
        let dir = self.root.join(&date[..4]);
        fs::create_dir_all(&dir).with_context(|| format!("{} を作れない", dir.display()))?;
        let mut next = self.count_on(date)? + 1;
        loop {
            ensure!(next < 10_000, "1 日に 9999 件を超えた");
            let id = format!("{date}-{next:04}");
            let path = dir.join(format!("{id}.json"));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(_) => return Ok(id),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => next += 1,
                Err(e) => return Err(e).with_context(|| format!("{} を作れない", path.display())),
            }
        }
    }

    fn count_on(&self, date: &str) -> Result<u32> {
        let dir = self.root.join(&date[..4]);
        let mut max = 0;
        for entry in fs::read_dir(&dir).with_context(|| format!("{} を読めない", dir.display()))?
        {
            let name = entry?.file_name();
            let Some(name) = name.to_str() else { continue };
            if let Some(n) = name
                .strip_prefix(date)
                .and_then(|r| r.strip_prefix('-'))
                .and_then(|r| r.strip_suffix(".json"))
                .and_then(|r| r.parse::<u32>().ok())
            {
                max = max.max(n);
            }
        }
        Ok(max)
    }

    /// 保存した指摘も含めて消す(送る途中で失敗したときの後始末)。
    pub fn discard(&self, id: &str) {
        if let Ok(path) = self.path_of(id) {
            let _ = fs::remove_file(path);
        }
    }

    /// id の昇順。壊れたファイルは飛ばさず、エラーで知らせる。
    pub fn list(&self) -> Result<Vec<Finding>> {
        let mut ids = Vec::new();
        let years = match fs::read_dir(&self.root) {
            Ok(r) => r,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e).with_context(|| format!("{} を読めない", self.root.display())),
        };
        for year in years {
            let year = year?.path();
            if !year.is_dir() {
                continue;
            }
            for entry in fs::read_dir(&year)? {
                let path = entry?.path();
                // 中身の無いファイルは、送っている途中の予約(`reserve`)なので飛ばす。
                if fs::metadata(&path).map(|m| m.len() == 0).unwrap_or(true) {
                    continue;
                }
                if let Some(id) = json_id(&path) {
                    ids.push(id);
                }
            }
        }
        ids.sort();
        ids.into_iter().map(|id| self.load(&id)).collect()
    }
}

fn json_id(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_str()?;
    let id = name.strip_suffix(".json")?;
    id_year(id).ok()?;
    Some(id.to_string())
}

fn valid_date(date: &str) -> bool {
    let b = date.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}

fn id_year(id: &str) -> Result<&str> {
    // YYYY-MM-DD-NNNN。パスの区切りなどが紛れ込まないように形を確かめる。
    let ok = id.len() == 15
        && id.is_ascii()
        && valid_date(&id[..10])
        && id.as_bytes()[10] == b'-'
        && id[11..].bytes().all(|c| c.is_ascii_digit());
    if !ok {
        bail!("指摘の id の形が違う: {id}");
    }
    Ok(&id[..4])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs(root: &Path) -> Dirs {
        Dirs {
            data: root.join("data"),
            config: root.join("config"),
            state: root.join("state"),
            cache: root.join("cache"),
        }
    }

    fn sample(id: &str) -> Finding {
        Finding::new_draft(
            id.to_string(),
            Source::ClaudeCode,
            Project {
                name: "example-app".into(),
                cwd: Some("/work/example-app".into()),
                branch: Some("main".into()),
                extra: Extra::new(),
            },
            Some(Session {
                session_id: "s-1".into(),
                message_uuid: "m-1".into(),
                transcript: Some("transcripts/s-1.jsonl".into()),
                claude_version: Some("2.0.0".into()),
                model: Some("claude-example".into()),
                extra: Extra::new(),
            }),
            "それを直したので、上記の問題は解消されました。".into(),
        )
    }

    #[test]
    fn save_and_load_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Findings::new(&dirs(tmp.path()));
        let f = sample("2026-12-07-0001");
        store.save(&f).unwrap();
        assert_eq!(store.load(&f.id).unwrap(), f);
        assert!(
            tmp.path()
                .join("data/findings/2026/2026-12-07-0001.json")
                .is_file()
        );
    }

    #[test]
    fn unknown_fields_survive_a_rewrite() {
        let tmp = tempfile::tempdir().unwrap();
        let d = dirs(tmp.path());
        let store = Findings::new(&d);
        let f = sample("2026-12-07-0001");
        store.save(&f).unwrap();
        let path = tmp.path().join("data/findings/2026/2026-12-07-0001.json");
        let mut v: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        v["future"] = serde_json::json!({"a": 1});
        v["rounds"][0]["futureRound"] = serde_json::json!(true);
        fs::write(&path, serde_json::to_vec(&v).unwrap()).unwrap();
        let loaded = store.load(&f.id).unwrap();
        store.save(&loaded).unwrap();
        let again: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(again["future"]["a"], 1);
        assert_eq!(again["rounds"][0]["futureRound"], true);
    }

    #[test]
    fn serializes_in_the_documented_shape() {
        let v = serde_json::to_value(sample("2026-12-07-0001")).unwrap();
        assert_eq!(v["status"], "draft");
        assert_eq!(v["source"], "claude-code");
        assert_eq!(v["session"]["sessionId"], "s-1");
        assert_eq!(v["rounds"][0]["n"], 1);
        assert_eq!(v["rounds"][0]["generated"], Value::Null);
        assert_eq!(v["appliedIn"], serde_json::json!([]));
    }

    #[test]
    fn newer_version_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Findings::new(&dirs(tmp.path()));
        let mut f = sample("2026-12-07-0001");
        f.version = VERSION + 1;
        store.save(&f).unwrap();
        assert!(store.load(&f.id).is_err());
    }

    #[test]
    fn reserve_counts_up_per_day() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Findings::new(&dirs(tmp.path()));
        assert_eq!(store.reserve("2026-12-07").unwrap(), "2026-12-07-0001");
        assert_eq!(store.reserve("2026-12-07").unwrap(), "2026-12-07-0002");
        assert_eq!(store.reserve("2026-12-08").unwrap(), "2026-12-08-0001");
        store.discard("2026-12-07-0002");
        assert_eq!(store.reserve("2026-12-07").unwrap(), "2026-12-07-0002");
    }

    #[test]
    fn discard_removes_a_saved_finding_and_reserve_stops_at_9999() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Findings::new(&dirs(tmp.path()));
        let id = store.reserve("2026-12-07").unwrap();
        store.save(&sample(&id)).unwrap();
        store.discard(&id);
        assert!(store.load(&id).is_err());
        let dir = tmp.path().join("data/findings/2026");
        fs::write(dir.join("2026-12-07-9999.json"), "").unwrap();
        assert!(store.reserve("2026-12-07").is_err());
        assert!(!dir.join("2026-12-07-10000.json").exists());
    }

    #[test]
    fn list_is_sorted_and_empty_dir_is_ok() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Findings::new(&dirs(tmp.path()));
        assert!(store.list().unwrap().is_empty());
        store.save(&sample("2026-12-08-0001")).unwrap();
        store.save(&sample("2026-12-07-0002")).unwrap();
        let ids: Vec<_> = store.list().unwrap().into_iter().map(|f| f.id).collect();
        assert_eq!(ids, ["2026-12-07-0002", "2026-12-08-0001"]);
    }

    #[test]
    fn bad_ids_cannot_escape_the_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Findings::new(&dirs(tmp.path()));
        assert!(store.load("../../etc/passwd").is_err());
        assert!(store.reserve("2026/12/07x").is_err());
    }
}
