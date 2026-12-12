use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::ErrorKind;

use anyhow::Result;
use chrono::{DateTime, Local};
use ja_readability_core::dirs::Dirs;
use ja_readability_core::finding::{Finding, Findings, Status};
use ja_readability_core::rewrite::{mark_failed, rewrite_owner_is_gone};

use crate::strings;

pub const STATUSES: [Status; 5] = [
    Status::Draft,
    Status::Generating,
    Status::Failed,
    Status::Confirmed,
    Status::Discarded,
];

pub type SentTimes = BTreeMap<String, String>;

#[derive(Default)]
pub struct Model {
    findings: Vec<Finding>,
    pub unreadable: usize,
    sent_times: SentTimes,
}

#[derive(Default)]
pub struct Filters {
    pub status: Option<Status>,
    pub project: Option<String>,
    pub tag: Option<String>,
}

#[derive(Default)]
pub struct Counts<'a> {
    pub total: usize,
    pub statuses: [usize; STATUSES.len()],
    pub projects: BTreeMap<&'a str, usize>,
    pub tags: BTreeMap<&'a str, usize>,
}

pub struct Row<'a> {
    pub id: &'a str,
    pub status: Status,
    pub source: &'static str,
    pub project: &'a str,
    pub excerpt: String,
    pub date: String,
    pub comments: String,
    pub rounds: String,
}

impl Model {
    pub fn finding(&self, id: &str) -> Option<&Finding> {
        self.findings.iter().find(|finding| finding.id == id)
    }

    pub fn replace(&mut self, replacement: Finding) {
        if let Some(finding) = self
            .findings
            .iter_mut()
            .find(|finding| finding.id == replacement.id)
        {
            *finding = replacement;
        }
    }

    pub fn recover_interrupted_rewrites(dirs: &Dirs) -> Result<()> {
        let store = Findings::new(dirs);
        let model = Self::load(dirs, SentTimes::new())?;
        let mut result = Ok(());
        for snapshot in model
            .findings
            .iter()
            .filter(|f| f.status == Status::Generating)
        {
            let recovered = store.load(&snapshot.id).and_then(|finding| {
                if finding.status == Status::Generating && rewrite_owner_is_gone(&finding) {
                    store.save(&mark_failed(&finding, &strings::REWRITE_INTERRUPTED))?;
                }
                Ok(())
            });
            if let Err(error) = recovered {
                result = Err(error);
            }
        }
        result
    }

    pub fn new(mut findings: Vec<Finding>, sent_times: SentTimes) -> Self {
        // id は日付と日ごとの連番。受け箱に項目が残っていない場合も順序は変わらない。
        findings.sort_by(|a, b| b.id.cmp(&a.id));
        Self {
            findings,
            sent_times,
            ..Self::default()
        }
    }

