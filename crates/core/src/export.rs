//! 書き出しの差分を作り、承認に使ったファイルの内容を確かめてから反映する。
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::fs;
use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::dirs::Dirs;
use crate::finding::{AppliedIn, Extra, Finding, Findings};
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
    #[serde(rename = "ja-readability.md", skip_serializing_if = "Option::is_none")]
    markdown: Option<ExportEntry>,
    #[serde(default)]
    destinations: BTreeMap<String, ExportEntry>,
    #[serde(flatten)]
    extra: Extra,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
struct ExportEntry {
    sha256: String,
    rules_version: u32,
    #[serde(flatten)]
    extra: Extra,
}

struct FilePlan {
    path: PathBuf,
    link_path: Option<PathBuf>,
    before: Option<Vec<u8>>,
    replacement: Option<Vec<u8>>,
}

impl FilePlan {
    fn recheck(&self) -> Result<()> {
        let target_changed = match &self.link_path {
            Some(link) => resolve_output(link)? != self.path,
            None => false,
        };
        ensure!(
            !target_changed && read_optional(&self.path)? == self.before,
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

/// `Plan::changes` の 1 ファイル分。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChange {
    pub path: PathBuf,
    /// 書き換え前の中身(新しく作るファイルは None)。
    pub before: Option<String>,
    pub after: String,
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
    warnings: Vec<String>,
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

    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// 書き換えるファイルごとの、前と後(画面の差分に使う)。変わらないファイルは含めない。
    pub fn changes(&self) -> Vec<FileChange> {
        [&self.markdown, &self.claude]
            .into_iter()
            .filter_map(|file| {
                let after = file.replacement.as_ref()?;
                (file.before.as_ref() != Some(after)).then(|| FileChange {
                    path: file.path.clone(),
                    before: file
                        .before
                        .as_ref()
                        .map(|bytes| String::from_utf8_lossy(bytes).into_owned()),
                    after: String::from_utf8_lossy(after).into_owned(),
                })
            })
            .collect()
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

fn normalize_dir(path: &Path) -> Result<PathBuf> {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                normalized.pop();
            }
            Component::CurDir => {}
            Component::Normal(name) => {
                normalized.push(name);
                match normalized.canonicalize() {
                    Ok(path) => normalized = path,
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("{} を解決できません", normalized.display()));
                    }
                }
            }
            root => normalized.push(root),
        }
    }
    Ok(normalized)
}

fn resolve_output(path: &Path) -> Result<PathBuf> {
    let parent = path
        .parent()
        .context("書き出し先に親フォルダーがありません")?;
    let name = path
        .file_name()
        .context("書き出し先にファイル名がありません")?;
    let path = normalize_dir(parent)?.join(name);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(path),
        Ok(metadata) if metadata.is_file() => Ok(path),
        Ok(metadata) if metadata.is_symlink() => {
            let target = path
                .canonicalize()
                .with_context(|| format!("{} のリンク先を解決できません", path.display()))?;
            ensure!(
                target.is_file(),
                "{} のリンク先は通常のファイルではありません",
                path.display()
            );
            Ok(target)
        }
        Ok(_) => bail!("{} は通常のファイルではありません", path.display()),
        Err(error) => Err(error).with_context(|| format!("{} を調べられません", path.display())),
    }
}

fn load_record(path: &Path) -> Result<(Option<Vec<u8>>, ExportRecord)> {
    let bytes = read_optional(path)?;
    let Some(contents) = &bytes else {
        return Ok((None, ExportRecord::default()));
    };
    let json: serde_json::Value = serde_json::from_slice(contents)?;
    ensure!(
        json.get(MARKDOWN).is_some() || json.get("destinations").is_some(),
        "書き出しの控えの形が合いません"
    );
    Ok((bytes, serde_json::from_value(json)?))
}

fn default_has_legacy_output(default_dir: Option<&Path>, current: &Path, hash: &str) -> bool {
    let Some(dir) = default_dir else {
        return false;
    };
    let Ok(path) = resolve_output(&dir.join(MARKDOWN)) else {
        // 既定の書き出し先を確認できなければ、旧形式の控えを残す。
        return true;
    };
    path != current
        && read_optional(&path).map_or(true, |bytes| {
            bytes.is_some_and(|bytes| sha256(&bytes) == hash)
        })
}

