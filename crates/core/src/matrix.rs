//! ルールと例の組を検査し、後から画面でも読める表にする。
use std::collections::HashSet;
use std::ops::Range;

use serde::{Deserialize, Serialize};

use crate::check::{Check, Hit, Outcome};
use crate::finding::{Comment, Findings, Status, resolve_quote};
use crate::rules::{Rule, Rules};

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MatrixReport {
    pub examples: Vec<Example>,
    pub rules: Vec<RuleReport>,
    pub failures: Vec<Failure>,
    #[serde(default)]
    pub skipped_finding_examples: usize,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Example {
    pub rule_id: String,
    pub good: bool,
    pub text: String,
    pub finding: Option<ExampleSource>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExampleSource {
    pub finding_id: String,
    pub comment_id: String,
}

#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
pub struct Tally {
    pub hits: usize,
    pub total: usize,
}

impl Tally {
    fn record(&mut self, hit: bool) {
        self.hits += usize::from(hit);
        self.total += 1;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum CheckStatus {
    Checked,
    Unchecked,
    /// 古い報告を読むために残す。いまは作らない。
    Unsupported,
    Unavailable,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuleReport {
    pub rule_id: String,
    pub check: Option<String>,
    pub status: CheckStatus,
    pub reason: Option<String>,
    /// examples と同じ並び。
    pub outcomes: Vec<Outcome>,
    pub own_bad_hit: Option<bool>,
    pub own_good_clean: Option<bool>,
    pub finding_bad: Tally,
    pub finding_good_false_positives: usize,
    pub accuracy: Tally,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Failure {
    /// examples の添字。
    pub example: usize,
    pub rule_id: String,
    pub check: String,
    /// 悪い例を見逃した場合は空。
    pub hits: Vec<Hit>,
}

pub fn run(
    rules: &Rules,
    findings: &Findings,
    mut evaluate: impl FnMut(&Rule, &Check, &str) -> Outcome,
) -> MatrixReport {
    let (examples, own_examples, skipped_finding_examples) = collect_examples(rules, findings);
    let mut report = MatrixReport {
        examples,
        rules: Vec::new(),
        failures: Vec::new(),
        skipped_finding_examples,
    };
    let mut good_clean = vec![None; report.examples.len()];
    for (rule, &(bad_index, good_index)) in rules.rules.iter().zip(&own_examples) {
        let check = Check::parse(rule.check.as_ref());
        let (status, reason) = match &check {
            Check::Unchecked(reason) => (CheckStatus::Unchecked, Some(reason.clone())),
            _ => (CheckStatus::Checked, None),
        };
        let mut row = RuleReport {
            rule_id: rule.id.clone(),
            check: check.name().map(str::to_owned),
            status,
            reason,
            outcomes: Vec::with_capacity(report.examples.len()),
            own_bad_hit: None,
            own_good_clean: None,
            finding_bad: Tally::default(),
            finding_good_false_positives: 0,
            accuracy: Tally::default(),
        };
        // textlint を止める理由があるときも、ルール自身の例は先に両方試す。
        let mut own_textlint = if matches!(check, Check::Textlint { .. }) {
            [bad_index, good_index]
                .map(|index| Some(evaluate(rule, &check, &report.examples[index].text)))
        } else {
            [None, None]
        };
        let mut unavailable = own_textlint.iter().flatten().find_map(|outcome| {
            if let Outcome::Unavailable(reason) = outcome {
                Some(reason.clone())
            } else {
                None
            }
        });
        for (index, example) in report.examples.iter().enumerate() {
            // LLM の判定は、他のルールの悪い例を聞かない(結果を使わず、呼び出しが増えるだけ)。
            if matches!(check, Check::Llm) && !example.good && example.rule_id != rule.id {
                row.outcomes
                    .push(Outcome::Skipped("他のルールの悪い例は判定しない".into()));
                continue;
            }
            let own = if index == bad_index {
                own_textlint[0].take()
            } else if index == good_index {
                own_textlint[1].take()
            } else {
                None
            };
            let outcome = own.unwrap_or_else(|| match (&check, &unavailable) {
                (Check::Unchecked(_), _) => {
                    Outcome::Skipped(row.reason.clone().expect("未実行の理由"))
                }
                (Check::Textlint { .. }, Some(reason)) => Outcome::Skipped(reason.clone()),
                _ => evaluate(rule, &check, &example.text),
            });
            let outcome = match outcome {
                Outcome::Unavailable(reason) => {
                    unavailable.get_or_insert_with(|| reason.clone());
                    Outcome::Skipped(reason)
                }
                outcome => outcome,
            };
            match &outcome {
                Outcome::Hits(hits) => {
                    let hit = !hits.is_empty();
                    let own = example.rule_id == rule.id;
                    if index == bad_index {
                        row.own_bad_hit = Some(hit);
                    }
                    if example.good {
                        good_clean[index] = Some(good_clean[index].unwrap_or(true) && !hit);
                        if example.finding.is_some() && hit {
                            row.finding_good_false_positives += 1;
                        }
                    } else if own {
                        row.accuracy.record(hit);
                        if example.finding.is_some() {
                            row.finding_bad.record(hit);
                        }
                    }
                    if (example.good && hit) || (!example.good && own && !hit) {
                        report.failures.push(Failure {
                            example: index,
                            rule_id: rule.id.clone(),
                            check: check.name().expect("実行した検査名").into(),
                            hits: hits.clone(),
                        });
                    }
                }
                Outcome::Skipped(reason) if row.status == CheckStatus::Checked => {
                    row.status = CheckStatus::Unavailable;
                    row.reason = Some(reason.clone());
                }
                Outcome::Skipped(_) => {}
                Outcome::Unavailable(_) => unreachable!("未実行の理由に変換済み"),
            }
            row.outcomes.push(outcome);
        }
        report.rules.push(row);
    }
    for (row, (_, good_index)) in report.rules.iter_mut().zip(own_examples) {
        row.own_good_clean = good_clean[good_index];
    }
    report
}

/// LLM の判定に聞く本文: ルールごとに、自分の悪い例とすべての良い例。
pub fn llm_inputs(rules: &Rules, findings: &Findings) -> Vec<(String, Vec<String>)> {
    let (examples, _, _) = collect_examples(rules, findings);
    rules
        .rules
        .iter()
        .filter(|rule| matches!(Check::parse(rule.check.as_ref()), Check::Llm))
        .map(|rule| {
            let texts = examples
                .iter()
                .filter(|example| example.good || example.rule_id == rule.id)
                .map(|example| example.text.clone())
                .collect();
            (rule.id.clone(), texts)
        })
        .collect()
}

fn collect_examples(
    rules: &Rules,
    findings: &Findings,
) -> (Vec<Example>, Vec<(usize, usize)>, usize) {
    let mut examples = Vec::new();
    let mut own = Vec::new();
    let mut skipped = 0;
    for rule in &rules.rules {
        let bad_index = examples.len();
        add_pair(&mut examples, &rule.id, &rule.bad, &rule.good, None);
        own.push((bad_index, bad_index + 1));
        for example in &rule.test_examples {
            add_pair(&mut examples, &rule.id, &example.bad, &example.good, None);
        }
        let mut seen = HashSet::new();
        for id in rule.from.iter().filter(|id| seen.insert(id.as_str())) {
            let Ok(finding) = findings.load(id) else {
                continue;
            };
            if finding.id != *id || finding.status != Status::Confirmed {
                continue;
            }
            let (Some(first), Some(last)) = (finding.rounds.first(), finding.rounds.last()) else {
                continue;
            };
            if finding.rounds.len() < 2 {
                skipped += first.comments.len();
                continue;
            }
            for comment in &first.comments {
                let good = rewritten_range(comment, &first.text, &last.text)
                    .map(|range| &last.text[range])
                    .filter(|text| *text != comment.quote.exact);
                let Some(good) = good else {
                    skipped += 1;
                    continue;
                };
                add_pair(
                    &mut examples,
                    &rule.id,
                    &comment.quote.exact,
                    good,
                    Some(ExampleSource {
                        finding_id: id.clone(),
                        comment_id: comment.id.clone(),
                    }),
                );
            }
        }
    }
    (examples, own, skipped)
}

fn add_pair(
    examples: &mut Vec<Example>,
    rule_id: &str,
    bad: &str,
    good: &str,
    finding: Option<ExampleSource>,
) {
    for (good, text) in [(false, bad), (true, good)] {
        examples.push(Example {
            rule_id: rule_id.into(),
            good,
            text: text.into(),
            finding: finding.clone(),
        });
    }
}

fn rewritten_range(comment: &Comment, first: &str, last: &str) -> Option<Range<usize>> {
    let quote = &comment.quote;
    if quote.exact.is_empty()
        || first.get(comment.range.start..comment.range.end) != Some(&quote.exact)
    {
        return None;
    }
    if let Some(range) = resolve_quote(last, &comment.range, quote)
        && last[..range.start].ends_with(&quote.prefix)
        && last[range.end..].starts_with(&quote.suffix)
    {
        return Some(range);
    }
    // 引用が書き換わったら、前後の文脈に挟まれた一意の範囲を使う。
    let before = if quote.prefix.is_empty() {
        (comment.range.start == 0).then_some(0)
    } else {
        unique_match(last, &quote.prefix).map(|start| start + quote.prefix.len())
    }?;
    let after = if quote.suffix.is_empty() {
        (comment.range.end == first.len()).then_some(last.len())
    } else {
        unique_match(last, &quote.suffix)
    }?;
    (before <= after).then_some(before..after)
}

fn unique_match(text: &str, anchor: &str) -> Option<usize> {
    let start = text.find(anchor)?;
    let next = start + anchor.chars().next()?.len_utf8();
    (!text[next..].contains(anchor)).then_some(start)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::{Builtin, Hit};
    use crate::config::ChecksConfig;
    use crate::finding::{Extra, Finding, Project, Quote, Range as FindingRange, Round, Source};
    use crate::rules::tests::{dirs, sample};
    use serde_json::json;

    #[test]
    fn tests_all_good_examples_only_requires_the_own_bad_example_and_keeps_skips() {
        let temp = tempfile::tempdir().unwrap();
        let findings = Findings::new(&dirs(temp.path()));
        let mut rules = sample();
        rules.rules[0].check = Some(json!({"kind":"builtin","name":"english-outside-code"}));
        rules.rules[0].bad = "parseDate を使う。".into();
        rules.rules[0].good = "「入力、形式」を書く。".into();
        rules.rules[0].id = "R01".into();
        let mut comma = rules.rules[0].clone();
        comma.id = "R02".into();
        comma.bad = "読点のない文。".into();
        rules.rules.push(comma);
        rules.rules[1].check =
            Some(json!({"kind":"builtin","name":"comma-count","options":{"max":0}}));
        rules.rules[1].good = "example".into();
        let mut llm = rules.rules[0].clone();
        llm.id = "R03".into();
        llm.good = "日本語。".into();
        llm.check = Some(json!({"kind":"llm"}));
        let mut unavailable = llm.clone();
        unavailable.id = "R04".into();
        unavailable.check = Some(json!({"kind":"textlint","rule":"prh"}));
        rules.rules.extend([llm, unavailable]);
        let mut textlint_calls = 0;
        let mut llm_texts = Vec::new();
        let report = run(&rules, &findings, |rule, check, text| match check {
            Check::Builtin(check) => {
                Outcome::Hits(crate::checks::run(check, text, &ChecksConfig::default()))
            }
            Check::Textlint { .. } => {
                textlint_calls += 1;
                Outcome::Unavailable("実行できない例".into())
            }
            Check::Llm => {
                llm_texts.push(text.to_owned());
                // 自分の悪い例だけ当てる。
                let hits = (text == rule.bad)
                    .then(|| Hit {
                        start: 0,
                        end: text.len(),
                        message: "例".into(),
                    })
                    .into_iter()
                    .collect();
                Outcome::Hits(hits)
            }
            _ => panic!("未対応の検査が呼び出されました"),
        });
        assert_eq!(report.rules[0].own_bad_hit, Some(true));
        assert_eq!(report.rules[0].own_good_clean, Some(false));
        assert_eq!(report.rules[1].own_bad_hit, Some(false));
        assert_eq!(report.rules[1].own_good_clean, Some(false));
        assert_eq!(report.rules[2].status, CheckStatus::Checked);
        assert_eq!(report.rules[3].status, CheckStatus::Unavailable);
        assert_eq!(textlint_calls, 2);
        // LLM のルールは、自分の悪い例とすべての良い例だけを聞く(他のルールの悪い例は聞かない)。
        assert_eq!(llm_texts.len(), 1 + 4);
        assert_eq!(report.rules[2].own_bad_hit, Some(true));
        assert!(matches!(report.rules[2].outcomes[2], Outcome::Skipped(_)));
        assert_eq!(
            llm_inputs(&rules, &findings),
            vec![("R03".to_string(), llm_texts.clone())]
        );
        assert_eq!(
            report.rules[3].outcomes,
            vec![Outcome::Skipped("実行できない例".into()); report.examples.len()]
        );
        assert!(
            report
                .failures
                .iter()
                .all(|failure| matches!(failure.rule_id.as_str(), "R01" | "R02"))
        );
        let json = serde_json::to_string(&report).unwrap();
        let parsed: MatrixReport = serde_json::from_str(&json).unwrap();
        let error = parsed
            .failures
            .iter()
            .find(|failure| failure.check == "english-outside-code")
            .unwrap();
        let hit = &error.hits[0];
        assert_eq!(
            &parsed.examples[error.example].text[hit.start..hit.end],
            "example"
        );
    }

    #[test]
    fn tries_other_examples_after_an_individual_textlint_failure() {
        let temp = tempfile::tempdir().unwrap();
        let findings = Findings::new(&dirs(temp.path()));
        let mut rules = sample();
        let mut tested = rules.rules[0].clone();
        tested.id = "R03".into();
        tested.bad = "日付。".into();
        tested.good = "予定。".into();
        tested.check = Some(json!({"kind":"textlint","rule":"prh"}));
        rules.rules.push(tested);
        let mut calls = Vec::new();
        let report = run(&rules, &findings, |_, _, text| {
            calls.push(text.to_owned());
            if text == "日付。" {
                Outcome::Skipped("時間切れ".into())
            } else {
                Outcome::Hits(vec![])
            }
        });
        assert_eq!(
            calls,
            [
                "日付。",
                "予定。",
                &rules.rules[0].bad,
                &rules.rules[0].good
            ]
        );
        assert_eq!(report.rules[1].status, CheckStatus::Unavailable);
        assert_eq!(report.rules[1].own_good_clean, Some(true));
        assert_eq!(report.rules[1].outcomes[0], Outcome::Hits(vec![]));
    }

    #[test]
    fn uses_only_confirmed_findings_and_resolves_replaced_quotes_using_context() {
        let temp = tempfile::tempdir().unwrap();
        let findings = Findings::new(&dirs(temp.path()));
        let mut rules = sample();
        rules.rules.truncate(1);
        rules.rules[0].check = Some(json!({"kind":"builtin","name":"arrow-only-bullet"}));
        rules.rules[0].bad = "- 日付 → 値".into();
        rules.rules[0].good = "日付を入力します。".into();
        let id = "2026-01-01-0042".to_owned();
        let mut finding = Finding::new_draft(
            id.clone(),
            Source::Chat,
            Project {
                name: "example-app".into(),
                cwd: None,
                branch: None,
                extra: Extra::new(),
            },
            None,
            "例の冒頭\n- 日付 → 値\n例の末尾".into(),
        );
        let first = &mut finding.rounds[0];
        let exact = "- 日付 → 値";
        let start = first.text.find(exact).unwrap();
        first.comments.push(Comment {
            id: "c1".into(),
            range: FindingRange {
                start,
                end: start + exact.len(),
            },
            quote: Quote {
                exact: exact.into(),
                prefix: "例の冒頭\n".into(),
                suffix: "\n例の末尾".into(),
            },
            body: "例の説明を文にします。".into(),
            created_at: "2026-01-01T00:00:00Z".into(),
            extra: Extra::new(),
        });
        finding.rounds.push(Round {
            n: 2,
            text: "新しい行\n例の冒頭\n日付を入力します。\n例の末尾".into(),
            comments: vec![],
            generated: None,
            extra: Extra::new(),
        });
        rules.rules[0].from = vec![id.clone(), id];
        findings.save(&finding).unwrap();
        assert_eq!(collect_examples(&rules, &findings).0.len(), 2);
        finding.status = Status::Confirmed;
        findings.save(&finding).unwrap();
        let report = run(&rules, &findings, |_, _, text| {
            Outcome::Hits(crate::checks::run(
                &Builtin::ArrowOnlyBullet,
                text,
                &ChecksConfig::default(),
            ))
        });
        assert_eq!(report.examples.len(), 4);
        assert_eq!(report.examples[3].text, "日付を入力します。");
        assert_eq!(report.rules[0].finding_bad.hits, 1);
        assert_eq!(report.rules[0].finding_bad.total, 1);
        assert_eq!(report.skipped_finding_examples, 0);
        assert!(report.failures.is_empty());
        finding.rounds[1].text = format!("新しい行\n{}", finding.rounds[0].text);
        findings.save(&finding).unwrap();
        assert!(
            matches!(collect_examples(&rules, &findings), (examples, _, 1) if examples.len() == 2)
        );
        finding.rounds[1].text = "移動先を特定できません。".into();
        findings.save(&finding).unwrap();
        assert!(
            matches!(collect_examples(&rules, &findings), (examples, _, 1) if examples.len() == 2)
        );
        finding.rounds.truncate(1);
        findings.save(&finding).unwrap();
        let skipped = run(&rules, &findings, |_, _, text| {
            Outcome::Hits(crate::checks::run(
                &Builtin::ArrowOnlyBullet,
                text,
                &ChecksConfig::default(),
            ))
        });
        assert!(skipped.failures.is_empty());
        assert_eq!(skipped.examples.len(), 2);
        assert_eq!(skipped.rules[0].finding_bad.total, 0);
        assert_eq!(
            serde_json::to_value(skipped).unwrap()["skippedFindingExamples"],
            1
        );
    }

    #[test]
    fn test_examples_join_the_matrix_and_only_the_own_pair_is_the_rules_own_example() {
        let temp = tempfile::tempdir().unwrap();
        let findings = Findings::new(&dirs(temp.path()));
        let mut rules = sample();
        rules.rules[0].check = Some(json!({"kind":"builtin","name":"arrow-only-bullet"}));
        rules.rules[0].bad = "- A → B".into();
        rules.rules[0].good = "- A を B にした。".into();
        rules.rules[0].test_examples = vec![crate::rules::TestExample {
            bad: "- C → D".into(),
            good: "- C を D にした。".into(),
        }];
        let report = run(&rules, &findings, |_, _, text| {
            Outcome::Hits(crate::checks::run(
                &Builtin::ArrowOnlyBullet,
                text,
                &ChecksConfig::default(),
            ))
        });
        let texts: Vec<_> = report.examples.iter().map(|e| e.text.as_str()).collect();
        assert_eq!(
            texts,
            [
                "- A → B",
                "- A を B にした。",
                "- C → D",
                "- C を D にした。"
            ]
        );
        assert_eq!(report.rules[0].own_bad_hit, Some(true));
        assert_eq!(report.rules[0].own_good_clean, Some(true));
        assert_eq!(report.rules[0].accuracy.total, 2);
        assert!(report.failures.is_empty());
    }
}