    pub fn load(dirs: &Dirs, sent_times: SentTimes) -> Result<Self> {
        let store = Findings::new(dirs);
        // 通常は core の一覧を使う。壊れた指摘があるときだけ、同じ保存先から個別に読む。
        // core が id をバイト位置で切るので、一覧を呼ぶ前に ASCII でないファイル名も検出する。
        let mut ids = BTreeSet::new();
        let mut invalid = 0;
        let mut use_list = true;
        let years = match fs::read_dir(dirs.findings()) {
            Ok(years) => years,
            Err(error) if error.kind() == ErrorKind::NotFound => {
                return Ok(Self::new(store.list()?, sent_times));
            }
            Err(error) => return Err(error.into()),
        };
        for year in years {
            let year = year?;
            if !year.path().is_dir() {
                continue;
            }
            let year_name = year.file_name();
            for entry in fs::read_dir(year.path())? {
                let entry = entry?;
                let name = entry.file_name();
                let Some(id) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
                    continue;
                };
                // id の形でない名前(Finder の複製や `._` の付随ファイル)は飛ばす。
                // core の `list` は名前の長さと位置で id を切るので、日本語を含む名前などで
                // 落ちうる。そのときは 1 件ずつ読む道に落とす。
                if !is_finding_id(id) {
                    use_list = false;
                    continue;
                }
                if year_name != id[..4] {
                    use_list = false;
                    invalid += 1;
                    continue;
                }
                // 長さ 0 のファイルは、保存中に core が作る予約。
                if !entry.metadata().is_ok_and(|metadata| metadata.len() == 0) {
                    ids.insert(id.to_owned());
                }
            }
        }
        if use_list && let Ok(findings) = store.list() {
            return Ok(Self::new(findings, sent_times));
        }
        let mut findings = Vec::new();
        for id in ids {
            match store.load(&id) {
                Ok(finding) => findings.push(finding),
                Err(_) => invalid += 1,
            }
        }
        let mut model = Self::new(findings, sent_times);
        model.unreadable = invalid;
        Ok(model)
    }

    pub fn len(&self) -> usize {
        self.findings.len()
    }

    pub fn counts(&self) -> Counts<'_> {
        let mut counts = Counts {
            total: self.len(),
            ..Counts::default()
        };
        for finding in &self.findings {
            if let Some(index) = STATUSES.iter().position(|status| *status == finding.status) {
                counts.statuses[index] += 1;
            }
            *counts.projects.entry(&finding.project.name).or_default() += 1;
            for tag in finding.tags.iter().collect::<BTreeSet<_>>() {
                *counts.tags.entry(tag).or_default() += 1;
            }
        }
        counts
    }

    pub fn rows(&self, filters: &Filters) -> impl Iterator<Item = Row<'_>> {
        self.findings
            .iter()
            .filter(|finding| filters.matches(finding))
            .map(|finding| self.row(finding))
    }

    pub fn empty_message(&self) -> &'static str {
        if self.findings.is_empty() {
            strings::EMPTY
        } else {
            strings::NO_MATCH
        }
    }

    fn row<'a>(&self, finding: &'a Finding) -> Row<'a> {
        let mut lines = finding.original.trim().lines();
        let mut excerpt = lines.by_ref().take(2).collect::<Vec<_>>().join("\n");
        if lines.next().is_some() {
            excerpt.push('…');
        }
        if excerpt.is_empty() {
            excerpt.push_str(strings::NO_TEXT);
        }
        let date = self
            .sent_times
            .get(&finding.id)
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .map(|at| absolute_time(at.with_timezone(&Local)))
            .or_else(|| finding.id.get(..10).map(str::to_owned))
            .unwrap_or_else(|| finding.id.clone());
        Row {
            id: &finding.id,
            status: finding.status,
            source: strings::source(finding.source),
            project: project_name(&finding.project.name),
            excerpt,
            date,
            comments: strings::comments(
                finding
                    .rounds
                    .iter()
                    .map(|round| round.comments.len())
                    .sum(),
            ),
            rounds: strings::rounds(finding.rounds.len()),
        }
    }
}

impl Filters {
    fn matches(&self, finding: &Finding) -> bool {
        self.status.is_none_or(|status| finding.status == status)
            && self
                .project
                .as_ref()
                .is_none_or(|project| finding.project.name == *project)
            && self
                .tag
                .as_ref()
                .is_none_or(|tag| finding.tags.contains(tag))
    }

    pub fn active(&self) -> bool {
        self.status.is_some() || self.project.is_some() || self.tag.is_some()
    }
}