fn classify_imports(
    text: &str,
    expected: &str,
    claude_dir: &Path,
) -> (ImportAction, Option<(u8, usize)>) {
    let (mut exact, mut similar) = (0, false);
    let mut scan = |text: &str| {
        for token in import_tokens(text) {
            if !token.to_ascii_lowercase().contains("ja-readability") {
                continue;
            }
            let path = Path::new(&token[1..]);
            let same_absolute_path = path.is_absolute()
                && path.file_name().is_some_and(|name| name == MARKDOWN)
                && path
                    .parent()
                    .and_then(|parent| normalize_dir(parent).ok())
                    .as_deref()
                    == Some(claude_dir);
            if token == expected || same_absolute_path {
                exact += 1;
            } else {
                similar = true;
            }
        }
    };
    let mut fence = None;
    let mut start = 0;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        if let Some(marker @ (b'`' | b'~')) = trimmed.bytes().next() {
            let count = trimmed.bytes().take_while(|byte| *byte == marker).count();
            match fence {
                None if count >= 3 && (marker != b'`' || !trimmed[count..].contains('`')) => {
                    scan(&text[start..offset]);
                    fence = Some((marker, count));
                }
                Some((opening, width))
                    if marker == opening
                        && count >= width
                        && trimmed[count..].trim().is_empty() =>
                {
                    fence = None;
                    start = offset + line.len();
                }
                _ => {}
            }
        }
        offset += line.len();
    }
    if fence.is_none() {
        scan(&text[start..]);
    }
    let action = if similar || exact > 1 {
        ImportAction::Conflict
    } else if exact == 1 {
        ImportAction::Ok
    } else {
        ImportAction::Append
    };
    (action, fence)
}

fn import_tokens(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        while let Some(start) = text.find(['@', '`']) {
            text = &text[start..];
            if text.starts_with('@') {
                let end = text
                    .find(|ch: char| ch.is_whitespace() || ch == '`')
                    .unwrap_or(text.len());
                let (token, rest) = text.split_at(end);
                text = rest;
                return Some(token);
            }
            let width = text.bytes().take_while(|byte| *byte == b'`').count();
            text = &text[width..];
            let mut remainder = text;
            while let Some(start) = remainder.find('`') {
                remainder = &remainder[start..];
                let count = remainder.bytes().take_while(|byte| *byte == b'`').count();
                remainder = &remainder[count..];
                if count == width {
                    text = remainder;
                    break;
                }
            }
        }
        None
    })
}

pub fn plan(rules: &Rules, claude_dir: &Path, dirs: &Dirs, home: Option<&Path>) -> Result<Plan> {
    let default_dir = home.map(|home| home.join(".claude"));
    plan_with_default(rules, claude_dir, dirs, home, default_dir.as_deref())
}

