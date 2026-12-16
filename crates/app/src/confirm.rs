use anyhow::{Result, ensure};
use chrono::{DateTime, Local, SecondsFormat};
use ja_readability_core::finding::{Finding, Findings, Status};

use crate::{annotate::DraftComment, strings};

pub fn can_confirm(finding: &Finding) -> bool {
    finding.status == Status::Draft
        && finding
            .rounds
            .last()
            .is_some_and(|round| round.n >= 2 || !round.comments.is_empty())
}

pub enum Decision<'a> {
    Confirm {
        tags: &'a [String],
        /// Claude の案。届かなかったときは None。
        suggested: Option<&'a [String]>,
        note: &'a str,
    },
    Discard,
}

pub fn can_discard(finding: &Finding) -> bool {
    matches!(finding.status, Status::Draft | Status::Failed)
}

pub fn read_previewed(store: &Findings, previewed: &Finding) -> Result<Finding> {
    let current = store.load(&previewed.id)?;
    ensure!(
        current.rounds.last().map(|r| (r.n, &r.text))
            == previewed.rounds.last().map(|r| (r.n, &r.text)),
        strings::CONFIRM_CHANGED
    );
    Ok(current)
}

pub fn read_for_decision(
    store: &Findings,
    previewed: &Finding,
    decision: &Decision<'_>,
) -> Result<Finding> {
    let current = read_previewed(store, previewed)?;
    ensure!(
        !DraftComment::exists(&current),
        strings::CONFIRM_COMMENT_DRAFT
    );
    let allowed = match decision {
        Decision::Confirm { .. } => can_confirm(&current),
        Decision::Discard => can_discard(&current),
    };
    ensure!(allowed, strings::CONFIRM_CHANGED);
    Ok(current)
}

/// 本文がある下書きの破棄には確認が要る。確認待ちでは保存しない。
pub fn discard_comment_draft(
    store: &Findings,
    previewed: &Finding,
    confirmed: bool,
) -> Result<Option<Finding>> {
    let mut current = read_previewed(store, previewed)?;
    ensure!(
        can_discard(&current)
            && current.status == previewed.status
            && DraftComment::exists(previewed)
            && DraftComment::same_saved_draft(&current, previewed),
        strings::CONFIRM_CHANGED
    );
    if !confirmed && DraftComment::stored(&current).is_some_and(|draft| !draft.body.is_empty()) {
        return Ok(None);
    }
    DraftComment::clear(&mut current);
    store.save(&current)?;
    Ok(Some(current))
}

pub fn commit(
    store: &Findings,
    previewed: &Finding,
    decision: Decision<'_>,
    now: DateTime<Local>,
) -> Result<Finding> {
    let mut current = read_for_decision(store, previewed, &decision)?;
    match decision {
        Decision::Confirm {
            tags,
            suggested,
            note,
        } => {
            current.status = Status::Confirmed;
            current.confirmed_at = Some(now.to_rfc3339_opts(SecondsFormat::Secs, false));
            current.tags = tags.to_vec();
            current.suggested_tags = suggested.map(<[String]>::to_vec);
            let note = note.trim();
            current.note = (!note.is_empty()).then(|| note.to_owned());
        }
        Decision::Discard => current.status = Status::Discarded,
    }
    store.save(&current)?;
    Ok(current)
}

pub struct Tags {
    pub options: Vec<String>,
    /// 案を頼むときの候補。初期のタグと設定のタグだけで、指摘に残っていた古いタグは含まない。
    pub candidates: Vec<String>,
    pub selected: Vec<String>,
    /// ユーザーが押した候補。あとから届く案で上書きしない。
    touched: Vec<String>,
}

impl Tags {
    pub fn new(extra: &[String], existing: &[String]) -> Self {
        let mut options = Vec::new();
        let add = |options: &mut Vec<String>, tag: &str| {
            let tag = tag.trim();
            if !tag.is_empty() && !options.iter().any(|option| option == tag) {
                options.push(tag.to_owned());
            }
        };
        for tag in strings::INITIAL_TAGS
            .iter()
            .copied()
            .chain(extra.iter().map(String::as_str))
        {
            add(&mut options, tag);
        }
        let candidates = options.clone();
        for tag in existing {
            add(&mut options, tag);
        }
        let selected = options
            .iter()
            .filter(|option| existing.iter().any(|tag| tag.trim() == *option))
            .cloned()
            .collect();
        Self {
            options,
            candidates,
            selected,
            touched: Vec::new(),
        }
    }

