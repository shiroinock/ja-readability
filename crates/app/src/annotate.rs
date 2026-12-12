use anyhow::{Context as _, Result};
use ja_readability_core::finding::{Finding, Quote, Range, Status};
use serde::{Deserialize, Serialize};

const DRAFT: &str = "draftComment";
const LAST_COMMENT_NUMBER: &str = "lastCommentNumber";
const CONTEXT_CHARS: usize = 32;

pub fn quote(text: &str, range: &Range) -> Option<Quote> {
    let exact = text.get(range.start..range.end)?;
    if exact.is_empty() {
        return None;
    }
    let before = &text[..range.start];
    let after = &text[range.end..];
    let prefix = before
        .char_indices()
        .rev()
        .nth(CONTEXT_CHARS - 1)
        .map_or(before, |(start, _)| &before[start..]);
    let suffix = after
        .char_indices()
        .nth(CONTEXT_CHARS)
        .map_or(after, |(end, _)| &after[..end]);
    Some(Quote {
        exact: exact.into(),
        prefix: prefix.into(),
        suffix: suffix.into(),
    })
}

pub fn resolve(text: &str, range: &Range, quote: &Quote) -> Option<std::ops::Range<usize>> {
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

pub fn can_comment(finding: &Finding, round: usize) -> bool {
    comments_open(finding) && finding.rounds.len().checked_sub(1) == Some(round)
}

fn comments_open(finding: &Finding) -> bool {
    matches!(
        finding.status,
        Status::Draft | Status::Generating | Status::Failed
    )
}

pub fn can_edit(finding: &Finding, round: usize, id: &str) -> bool {
    can_comment(finding, round)
        && finding.rounds[round]
            .comments
            .iter()
            .any(|comment| comment.id == id)
}

pub fn next_comment_id(finding: &mut Finding) -> Result<String> {
    let saved = finding
        .extra
        .get(LAST_COMMENT_NUMBER)
        .and_then(serde_json::Value::as_u64);
    let number = finding
        .rounds
        .iter()
        .flat_map(|round| &round.comments)
        .filter_map(|comment| comment.id.strip_prefix('c')?.parse::<u64>().ok())
        .chain(saved)
        .max()
        .unwrap_or_default()
        .checked_add(1)
        .context(crate::strings::COMMENT_NUMBER_FULL)?;
    finding
        .extra
        .insert(LAST_COMMENT_NUMBER.into(), number.into());
    Ok(format!("c{number}"))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DraftComment {
    pub range: Range,
    pub body: String,
    pub round: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_id: Option<String>,
}

impl DraftComment {
    pub fn exists(finding: &Finding) -> bool {
        finding.extra.contains_key(DRAFT)
    }

    pub fn same_saved_draft(left: &Finding, right: &Finding) -> bool {
        left.extra.get(DRAFT) == right.extra.get(DRAFT)
    }

    pub fn stored(finding: &Finding) -> Option<Self> {
        serde_json::from_value(finding.extra.get(DRAFT)?.clone()).ok()
    }

    pub fn restore(finding: &Finding, index: usize) -> Option<Self> {
        let draft = Self::stored(finding)?;
        let round = finding.rounds.get(index)?;
        if !comments_open(finding) || draft.round != round.n {
            return None;
        }
        if let Some(id) = &draft.comment_id {
            round
                .comments
                .iter()
                .any(|comment| &comment.id == id)
                .then_some(draft)
        } else {
            quote(&round.text, &draft.range).map(|_| draft)
        }
    }

    pub fn for_editor(finding: &Finding, index: usize) -> Option<Self> {
        let draft = Self::restore(finding, index)?;
        (draft.comment_id.is_some() || index + 1 == finding.rounds.len()).then_some(draft)
    }

    pub fn move_to_latest(&mut self, finding: &Finding) {
        let Some(target) = finding.rounds.last() else {
            return;
        };
        if self.comment_id.is_some() || self.round == target.n {
            return;
        }
        let relocated = finding
            .rounds
            .iter()
            .find(|round| round.n == self.round)
            .and_then(|source| quote(&source.text, &self.range))
            .and_then(|quote| {
                let range = resolve(&target.text, &self.range, &quote)?;
                let prefix_matches =
                    !quote.prefix.is_empty() && target.text[..range.start].ends_with(&quote.prefix);
                let suffix_matches =
                    !quote.suffix.is_empty() && target.text[range.end..].starts_with(&quote.suffix);
                (prefix_matches || suffix_matches).then_some(range)
            });
        if let Some(range) = relocated {
            self.round = target.n;
            self.range = Range {
                start: range.start,
                end: range.end,
            };
        }
    }

    pub fn relocate_saved(finding: &mut Finding) -> Result<()> {
        if let Some(draft) = Self::relocated(finding) {
            draft.save(finding)?;
        }
        Ok(())
    }

    pub fn relocated(finding: &Finding) -> Option<Self> {
        let mut draft = Self::stored(finding)?;
        let from = draft.round;
        draft.move_to_latest(finding);
        (draft.round != from).then_some(draft)
    }

    pub fn save(&self, finding: &mut Finding) -> Result<()> {
        finding
            .extra
            .insert(DRAFT.into(), serde_json::to_value(self)?);
        Ok(())
    }

    pub fn clear(finding: &mut Finding) {
        finding.extra.remove(DRAFT);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ja_readability_core::finding::{Comment, Source};

    #[test]
    fn quotes_use_byte_ranges_and_32_characters_of_context() {
        let before = "あ".repeat(33);
        let after = "📅".repeat(33);
        let text = format!("{before}日付{after}");
        let range = Range {
            start: before.len(),
            end: before.len() + "日付".len(),
        };
        let excerpt = quote(&text, &range).unwrap();
        assert_eq!(excerpt.exact, "日付");
        assert_eq!(excerpt.prefix, "あ".repeat(32));
        assert_eq!(excerpt.suffix, "📅".repeat(32));
        assert!(
            quote(
                &text,
                &Range {
                    start: range.start + 1,
                    end: range.end
                }
            )
            .is_none()
        );
        assert!(
            quote(
                &text,
                &Range {
                    start: range.start,
                    end: range.start
                }
            )
            .is_none()
        );
    }

    #[test]
    fn relocated_quotes_require_a_unique_best_match() {
        let original = "前📅日付の例";
        let start = "前📅".len();
        let range = Range {
            start,
            end: start + "日付".len(),
        };
        let excerpt = quote(original, &range).unwrap();
        assert_eq!(resolve(original, &range, &excerpt), Some(start..range.end));
        let changed = format!("📌 日付の控え。{original}");
        let relocated = resolve(&changed, &range, &excerpt).unwrap();
        assert_eq!(relocated.start, changed.rfind("日付").unwrap());
        assert_eq!(&changed[relocated], "日付");
        assert_eq!(resolve("日付、日付", &range, &excerpt), None);
        assert_eq!(resolve("なし", &range, &excerpt), None);
        let overlapping = Quote {
            exact: "日日".into(),
            prefix: String::new(),
            suffix: String::new(),
        };
        assert_eq!(
            resolve("日日日", &Range { start: 1, end: 7 }, &overlapping),
            None
        );
    }

    #[test]
    fn a_new_draft_moves_only_when_the_quote_has_matching_context() {
        let mut finding = crate::examples::finding(
            "2026-01-01-0001",
            Status::Draft,
            Source::Chat,
            "example-app",
            "入力の日付を検査する",
        );
        let start = "入力の".len();
        let draft = DraftComment {
            range: Range {
                start,
                end: start + "日付".len(),
            },
            body: "入力例を補う".into(),
            round: 1,
            comment_id: None,
        };
        draft.save(&mut finding).unwrap();
        let mut latest = finding.rounds[0].clone();
        latest.n = 2;
        latest.text = "出力の日付を表示する".into();
        finding.rounds.push(latest);
        DraftComment::relocate_saved(&mut finding).unwrap();
        assert_eq!(DraftComment::stored(&finding), Some(draft.clone()));

        finding.rounds[1].text = "出力の日付を検査する".into();
        DraftComment::relocate_saved(&mut finding).unwrap();
        let moved = DraftComment::restore(&finding, 1).unwrap();
        assert_eq!(moved.round, 2);
        assert_eq!(moved.body, draft.body);
        assert_eq!(
            &finding.rounds[1].text[moved.range.start..moved.range.end],
            "日付"
        );
    }

    #[test]
    fn drafts_round_trip_and_only_the_latest_draft_round_is_editable() {
        let mut finding = crate::examples::finding(
            "2026-01-01-0001",
            Status::Draft,
            Source::Chat,
            "example-app",
            "日付📅",
        );
        let draft = DraftComment {
            range: Range {
                start: 0,
                end: "日付".len(),
            },
            body: "書きかけ".into(),
            round: 1,
            comment_id: None,
        };
        draft.save(&mut finding).unwrap();
        assert_eq!(
            finding.extra[DRAFT],
            serde_json::json!({
                "range": {"start": 0, "end": "日付".len()}, "body": "書きかけ", "round": 1
            })
        );
        let data = serde_json::to_value(&finding).unwrap();
        finding = serde_json::from_value(data).unwrap();
        assert_eq!(DraftComment::restore(&finding, 0), Some(draft.clone()));
        finding
            .extra
            .get_mut(DRAFT)
            .unwrap()
            .as_object_mut()
            .unwrap()
            .remove("round");
        assert!(DraftComment::restore(&finding, 0).is_none());
        draft.save(&mut finding).unwrap();
        finding.rounds[0].comments.push(Comment {
            id: "c7".into(),
            range: draft.range.clone(),
            quote: quote(&finding.original, &draft.range).unwrap(),
            body: "日付の例がほしい".into(),
            created_at: "2026-01-01T10:00:00+09:00".into(),
            extra: Default::default(),
        });
        assert!(can_edit(&finding, 0, "c7"));
        assert!(!can_edit(&finding, 0, "c8"));
        let mut next = finding.rounds[0].clone();
        next.n = 2;
        next.comments.clear();
        finding.rounds.push(next);
        assert!(!can_edit(&finding, 0, "c7"));
        assert!(can_comment(&finding, 1));
        assert!(DraftComment::restore(&finding, 1).is_none());
        assert_eq!(next_comment_id(&mut finding).unwrap(), "c8");
        assert_eq!(next_comment_id(&mut finding).unwrap(), "c9");
        finding.status = Status::Generating;
        assert!(can_comment(&finding, 1));
        finding.status = Status::Failed;
        assert!(can_comment(&finding, 1));
        DraftComment::clear(&mut finding);
        assert!(!finding.extra.contains_key(DRAFT));
    }
}