pub fn plan_with_default(
    rules: &Rules,
    claude_dir: &Path,
    dirs: &Dirs,
    home: Option<&Path>,
    default_dir: Option<&Path>,
) -> Result<Plan> {
    rules.validate()?;
    let requested_dir = std::path::absolute(claude_dir)?;
    let claude_dir = normalize_dir(&requested_dir)?;
    let markdown_link = requested_dir.join(MARKDOWN);
    let claude_link = requested_dir.join(CLAUDE);
    let markdown_path = resolve_output(&markdown_link)?;
    let claude_path = resolve_output(&claude_link)?;
    let destination = markdown_path
        .to_str()
        .context("書き出し先は UTF-8 で指定してください")?;
    ensure!(
        markdown_path != claude_path,
        "ja-readability.md と CLAUDE.md の書き出し先が同じです"
    );
    let home_dir = home.and_then(|home| normalize_dir(&home.join(".claude")).ok());
    let import_path = claude_dir.join(MARKDOWN);
    let import_target = if home_dir.as_ref() == Some(&claude_dir) {
        "~/.claude/ja-readability.md"
    } else {
        import_path
            .to_str()
            .context("読み込み行に使うパスは UTF-8 で指定してください")?
    };
    ensure!(
        !import_target.contains(|ch: char| ch.is_whitespace() || ch == '`'),
        "読み込み行に使うパスには空白やバッククォートを入れられません"
    );
    let import_line = format!("@{import_target}");

    let state_path = dirs.state.join("export.json");
    let (state_before, mut state) =
        load_record(&state_path).context("export.json を別の名前に移してからやり直してください")?;
    let next = render_markdown(rules).into_bytes();
    let markdown_before = read_optional(&markdown_path)?;
    let old_hash = markdown_before.as_deref().map(sha256);
    let previous = state.destinations.get(destination);
    let old_dir_key = claude_dir.to_str();
    let directory_record = old_dir_key.filter(|_| previous.is_none()).filter(|key| {
        state
            .destinations
            .get(*key)
            .is_some_and(|entry| Some(&entry.sha256) == old_hash.as_ref())
    });
    let legacy = previous.is_none()
        && directory_record.is_none()
        && state.markdown.as_ref().is_some_and(|entry| {
            Some(&entry.sha256) == old_hash.as_ref()
                && !default_has_legacy_output(default_dir, &markdown_path, &entry.sha256)
        });
    let previous = previous
        .or_else(|| directory_record.and_then(|key| state.destinations.get(key)))
        .or_else(|| {
            if legacy {
                state.markdown.as_ref()
            } else {
                None
            }
        });
    let markdown_action = match &markdown_before {
        None => MarkdownAction::Create,
        Some(old) if *old == next => MarkdownAction::Unchanged,
        Some(_) if previous.is_some_and(|entry| Some(&entry.sha256) == old_hash.as_ref()) => {
            MarkdownAction::Replace
        }
        Some(_) => MarkdownAction::HandEdited,
    };
    let entry = ExportEntry {
        sha256: sha256(&next),
        rules_version: rules.version,
        extra: previous
            .map(|entry| entry.extra.clone())
            .unwrap_or_default(),
    };
    let state_replacement = if state.destinations.get(destination) == Some(&entry) {
        None
    } else {
        if let Some(key) = directory_record {
            state.destinations.remove(key);
        }
        if legacy {
            state.markdown = None;
        }
        state.destinations.insert(destination.to_owned(), entry);
        let mut bytes = serde_json::to_vec_pretty(&state)?;
        bytes.push(b'\n');
        Some(bytes)
    };
    let markdown = FilePlan {
        path: markdown_path,
        link_path: Some(markdown_link),
        before: markdown_before,
        replacement: (markdown_action != MarkdownAction::Unchanged).then_some(next),
    };

    let claude_before = read_optional(&claude_path)?;
    let before = claude_before.as_deref().unwrap_or_default();
    let (import_action, open_fence) =
        classify_imports(&String::from_utf8_lossy(before), &import_line, &claude_dir);
    let replacement = if import_action == ImportAction::Append {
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
        if let Some((marker, width)) = open_fence {
            appended.extend(std::iter::repeat_n(marker, width));
            appended.extend_from_slice(eol);
        }
        appended.extend_from_slice(import_line.as_bytes());
        appended.extend_from_slice(eol);
        Some(appended)
    } else {
        None
    };
    let claude = FilePlan {
        path: claude_path,
        link_path: Some(claude_link),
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
    let mut findings_need_update = false;
    let mut warnings = Vec::new();
    for (id, entries) in &applications {
        match load_referenced_finding(&findings, id) {
            Ok(finding) => {
                findings_need_update |= entries
                    .iter()
                    .any(|entry| !finding.applied_in.contains(entry))
            }
            Err(error) => warnings.push(finding_warning(id, &error)),
        }
    }
    Ok(Plan {
        markdown_action,
        import_action,
        import_line,
        markdown,
        claude,
        state: FilePlan {
            path: state_path,
            link_path: None,
            before: state_before,
            replacement: state_replacement,
        },
        dirs: dirs.clone(),
        applications,
        findings_need_update,
        warnings,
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
            let mut finding = load_referenced_finding(&findings, id)?;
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
            applied.warnings.push(finding_warning(id, &error));
        }
    }
    Ok(applied)
}

fn load_referenced_finding(findings: &Findings, id: &str) -> Result<Finding> {
    let finding = findings.load(id)?;
    ensure!(finding.id == id, "ファイル内の指摘の id が一致しません");
    Ok(finding)
}

fn finding_warning(id: &str, error: &anyhow::Error) -> String {
    format!("指摘 {id} に反映の記録を付けられませんでした: {error:#}")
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
    use crate::finding::{Project, Source};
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
        let created = first.changes();
        assert_eq!(created.len(), 2);
        assert!(created.iter().all(|change| change.before.is_none()));
        assert!(created[0].path.ends_with(MARKDOWN));
        assert_eq!(created[0].after, render_markdown(&rules));
        assert!(!target.exists());
        let output = apply(&first, fixed_time()).unwrap();
        assert_eq!(output.written.len(), 3);
        assert!(output.backups.is_empty());
        let unchanged = plan(&rules, &target, &dirs, Some(temp.path())).unwrap();
        assert_eq!(unchanged.markdown_action(), MarkdownAction::Unchanged);
        assert_eq!(unchanged.import_action(), ImportAction::Ok);
        assert!(!unchanged.has_writes());
        assert!(unchanged.diff().is_empty());
        assert!(unchanged.changes().is_empty());
        let original = fs::read(target.join(MARKDOWN)).unwrap();
        rules.version = 2;
        let next = plan(&rules, &target, &dirs, Some(temp.path())).unwrap();
        assert_eq!(next.markdown_action(), MarkdownAction::Replace);
        assert!(next.diff().contains("-<!-- ja-readability"));
        assert!(next.diff().contains("+<!-- ja-readability"));
        let replaced = next.changes();
        assert_eq!(replaced.len(), 1);
        assert_eq!(
            replaced[0].before.as_deref(),
            Some(String::from_utf8_lossy(&original).as_ref())
        );
        let output = apply(&next, fixed_time()).unwrap();
        assert_eq!(output.backups.len(), 1);
        assert_eq!(fs::read(&output.backups[0]).unwrap(), original);
        assert_eq!(
            fs::read_to_string(target.join(CLAUDE)).unwrap(),
            "@~/.claude/ja-readability.md\n"
        );
        let record: serde_json::Value =
            serde_json::from_slice(&fs::read(dirs.state.join("export.json")).unwrap()).unwrap();
        let markdown = target.join(MARKDOWN).canonicalize().unwrap();
        let entry = &record["destinations"][markdown.to_str().unwrap()];
        assert_eq!(entry["sha256"], sha256(render_markdown(&rules).as_bytes()));
        assert_eq!(entry["rulesVersion"], 2);
    }

    #[test]
    fn migrates_a_directory_keyed_record_to_the_markdown_path() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = dirs(temp.path());
        let target = temp.path().join("example-claude");
        let mut rules = sample();
        fs::create_dir_all(&dirs.state).unwrap();
        fs::create_dir(&target).unwrap();
        let old = render_markdown(&rules);
        fs::write(target.join(MARKDOWN), &old).unwrap();
        let directory = target.canonicalize().unwrap();
        let path = dirs.state.join("export.json");
        fs::write(&path, serde_json::json!({"destinations": {
            (directory.to_str().unwrap()): {"sha256": sha256(old.as_bytes()), "rulesVersion": 1, "example": true}
        }}).to_string()).unwrap();
        rules.version = 2;
        let update = plan(&rules, &target, &dirs, None).unwrap();
        assert_eq!(update.markdown_action(), MarkdownAction::Replace);
        apply(&update, fixed_time()).unwrap();
        let record = load_record(&path).unwrap().1;
        assert_eq!(record.destinations.len(), 1);
        let entry = &record.destinations[directory.join(MARKDOWN).to_str().unwrap()];
        assert_eq!(entry.rules_version, 2);
        assert_eq!(entry.extra["example"], true);
    }

    #[test]
    fn tracks_exports_to_each_normalized_directory() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = dirs(temp.path());
        let first = temp.path().join("example-first");
        let second = temp.path().join("example-second");
        let mut rules = sample();
        apply(&plan(&rules, &first, &dirs, None).unwrap(), fixed_time()).unwrap();
        rules.version = 2;
        apply(&plan(&rules, &second, &dirs, None).unwrap(), fixed_time()).unwrap();
        let second_before = fs::read(second.join(MARKDOWN)).unwrap();
        rules.version = 3;
        let update = plan(&rules, &first, &dirs, None).unwrap();
        assert_eq!(update.markdown_action(), MarkdownAction::Replace);
        assert_eq!(update.import_action(), ImportAction::Ok);
        apply(&update, fixed_time()).unwrap();
        assert_eq!(
            fs::read(first.join(MARKDOWN)).unwrap(),
            render_markdown(&rules).as_bytes()
        );
        assert_eq!(fs::read(second.join(MARKDOWN)).unwrap(), second_before);
    }

    #[test]
    fn migrates_a_legacy_record_and_preserves_its_extra_fields() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = dirs(temp.path());
        let target = temp.path().join(".claude");
        let other = temp.path().join("example-claude");
        let mut rules = sample();
        fs::create_dir_all(&target).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::create_dir_all(&dirs.state).unwrap();
        let old = render_markdown(&rules);
        fs::write(target.join(MARKDOWN), &old).unwrap();
        fs::write(other.join(MARKDOWN), &old).unwrap();
        let record_path = dirs.state.join("export.json");
        let old_state = serde_json::json!({
            (MARKDOWN): {"sha256": sha256(old.as_bytes()), "rulesVersion": 1, "exampleEntry": true},
            "exampleRoot": 1,
        });
        fs::write(&record_path, old_state.to_string()).unwrap();
        rules.version = 2;
        let other_plan = plan(&rules, &other, &dirs, Some(temp.path())).unwrap();
        assert_eq!(other_plan.markdown_action(), MarkdownAction::HandEdited);
        assert!(apply(&other_plan, fixed_time()).is_err());
        let update = plan(&rules, &target, &dirs, Some(temp.path())).unwrap();
        assert_eq!(update.markdown_action(), MarkdownAction::Replace);
        apply(&update, fixed_time()).unwrap();
        let saved: serde_json::Value =
            serde_json::from_slice(&fs::read(record_path).unwrap()).unwrap();
        let markdown = target.join(MARKDOWN).canonicalize().unwrap();
        let entry = &saved["destinations"][markdown.to_str().unwrap()];
        assert_eq!(saved["exampleRoot"], 1);
        assert_eq!(entry["exampleEntry"], true);
        assert_eq!(entry["rulesVersion"], 2);
    }

    #[test]
    fn repairs_the_record_after_markdown_was_written_without_it() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = dirs(temp.path());
        let target = temp.path().join("example-claude");
        let mut rules = sample();
        apply(&plan(&rules, &target, &dirs, None).unwrap(), fixed_time()).unwrap();
        rules.version = 2;
        fs::write(target.join(MARKDOWN), render_markdown(&rules)).unwrap();
        let repair = plan(&rules, &target, &dirs, None).unwrap();
        assert_eq!(repair.markdown_action(), MarkdownAction::Unchanged);
        assert!(repair.diff().is_empty());
        let applied = apply(&repair, fixed_time()).unwrap();
        assert_eq!(applied.written, [dirs.state.join("export.json")]);
        assert!(applied.backups.is_empty());
        assert!(!plan(&rules, &target, &dirs, None).unwrap().has_writes());
    }

    #[test]
    fn refuses_invalid_export_records_even_if_the_markdown_is_identical() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = dirs(temp.path());
        let target = temp.path().join("example-claude");
        let rules = sample();
        fs::create_dir_all(&dirs.state).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join(MARKDOWN), render_markdown(&rules)).unwrap();
        let path = dirs.state.join("export.json");
        for invalid in ["{", "{}", r#"{"destinations":{"example":{"sha256":1}}}"#] {
            fs::write(&path, invalid).unwrap();
            let error = plan(&rules, &target, &dirs, None)
                .err()
                .unwrap()
                .to_string();
            assert!(error.contains("export.json を別の名前に移してからやり直してください"));
            assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
        }
        fs::remove_file(&path).unwrap();
        fs::create_dir(&path).unwrap();
        let error = plan(&rules, &target, &dirs, None)
            .err()
            .unwrap()
            .to_string();
        assert!(error.contains("export.json を別の名前に移してからやり直してください"));
        assert!(!target.join(CLAUDE).exists());
    }

    #[test]
    fn refuses_untracked_and_edited_markdown_without_touching_other_files() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = dirs(temp.path());
        let target = temp.path().join("example-claude");
        fs::create_dir_all(&target).unwrap();
        let rules = sample();
        fs::write(target.join(MARKDOWN), "控えの無い例\n").unwrap();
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
        let line = format!(
            "@{}",
            target.canonicalize().unwrap().join(MARKDOWN).display()
        );
        for (text, expected) in [
            ("# 設定".into(), ImportAction::Append),
            (format!("{line}\r\n"), ImportAction::Ok),
            (format!("{line}\n{line}\n"), ImportAction::Conflict),
            (format!("    {line}\n"), ImportAction::Ok),
            (format!("- {line}\n"), ImportAction::Ok),
            (format!("読み込み {line} を追加。\n"), ImportAction::Ok),
            (format!("`{line}`\n"), ImportAction::Append),
            (format!("``例 ` {line} ``\n"), ImportAction::Append),
            (format!("```md\n{line}\n```\n"), ImportAction::Append),
            (format!("~~~\n{line}\n~~~\n{line}\n"), ImportAction::Ok),
            (
                format!("```\n{line}\n```\n@./ja-readability\n"),
                ImportAction::Conflict,
            ),
            (
                "ja-readability.md の説明です。".into(),
                ImportAction::Append,
            ),
            ("@./JA-READABILITY\n".into(), ImportAction::Conflict),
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
        fs::write(&path, "# ja-readability.md の説明").unwrap();
        let planned = plan(&rules, &target, &dirs, Some(temp.path())).unwrap();
        assert!(planned.diff().contains(&format!("+{line}\n")));
        let output = apply(&planned, fixed_time()).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("# ja-readability.md の説明\n{line}\n")
        );
        assert_eq!(
            fs::read_to_string(&output.backups[0]).unwrap(),
            "# ja-readability.md の説明"
        );
        fs::write(&path, format!("```{line}```\n")).unwrap();
        let inline = plan(&rules, &target, &dirs, None).unwrap();
        assert!(inline.diff().contains(&format!("+{line}\n")));
        assert!(!inline.diff().contains("+```\n"));
        fs::write(&path, format!("```md\n{line}")).unwrap();
        let planned = plan(&rules, &target, &dirs, None).unwrap();
        assert_eq!(planned.import_action(), ImportAction::Append);
        apply(&planned, fixed_time()).unwrap();
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            format!("```md\n{line}\n```\n{line}\n")
        );
        assert_eq!(
            plan(&rules, &target, &dirs, None).unwrap().import_action(),
            ImportAction::Ok
        );
    }

    #[cfg(unix)]
    #[test]
    fn updates_the_symlink_targets_and_backs_up_their_contents() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temp = tempfile::tempdir().unwrap();
        let dirs = dirs(temp.path());
        let target = temp.path().join("example-claude");
        let markdown = temp.path().join("example-rules.md");
        let claude = temp.path().join("example-config.md");
        let mut rules = sample();
        fs::create_dir_all(&target).unwrap();
        let old_markdown = render_markdown(&rules);
        fs::write(&markdown, &old_markdown).unwrap();
        fs::write(&claude, "# 設定\n").unwrap();
        fs::set_permissions(&markdown, fs::Permissions::from_mode(0o640)).unwrap();
        symlink("../example-rules.md", target.join(MARKDOWN)).unwrap();
        symlink(&claude, target.join(CLAUDE)).unwrap();
        apply(&plan(&rules, &target, &dirs, None).unwrap(), fixed_time()).unwrap();
        fs::write(&claude, "# 設定の更新\n").unwrap();
        rules.version = 2;
        let update = plan(&rules, &target, &dirs, None).unwrap();
        let applied = apply(&update, fixed_time()).unwrap();
        assert_eq!(applied.backups.len(), 2);
        assert_eq!(
            fs::read_to_string(&applied.backups[0]).unwrap(),
            old_markdown
        );
        assert_eq!(
            fs::read_to_string(&applied.backups[1]).unwrap(),
            "# 設定の更新\n"
        );
        assert_eq!(
            fs::read_to_string(&markdown).unwrap(),
            render_markdown(&rules)
        );
        assert_eq!(
            fs::read_to_string(&claude).unwrap(),
            format!(
                "# 設定の更新\n@{}\n",
                target.canonicalize().unwrap().join(MARKDOWN).display()
            )
        );
        assert_eq!(
            fs::metadata(markdown).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert!(target.join(MARKDOWN).is_symlink());
        assert!(target.join(CLAUDE).is_symlink());
    }

    #[cfg(unix)]
    #[test]
    fn shares_the_import_across_directory_aliases_and_the_record_across_file_links() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let dirs = dirs(temp.path());
        let first = temp.path().join("example-first");
        let alias = temp.path().join("example-alias");
        let second = temp.path().join("example-second");
        let mut rules = sample();
        fs::create_dir(&first).unwrap();
        fs::create_dir(&second).unwrap();
        symlink(&first, &alias).unwrap();
        apply(&plan(&rules, &alias, &dirs, None).unwrap(), fixed_time()).unwrap();
        let unchanged = plan(&rules, &first, &dirs, None).unwrap();
        assert_eq!(unchanged.import_action(), ImportAction::Ok);
        assert!(!unchanged.has_writes());
        // 前の版が別名のフォルダーで書いた読み込み行も同じパスとして数える。
        fs::write(
            first.join(CLAUDE),
            format!("@{}\n", alias.join(MARKDOWN).display()),
        )
        .unwrap();
        assert_eq!(
            plan(&rules, &first, &dirs, None).unwrap().import_action(),
            ImportAction::Ok
        );
        symlink(first.join(MARKDOWN), second.join(MARKDOWN)).unwrap();
        rules.version = 2;
        let via_link = plan(&rules, &second, &dirs, None).unwrap();
        assert_eq!(via_link.markdown_action(), MarkdownAction::Replace);
        apply(&via_link, fixed_time()).unwrap();
        assert!(!plan(&rules, &first, &dirs, None).unwrap().has_writes());
        let record = load_record(&dirs.state.join("export.json")).unwrap().1;
        assert_eq!(record.destinations.len(), 1);
        let markdown = first.join(MARKDOWN).canonicalize().unwrap();
        assert_eq!(
            record.destinations[markdown.to_str().unwrap()].rules_version,
            2
        );
    }

    #[cfg(unix)]
    #[test]
    fn refuses_symlinks_to_missing_files_and_directories() {
        use std::os::unix::fs::symlink;
        let temp = tempfile::tempdir().unwrap();
        let dirs = dirs(temp.path());
        let target = temp.path().join("example-claude");
        fs::create_dir_all(&target).unwrap();
        for name in [MARKDOWN, CLAUDE] {
            for destination in [
                temp.path().join("example-missing.md"),
                temp.path().to_owned(),
            ] {
                let link = target.join(name);
                symlink(destination, &link).unwrap();
                assert!(
                    plan(&sample(), &target, &dirs, None)
                        .err()
                        .unwrap()
                        .to_string()
                        .contains("リンク先")
                );
                assert!(link.is_symlink());
                fs::remove_file(link).unwrap();
            }
        }
        assert!(!dirs.state.exists());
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
        let wrong_id = "2026-01-01-0098";
        let wrong_path = dirs
            .findings()
            .join("2026")
            .join(format!("{wrong_id}.json"));
        fs::write(&wrong_path, serde_json::to_vec(&finding).unwrap()).unwrap();
        let wrong_before = fs::read(&wrong_path).unwrap();
        let mut rules = sample();
        rules.rules[0].from = vec![
            finding.id.clone(),
            finding.id.clone(),
            wrong_id.into(),
            "2026-01-01-0099".into(),
            "123456789é1234".into(),
        ];
        let planned = plan(&rules, &target, &dirs, None).unwrap();
        assert_eq!(planned.warnings().len(), 3);
        finding.project.name = "example-app-renamed".into();
        store.save(&finding).unwrap();
        let output = apply(&planned, fixed_time()).unwrap();
        assert_eq!(output.warnings, planned.warnings());
        assert_eq!(fs::read(&wrong_path).unwrap(), wrong_before);
        assert!(
            output
                .warnings
                .iter()
                .any(|warning| warning.contains("2026-01-01-0099"))
        );
        let saved = store.load(&finding.id).unwrap();
        assert_eq!(saved.project.name, "example-app-renamed");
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
        assert_eq!(next.warnings().len(), 3);
        apply(&next, fixed_time()).unwrap();
        assert_eq!(store.load(&finding.id).unwrap(), saved);
    }
}