    /// 案のタグを選ぶ。ユーザーがもう触ったタグは変えない。
    pub fn suggest(&mut self, suggested: &[String]) {
        for tag in &self.options {
            if suggested.contains(tag)
                && !self.touched.contains(tag)
                && !self.selected.contains(tag)
            {
                self.selected.push(tag.clone());
            }
        }
    }

    pub fn set(&mut self, index: usize, selected: bool) {
        let Some(tag) = self.options.get(index) else {
            return;
        };
        self.touched.push(tag.clone());
        self.selected.retain(|existing| existing != tag);
        if selected {
            self.selected.push(tag.clone());
        }
    }
}

pub struct Preview<'a> {
    pub id: &'a str,
    pub rounds: usize,
    pub comments: usize,
    pub tags: &'a [String],
    pub note: &'a str,
    pub has_comment_draft: bool,
}

impl<'a> Preview<'a> {
    pub fn new(finding: &'a Finding, tags: &'a [String], note: &'a str) -> Self {
        Self {
            id: &finding.id,
            rounds: finding.rounds.len(),
            comments: finding
                .rounds
                .iter()
                .map(|round| round.comments.len())
                .sum(),
            tags,
            note,
            has_comment_draft: DraftComment::exists(finding),
        }
    }
}

pub fn unknown_count(text: &str) -> usize {
    text.replace("〔要確認：", "〔要確認:")
        .split("〔要確認:")
        .skip(1)
        .filter(|part| {
            part.split_once('〕')
                .is_some_and(|(label, _)| !label.trim().is_empty())
        })
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::examples::{annotation, temporary_dirs};

    #[test]
    fn draft_requires_a_rewrite_or_a_comment() {
        let mut finding = annotation();
        assert!(can_confirm(&finding));
        finding.rounds.truncate(1);
        assert!(can_confirm(&finding));
        finding.rounds[0].comments.clear();
        assert!(!can_confirm(&finding));
        finding = annotation();
        for status in [
            Status::Generating,
            Status::Failed,
            Status::Confirmed,
            Status::Discarded,
        ] {
            finding.status = status;
            assert!(!can_confirm(&finding));
        }
    }

    #[test]
    fn toggles_configured_and_existing_tags_without_duplicates() {
        let mut tags = Tags::new(
            &["用語".into(), "構成".into(), " 用語 ".into(), " ".into()],
            &["旧タグ".into(), "構成".into()],
        );
        assert_eq!(&tags.options[7..], ["用語", "旧タグ"]);
        assert_eq!(&tags.candidates[7..], ["用語"]);
        assert_eq!(tags.selected, ["構成", "旧タグ"]);
        tags.set(7, true);
        tags.set(7, true);
        tags.set(5, false);
        assert_eq!(tags.selected, ["旧タグ", "用語"]);
    }

    #[test]
    fn a_late_suggestion_keeps_what_the_user_already_chose() {
        let mut tags = Tags::new(&[], &[]);
        tags.set(0, true);
        tags.set(1, true);
        tags.set(1, false);
        tags.suggest(&[
            "指示語".into(),
            "主語省略".into(),
            "長文".into(),
            "候補の外".into(),
        ]);
        assert_eq!(tags.selected, ["指示語", "長文"]);
    }

    #[test]
    fn previews_all_comments_and_counts_complete_unknown_markers() {
        let finding = annotation();
        let tags = vec!["指示語".into()];
        let preview = Preview::new(&finding, &tags, "例を補う");
        assert_eq!(
            (preview.id, preview.rounds, preview.comments),
            (finding.id.as_str(), 2, 3)
        );
        assert_eq!(preview.tags, tags);
        assert_eq!(preview.note, "例を補う");
        assert_eq!(
            unknown_count(
                "〔要確認: 〕〔要確認:関数名〕\n〔要確認：入力〕〔要確認： 〕〔要確認：詳細〕〔要確認:未完"
            ),
            3
        );
    }

    #[test]
    fn commit_rereads_disk_preserves_unrelated_edits_and_rejects_duplicate() {
        let temp = tempfile::tempdir().unwrap();
        let store = Findings::new(&temporary_dirs(temp.path()));
        let previewed = annotation();
        let mut current = previewed.clone();
        current.extra.insert("example".into(), true.into());
        current.rounds[0].comments[0].body = "空の入力例が必要です。".into();
        store.save(&current).unwrap();
        let tags = ["指示語".into(), "用語".into()];
        let now = Local::now();
        let suggested = ["指示語".into(), "長文".into()];
        let decision = || Decision::Confirm {
            tags: &tags,
            suggested: Some(&suggested),
            note: " \n一行目\n二行目　\n",
        };
        let confirmed = commit(&store, &previewed, decision(), now).unwrap();
        assert_eq!(confirmed.status, Status::Confirmed);
        assert_eq!(confirmed.tags, tags);
        assert_eq!(
            confirmed.suggested_tags.as_deref(),
            Some(suggested.as_slice())
        );
        assert_eq!(confirmed.note.as_deref(), Some("一行目\n二行目"));
        assert_eq!(
            confirmed.confirmed_at,
            Some(now.to_rfc3339_opts(SecondsFormat::Secs, false))
        );
        assert_eq!(confirmed.rounds, current.rounds);
        assert_eq!(confirmed.extra, current.extra);
        assert!(commit(&store, &previewed, decision(), now).is_err());
        assert_eq!(store.load(&confirmed.id).unwrap(), confirmed);
    }

    #[test]
    fn commit_requires_the_same_last_round_that_was_previewed() {
        let temp = tempfile::tempdir().unwrap();
        let store = Findings::new(&temporary_dirs(temp.path()));
        let previewed = annotation();
        let mut current = previewed.clone();
        current.rounds.last_mut().unwrap().text = "parseDate の新しい戻り値です。".into();
        store.save(&current).unwrap();
        for decision in [
            Decision::Confirm {
                tags: &[],
                suggested: None,
                note: "",
            },
            Decision::Discard,
        ] {
            assert_eq!(
                commit(&store, &previewed, decision, Local::now())
                    .unwrap_err()
                    .to_string(),
                strings::CONFIRM_CHANGED,
            );
        }
        assert_eq!(store.load(&previewed.id).unwrap(), current);
    }

    #[test]
    fn discarding_a_saved_draft_preserves_a_draft_that_was_replaced() {
        let temp = tempfile::tempdir().unwrap();
        let store = Findings::new(&temporary_dirs(temp.path()));
        let mut previewed = annotation();
        previewed
            .extra
            .insert("draftComment".into(), "古い形式".into());
        let mut current = previewed.clone();
        current
            .extra
            .insert("draftComment".into(), "別の下書き".into());
        store.save(&current).unwrap();
        assert_eq!(
            discard_comment_draft(&store, &previewed, true)
                .unwrap_err()
                .to_string(),
            strings::CONFIRM_CHANGED,
        );
        assert_eq!(store.load(&previewed.id).unwrap(), current);
    }

    #[test]
    fn both_decisions_recheck_for_an_unsent_comment() {
        use ja_readability_core::finding::Range;

        let temp = tempfile::tempdir().unwrap();
        let store = Findings::new(&temporary_dirs(temp.path()));
        let previewed = annotation();
        let mut current = previewed.clone();
        DraftComment {
            range: Range { start: 2, end: 11 },
            body: "入力の例を補ってください。".into(),
            round: 2,
            comment_id: None,
        }
        .save(&mut current)
        .unwrap();
        store.save(&current).unwrap();
        assert!(Preview::new(&current, &[], "").has_comment_draft);
        for decision in [
            Decision::Confirm {
                tags: &[],
                suggested: None,
                note: "",
            },
            Decision::Discard,
        ] {
            assert_eq!(
                commit(&store, &previewed, decision, Local::now())
                    .unwrap_err()
                    .to_string(),
                strings::CONFIRM_COMMENT_DRAFT
            );
            assert_eq!(store.load(&previewed.id).unwrap(), current);
        }
    }

    #[test]
    fn discards_empty_drafts_and_failed_findings_but_leaves_other_statuses() {
        let temp = tempfile::tempdir().unwrap();
        let store = Findings::new(&temporary_dirs(temp.path()));
        let mut finding = annotation();
        finding.rounds.clear();
        for status in [
            Status::Draft,
            Status::Failed,
            Status::Generating,
            Status::Confirmed,
            Status::Discarded,
        ] {
            finding.status = status;
            store.save(&finding).unwrap();
            let result = commit(&store, &finding, Decision::Discard, Local::now());
            if matches!(status, Status::Draft | Status::Failed) {
                assert_eq!(result.unwrap().status, Status::Discarded);
            } else {
                assert!(result.is_err(), "{status:?}");
                assert_eq!(store.load(&finding.id).unwrap(), finding);
            }
        }
    }
}
