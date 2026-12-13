//! 書き出しの差分を作り、承認に使ったファイルの内容を確かめてから反映する。
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::dirs::Dirs;
use crate::finding::{AppliedIn, Extra, Findings};
use crate::fsutil::{backup, read_optional, write_atomic, write_new_atomic};
use crate::rules::{Rules, backup_stamp, render_markdown};

const MARKDOWN: &str = "ja-readability.md";
const CLAUDE: &str = "CLAUDE.md";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MarkdownAction {
    Create,
    Unchanged,
    Replace,
    HandEdited,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImportAction {
    Ok,
    Append,
    Conflict,
}

#[derive(Default, Deserialize, Serialize)]
struct ExportRecord {
    #[serde(rename = "ja-readability.md")]
    markdown: Option<ExportEntry>,
    #[serde(flatten)]
    extra: Extra,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct ExportEntry {
    sha256: String,
    rules_version: u32,
}

struct FilePlan {
    path: PathBuf,
    before: Option<Vec<u8>>,
    replacement: Option<Vec<u8>>,
}

impl FilePlan {
    fn recheck(&self) -> Result<()> {
        ensure!(
            read_optional(&self.path)? == self.before,
            "{} が計画を作ったあとに変わりました。もう一度差分を確認してください",
            self.path.display()
        );
        Ok(())
    }

    fn write(&self, bytes: &[u8]) -> Result<()> {
        self.recheck()?;
        if self.before.is_some() {
            write_atomic(&self.path, bytes)
        } else {
            write_new_atomic(&self.path, bytes)
        }
    }

    fn restore(&self, written: &[u8]) -> Result<()> {
        ensure!(
            read_optional(&self.path)?.as_deref() == Some(written),
            "{} が書き出し中に変わったため復元できません",
            self.path.display()
        );
        match &self.before {
            Some(bytes) => write_atomic(&self.path, bytes),
            None => fs::remove_file(&self.path)
                .with_context(|| format!("{} を取り除けません", self.path.display())),
        }
    }
}

pub struct Plan {
    markdown_action: MarkdownAction,
    import_action: ImportAction,
    import_line: String,
    markdown: FilePlan,
    claude: FilePlan,
    state: FilePlan,
    dirs: Dirs,
    applications: BTreeMap<String, Vec<AppliedIn>>,
    findings_need_update: bool,
}

impl Plan {
    pub fn markdown_action(&self) -> MarkdownAction {
        self.markdown_action
    }

    pub fn import_action(&self) -> ImportAction {
        self.import_action
    }

    pub fn check(&self) -> Result<()> {
        let mut problems = Vec::new();
        if self.markdown_action == MarkdownAction::HandEdited {
            problems.push(format!(
                "{} は前に書き出した内容と一致しないか、書き出しの控えがありません。別の名前に移すか、不要なら消してからやり直してください",
                self.markdown.path.display()
            ));
        }
        if self.import_action == ImportAction::Conflict {
            problems.push(format!(
                "{} に同じ読み込み行が複数あるか、読み込み行に似た別の行があります。対象の行を整理し、`{}` をちょうど 1 行にしてからやり直してください",
                self.claude.path.display(), self.import_line
            ));
        }
        if !problems.is_empty() {
            bail!(problems.join("\n"));
        }
        Ok(())
    }

    pub fn has_writes(&self) -> bool {
        self.markdown.replacement.is_some()
            || self.claude.replacement.is_some()
            || self.state.replacement.is_some()
            || self.findings_need_update
    }

    pub fn diff(&self) -> String {
        let mut diff = String::new();
        for file in [&self.markdown, &self.claude] {
            if let Some(after) = &file.replacement {
                unified_diff(&mut diff, &file.path, file.before.as_deref(), after);
            }
        }
        diff
    }
}

pub fn plan(rules: &Rules, claude_dir: &Path, dirs: &Dirs, home: Option<&Path>) -> Result<Plan> {
    rules.validate()?;
    let claude_dir = std::path::absolute(claude_dir)?;
    let markdown_path = claude_dir.join(MARKDOWN);
    let import_target = if home.is_some_and(|home| claude_dir == home.join(".claude")) {
        "~/.claude/ja-readability.md"
    } else {
        markdown_path
            .to_str()
            .context("読み込み行に使うパスは UTF-8 で指定してください")?
    };
    ensure!(
        !import_target.contains(['\r', '\n']),
        "読み込み行に使うパスには改行を入れられません"
    );
    let import_line = format!("@{import_target}");

    let state_path = dirs.state.join("export.json");
    let state_before = read_optional(&state_path)?;
    let mut state: ExportRecord = match &state_before {
        Some(bytes) => serde_json::from_slice(bytes)
            .with_context(|| format!("{} の JSON を読めません", state_path.display()))?,
        None => ExportRecord::default(),
    };
    let next = render_markdown(rules).into_bytes();
    let markdown_before = read_optional(&markdown_path)?;
    let markdown_action = match &markdown_before {
        None => MarkdownAction::Create,
        Some(old)
            if state
                .markdown
                .as_ref()
                .is_some_and(|entry| entry.sha256 == sha256(old)) =>
        {
            if *old == next {
                MarkdownAction::Unchanged
            } else {
                MarkdownAction::Replace
            }
        }
        Some(_) => MarkdownAction::HandEdited,
    };
    let entry = ExportEntry {
        sha256: sha256(&next),
        rules_version: rules.version,
    };
    let state_replacement = if state.markdown.as_ref() == Some(&entry) {
        None
    } else {
        state.markdown = Some(entry);
        let mut bytes = serde_json::to_vec_pretty(&state)?;
        bytes.push(b'\n');
        Some(bytes)
    };
    let markdown = FilePlan {
        path: markdown_path,
        before: markdown_before,
        replacement: (markdown_action != MarkdownAction::Unchanged).then_some(next),
    };

    let claude_path = claude_dir.join(CLAUDE);
    let claude_before = read_optional(&claude_path)?;
    let before = claude_before.as_deref().unwrap_or_default();
    let mut exact = 0;
    let mut similar = false;
    for line in String::from_utf8_lossy(before).lines() {
        if line == import_line {
            exact += 1;
        } else if line.contains(MARKDOWN) {
            similar = true;
        }
    }
    let (import_action, replacement) = if similar || exact > 1 {
        (ImportAction::Conflict, None)
    } else if exact == 1 {
        (ImportAction::Ok, None)
    } else {
        let mut appended = before.to_vec();
        let eol: &[u8] = if before
            .split_inclusive(|byte| *byte == b'\n')
            .next()
            .is_some_and(|line| line.ends_with(b"\r\n"))
        {
            b"\r\n"
        } else {
            b"\n"
        };
        if !before.is_empty() && !before.ends_with(b"\n") {
            appended.extend_from_slice(eol);
        }
        appended.extend_from_slice(import_line.as_bytes());
        appended.extend_from_slice(eol);
        (ImportAction::Append, Some(appended))
    };
    let claude = FilePlan {
        path: claude_path,
        before: claude_before,
        replacement,
    };
    let mut applications: BTreeMap<String, Vec<AppliedIn>> = BTreeMap::new();
    for rule in &rules.rules {
        for id in &rule.from {
            applications.entry(id.clone()).or_default().push(AppliedIn {
                rule: rule.id.clone(),
                rules_version: rules.version,
            });
        }
    }
    let findings = Findings::new(dirs);
    let findings_need_update = applications.iter().any(|(id, entries)| {
        findings.load(id).is_ok_and(|finding| {
            entries
                .iter()
                .any(|entry| !finding.applied_in.contains(entry))
        })
    });
    Ok(Plan {
        markdown_action,
        import_action,
        import_line,
        markdown,
        claude,
        state: FilePlan {
            path: state_path,
            before: state_before,
            replacement: state_replacement,
        },
        dirs: dirs.clone(),
        applications,
        findings_need_update,
    })
}

#[derive(Debug, Default)]
pub struct Applied {
    pub written: Vec<PathBuf>,
    pub backups: Vec<PathBuf>,
    pub warnings: Vec<String>,
}

pub fn apply(plan: &Plan, now: DateTime<Local>) -> Result<Applied> {
    plan.check()?;
    for file in [&plan.markdown, &plan.claude, &plan.state] {
        file.recheck()?;
    }
    let mut applied = Applied::default();
    let stamp = backup_stamp(now);
    for (file, name) in [(&plan.markdown, MARKDOWN), (&plan.claude, CLAUDE)] {
        if let (Some(before), Some(_)) = (&file.before, &file.replacement) {
            applied
                .backups
                .push(backup(&plan.dirs.backups(), name, &stamp, before)?);
        }
    }
    let mut written: Vec<(&FilePlan, &[u8])> = Vec::new();
    for file in [&plan.markdown, &plan.claude, &plan.state] {
        let Some(bytes) = &file.replacement else {
            continue;
        };
        if let Err(error) = file.write(bytes) {
            let mut problems = vec![format!("{error:#}")];
            for (saved, data) in written.into_iter().rev() {
                if let Err(restore) = saved.restore(data) {
                    problems.push(format!("復元の失敗: {restore:#}"));
                }
            }
            bail!(problems.join("\n"));
        }
        written.push((file, bytes));
        applied.written.push(file.path.clone());
    }

    let findings = Findings::new(&plan.dirs);
    for (id, entries) in &plan.applications {
        let result = (|| {
            let mut finding = findings.load(id)?;
            ensure!(finding.id == *id, "ファイル内の指摘の id が一致しません");
            let count = finding.applied_in.len();
            for entry in entries {
                if !finding.applied_in.contains(entry) {
                    finding.applied_in.push(entry.clone());
                }
            }
            if finding.applied_in.len() != count {
                findings.save(&finding)?;
            }
            Ok::<_, anyhow::Error>(())
        })();
        if let Err(error) = result {
            applied.warnings.push(format!(
                "指摘 {id} に反映の記録を付けられませんでした: {error:#}"
            ));
        }
    }
    Ok(applied)
}

fn sha256(contents: &[u8]) -> String {
    format!("{:x}", Sha256::digest(contents))
}

fn unified_diff(out: &mut String, path: &Path, before: Option<&[u8]>, after: &[u8]) {
    let old = String::from_utf8_lossy(before.unwrap_or_default());
    let new = String::from_utf8_lossy(after);
    if before == Some(after) {
        return;
    }
    let left: Vec<_> = old.split_inclusive('\n').collect();
    let right: Vec<_> = new.split_inclusive('\n').collect();
    let start = left.iter().zip(&right).take_while(|(a, b)| a == b).count();
    let common_end = left[start..]
        .iter()
        .rev()
        .zip(right[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let left_changes = &left[start..left.len() - common_end];
    let right_changes = &right[start..right.len() - common_end];
    let old_path = before.map_or_else(|| "/dev/null".into(), |_| path.display().to_string());
    writeln!(out, "--- {old_path}\n+++ {}", path.display()).expect("文字列に書き込める");
    writeln!(
        out,
        "@@ -{},{} +{},{} @@",
        start + usize::from(!left_changes.is_empty()),
        left_changes.len(),
        start + usize::from(!right_changes.is_empty()),
        right_changes.len()
    )
    .expect("文字列に書き込める");
    for (prefix, lines) in [('-', left_changes), ('+', right_changes)] {
        for line in lines {
            out.push(prefix);
            out.push_str(line);
            if !line.ends_with('\n') {
                out.push_str("\n\\ No newline at end of file\n");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::finding::{Finding, Project, Source};
    use crate::rules::tests::{dirs, fixed_time, sample};

    #[test]
    fn creates_then_keeps_or_replaces_the_tracked_markdown() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = dirs(temp.path());
        let target = temp.path().join(".claude");
        let mut rules = sample();
        let first = plan(&rules, &target, &dirs, Some(temp.path())).unwrap();
        assert_eq!(first.markdown_action(), MarkdownAction::Create);
        assert_eq!(first.import_action(), ImportAction::Append);
        assert!(first.diff().contains("+@~/.claude/ja-readability.md\n"));
        assert!(!target.exists());
        let output = apply(&first, fixed_time()).unwrap();
        assert_eq!(output.written.len(), 3);
        assert!(output.backups.is_empty());
        let unchanged = plan(&rules, &target, &dirs, Some(temp.path())).unwrap();
        assert_eq!(unchanged.markdown_action(), MarkdownAction::Unchanged);
        assert_eq!(unchanged.import_action(), ImportAction::Ok);
        assert!(!unchanged.has_writes());
        assert!(unchanged.diff().is_empty());
        let original = fs::read(target.join(MARKDOWN)).unwrap();
        rules.version = 2;
        let next = plan(&rules, &target, &dirs, Some(temp.path())).unwrap();
        assert_eq!(next.markdown_action(), MarkdownAction::Replace);
        assert!(next.diff().contains("-<!-- ja-readability"));
        assert!(next.diff().contains("+<!-- ja-readability"));
        let output = apply(&next, fixed_time()).unwrap();
        assert_eq!(output.backups.len(), 1);
        assert_eq!(fs::read(&output.backups[0]).unwrap(), original);
        assert_eq!(
            fs::read_to_string(target.join(CLAUDE)).unwrap(),
            "@~/.claude/ja-readability.md\n"
        );
        let record: serde_json::Value =
            serde_json::from_slice(&fs::read(dirs.state.join("export.json")).unwrap()).unwrap();
        assert_eq!(
            record[MARKDOWN]["sha256"],
            sha256(render_markdown(&rules).as_bytes())
        );
        assert_eq!(record[MARKDOWN]["rulesVersion"], 2);
    }

    #[test]
    fn refuses_untracked_and_edited_markdown_without_touching_other_files() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = dirs(temp.path());
        let target = temp.path().join("example-claude");
        fs::create_dir_all(&target).unwrap();
        let rules = sample();
        let generated = render_markdown(&rules);
        fs::write(target.join(MARKDOWN), &generated).unwrap();
        let untracked = plan(&rules, &target, &dirs, None).unwrap();
        assert_eq!(untracked.markdown_action(), MarkdownAction::HandEdited);
        assert!(apply(&untracked, fixed_time()).is_err());
        assert!(!target.join(CLAUDE).exists());
        assert!(!dirs.state.exists());
        assert!(!dirs.backups().exists());

        fs::remove_file(target.join(MARKDOWN)).unwrap();
        apply(&plan(&rules, &target, &dirs, None).unwrap(), fixed_time()).unwrap();
        let state = fs::read(dirs.state.join("export.json")).unwrap();
        fs::write(target.join(MARKDOWN), "手で足した例\n").unwrap();
        let edited = plan(&rules, &target, &dirs, None).unwrap();
        assert_eq!(edited.markdown_action(), MarkdownAction::HandEdited);
        assert!(edited.diff().contains("-手で足した例"));
        assert!(apply(&edited, fixed_time()).is_err());
        assert_eq!(
            fs::read_to_string(target.join(MARKDOWN)).unwrap(),
            "手で足した例\n"
        );
        assert_eq!(fs::read(dirs.state.join("export.json")).unwrap(), state);
        assert!(!dirs.backups().exists());
    }

    #[test]
    fn classifies_import_lines_and_appends_without_rewriting_the_existing_text() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = dirs(temp.path());
        let target = temp.path().join("example-claude");
        fs::create_dir_all(&target).unwrap();
        let rules = sample();
        let path = target.join(CLAUDE);
        let line = format!("@{}", target.join(MARKDOWN).display());
        for (text, expected) in [
            ("# 設定".into(), ImportAction::Append),
            (format!("{line}\r\n"), ImportAction::Ok),
            (format!("{line}\n{line}\n"), ImportAction::Conflict),
            (format!(" {line}\n"), ImportAction::Conflict),
            (
                format!("{line}\n@./ja-readability.md\n"),
                ImportAction::Conflict,
            ),
        ] {
            fs::write(&path, text).unwrap();
            let planned = plan(&rules, &target, &dirs, Some(temp.path())).unwrap();
            assert_eq!(planned.import_action(), expected);
            if expected == ImportAction::Conflict {
                assert!(apply(&planned, fixed_time()).is_err());
                assert!(!target.join(MARKDOWN).exists());
                assert!(!dirs.backups().exists());
            }
        }
        fs::write(&path, "# 設定").unwrap();
        let planned = plan(&rules, &target, &dirs, Some(temp.path())).unwrap();
        assert!(planned.diff().contains(&format!("+{line}\n")));
        let output = apply(&planned, fixed_time()).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("# 設定\n{line}\n")
        );
        assert_eq!(fs::read_to_string(&output.backups[0]).unwrap(), "# 設定");
    }

    #[test]
    fn does_not_apply_a_plan_after_the_approved_files_change() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = dirs(temp.path());
        let target = temp.path().join("example-claude");
        fs::create_dir_all(&target).unwrap();
        let planned = plan(&sample(), &target, &dirs, None).unwrap();
        fs::write(target.join(CLAUDE), "承認する前に更新した例\n").unwrap();
        assert!(apply(&planned, fixed_time()).is_err());
        assert!(!target.join(MARKDOWN).exists());
        assert!(!dirs.backups().exists());
        assert!(!dirs.state.exists());
    }

    #[test]
    fn a_failed_state_write_keeps_the_old_record_and_restores_outputs() {
        use std::os::unix::fs::PermissionsExt;
        if rustix::process::geteuid().is_root() {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let dirs = dirs(temp.path());
        let target = temp.path().join("example-claude");
        let mut rules = sample();
        apply(&plan(&rules, &target, &dirs, None).unwrap(), fixed_time()).unwrap();
        let old_record = fs::read(dirs.state.join("export.json")).unwrap();
        let old_markdown = fs::read(target.join(MARKDOWN)).unwrap();
        fs::write(target.join(CLAUDE), "# 設定").unwrap();
        rules.version += 1;
        let next = plan(&rules, &target, &dirs, None).unwrap();
        let permission = fs::metadata(&dirs.state).unwrap().permissions();
        fs::set_permissions(&dirs.state, fs::Permissions::from_mode(0o500)).unwrap();
        let result = apply(&next, fixed_time());
        fs::set_permissions(&dirs.state, permission).unwrap();
        assert!(result.is_err());
        assert_eq!(
            fs::read(dirs.state.join("export.json")).unwrap(),
            old_record
        );
        assert_eq!(fs::read(target.join(MARKDOWN)).unwrap(), old_markdown);
        assert_eq!(fs::read_to_string(target.join(CLAUDE)).unwrap(), "# 設定");
        assert_eq!(fs::read_dir(dirs.backups()).unwrap().count(), 2);
    }

    #[test]
    fn records_each_rule_on_its_findings_once_and_warns_about_unreadable_ids() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = dirs(temp.path());
        let target = temp.path().join("example-claude");
        let store = Findings::new(&dirs);
        let mut finding = Finding::new_draft(
            "2026-01-01-0042".into(),
            Source::Chat,
            Project {
                name: "example-app".into(),
                cwd: None,
                branch: None,
                extra: Extra::new(),
            },
            None,
            "`parseDate` は文字列を受け取る。".into(),
        );
        finding.applied_in.push(AppliedIn {
            rule: "R01".into(),
            rules_version: 1,
        });
        store.save(&finding).unwrap();
        let mut rules = sample();
        rules.rules[0].from = vec![
            finding.id.clone(),
            finding.id.clone(),
            "2026-01-01-0099".into(),
            "123456789é1234".into(),
        ];
        let output = apply(&plan(&rules, &target, &dirs, None).unwrap(), fixed_time()).unwrap();
        assert_eq!(output.warnings.len(), 2);
        assert!(
            output
                .warnings
                .iter()
                .any(|warning| warning.contains("2026-01-01-0099"))
        );
        let saved = store.load(&finding.id).unwrap();
        assert_eq!(
            saved.applied_in,
            [
                AppliedIn {
                    rule: "R01".into(),
                    rules_version: 1
                },
                AppliedIn {
                    rule: "R02".into(),
                    rules_version: 1
                },
            ]
        );
        let next = plan(&rules, &target, &dirs, None).unwrap();
        assert!(!next.has_writes());
        apply(&next, fixed_time()).unwrap();
        assert_eq!(store.load(&finding.id).unwrap(), saved);
    }
}