fn is_finding_id(id: &str) -> bool {
    id.len() == 15
        && id.bytes().enumerate().all(|(index, byte)| match index {
            4 | 7 | 10 => byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

pub fn project_name(name: &str) -> &str {
    if name.is_empty() {
        strings::UNKNOWN_PROJECT
    } else {
        name
    }
}

pub fn absolute_time(at: DateTime<Local>) -> String {
    at.format("%Y-%m-%d %H:%M:%S").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::examples::{finding, temporary_dirs};
    use ja_readability_core::finding::Source;

    #[test]
    fn filters_combine_and_counts_include_each_tag_once_per_finding() {
        let model = Model::new(crate::examples::findings(), SentTimes::new());
        let counts = model.counts();
        assert_eq!(counts.total, 8);
        assert_eq!(counts.statuses, [2, 2, 2, 2, 0]);
        assert_eq!(counts.statuses.iter().sum::<usize>(), counts.total);
        assert_eq!(counts.projects["example-app"], 6);
        assert_eq!(counts.tags["指示語"], 3);
        let filters = Filters {
            status: Some(Status::Draft),
            project: Some("example-app".into()),
            tag: Some("指示語".into()),
        };
        let ids: Vec<_> = model.rows(&filters).map(|row| row.id).collect();
        assert_eq!(ids, ["2026-01-01-0001"]);
    }

    #[test]
    fn rows_are_newest_first_and_present_two_lines_and_absolute_dates() {
        let findings = crate::examples::findings();
        let dates =
            SentTimes::from([("2026-01-01-0008".into(), "2026-01-01T15:59:05+00:00".into())]);
        let model = Model::new(findings, dates);
        let filters = Filters::default();
        let rows: Vec<_> = model.rows(&filters).collect();
        assert_eq!(rows[0].id, "2026-01-01-0008");
        assert_eq!(rows[7].id, "2026-01-01-0001");
        assert_eq!(rows[7].date, "2026-01-01");
        assert_eq!(
            rows[0].date,
            absolute_time(
                DateTime::parse_from_rfc3339("2026-01-01T15:59:05+00:00")
                    .unwrap()
                    .with_timezone(&Local)
            )
        );
        assert_eq!(rows[0].excerpt.lines().count(), 2);
        assert!(rows[0].excerpt.ends_with('…'));
        assert_eq!(rows[0].comments, strings::comments(1));
        assert_eq!(rows[0].rounds, strings::rounds(2));
    }

    #[test]
    fn damaged_finding_does_not_hide_valid_findings() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = temporary_dirs(temp.path());
        let store = Findings::new(&dirs);
        let id = "2026-01-01-0001";
        store
            .save(&finding(
                id,
                Status::Draft,
                Source::ClaudeCode,
                "example-app",
                "parseDate を追加しました。",
            ))
            .unwrap();
        fs::write(dirs.findings().join("2026/2026-01-01-0002.json"), b"{").unwrap();
        store.reserve("2026-01-01").unwrap();
        assert!(store.list().is_err());
        let model = Model::load(&dirs, SentTimes::new()).unwrap();
        assert_eq!(model.unreadable, 1);
        assert_eq!(model.rows(&Filters::default()).next().unwrap().id, id);
        assert_eq!(model.counts().total, 1);
    }

    #[test]
    fn names_that_are_not_ids_are_skipped_without_counting_as_unreadable() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = temporary_dirs(temp.path());
        let store = Findings::new(&dirs);
        let id = "2026-01-01-0001";
        store
            .save(&finding(
                id,
                Status::Draft,
                Source::ClaudeCode,
                "example-app",
                "parseDate を追加しました。",
            ))
            .unwrap();
        let year = dirs.findings().join("2026");
        fs::write(year.join("2026-01-01-0001 2.json"), b"{").unwrap();
        fs::write(year.join("._2026-01-01-0001.json"), b"\0").unwrap();
        fs::write(year.join("2026-12-猫0001.json"), b"{}").unwrap();
        let model = Model::load(&dirs, SentTimes::new()).unwrap();
        assert_eq!(model.unreadable, 0);
        assert_eq!(model.counts().total, 1);
    }

    #[test]
    fn empty_store_and_empty_filter_results_have_different_messages() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = temporary_dirs(temp.path());
        let model = Model::load(&dirs, SentTimes::new()).unwrap();
        assert_eq!(model.rows(&Filters::default()).count(), 0);
        assert_eq!(model.empty_message(), strings::EMPTY);
        let model = Model::new(crate::examples::findings(), SentTimes::new());
        let filters = Filters {
            tag: Some("該当しないタグ".into()),
            ..Filters::default()
        };
        assert_eq!(model.rows(&filters).count(), 0);
        assert_eq!(model.empty_message(), strings::NO_MATCH);
    }
}
