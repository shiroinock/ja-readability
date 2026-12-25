//! 画面 05: 確定した指摘 → ルールの案 → 1 件ずつ採る・採らない → 差分を承認して書き出す。
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow};
use chrono::Local;
use gpui::prelude::FluentBuilder;
use gpui::{
    AppContext, Context, Entity, EventEmitter, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Subscription, Task, Window, div, px,
};
use ja_readability_core::dirs::Dirs;
use ja_readability_core::export;
use ja_readability_core::finding::{Finding, Findings};
use ja_readability_core::import::{self, Op, Pick, Proposal, ProposalSet};
use ja_readability_core::judge::JudgePlan;
use ja_readability_core::proc::{CancelGuard, CancelHandle};
use ja_readability_core::refine::Refinement;
use ja_readability_core::rules::Rules;
use lievre_gpui::core::diff as diff_model;
use lievre_gpui::ui::banner::Banner;
use lievre_gpui::ui::button::{Badge, Button, Tone, Variant};
use lievre_gpui::ui::checkbox::Checkbox;
use lievre_gpui::ui::text::{Heading, HeadingSize, Text, TextSize};
use lievre_gpui::ui::textarea::{Textarea, TextareaEvent};
use lievre_gpui::ui::unified::UnifiedDiff;
use lievre_gpui::ui::{ActiveTheme, hsla, mono, sans};

use crate::import_flow::{self as flow, ExportTarget};
use crate::strings;

pub(super) struct BackToList;

/// 案づくりの仕事。
pub(super) enum Job {
    /// 指摘から案を作り、整える。
    Draft(Vec<Finding>),
    /// 案を作り直さず、LLM のルールも判定して整え直す。
    Judge(ProposalSet),
}

/// 仕事の結果。
pub(super) struct Outcome {
    pub rules: Rules,
    /// 指摘から作った案(整える前)。
    pub drafted: ProposalSet,
    /// 整えたあとの案。整える段が流れなかったときは `drafted` と同じ。
    pub set: ProposalSet,
    pub notes: Vec<String>,
    pub judge_plan: Option<JudgePlan>,
}

pub(super) type ImportRunner = Arc<dyn Fn(Job, &CancelHandle) -> Result<Outcome> + Send + Sync>;

/// 本物の runner。claude を呼ぶ。
pub(super) fn claude_runner(dirs: Dirs) -> ImportRunner {
    Arc::new(move |job, cancel| {
        let rules = Rules::load(&dirs)?.ok_or_else(|| anyhow!(strings::IMPORT_NO_RULES))?;
        let mut notes = Vec::new();
        let (drafted, judge) = match job {
            Job::Draft(findings) => {
                // 画面を開いたあとに取り込み済み・確定でなくなった指摘は、外す(新しい版のルールで調べ直す)。
                let current = import::importable(&Findings::new(&dirs), &rules)?;
                let mut usable = Vec::new();
                for finding in findings {
                    match current.iter().find(|now| now.id == finding.id) {
                        Some(now) => usable.push(now.clone()),
                        None => notes.push(strings::import_stale(&finding.id)),
                    }
                }
                anyhow::ensure!(!usable.is_empty(), notes.join("\n"));
                let findings = usable;
                let drafted = flow::draft(&dirs, &rules, &findings, cancel)?;
                for (id, reason) in &drafted.dropped {
                    notes.push(strings::import_dropped(id, reason));
                }
                for id in &drafted.empty {
                    notes.push(strings::import_empty_finding(id));
                }
                for (id, reason) in &drafted.failed {
                    notes.push(strings::import_failed_finding(id, reason));
                }
                if drafted.set.proposals.is_empty() && !drafted.failed.is_empty() {
                    return Err(anyhow!(notes.join("\n")));
                }
                (drafted.set, false)
            }
            Job::Judge(set) => (set, true),
        };
        anyhow::ensure!(
            drafted.base_rules_version == rules.version,
            "案を作ったあとに rules.json の版が変わりました(案 {} / いま {})。案を作り直してください",
            drafted.base_rules_version,
            rules.version
        );
        if drafted.proposals.is_empty() {
            return Ok(Outcome {
                rules,
                set: drafted.clone(),
                drafted,
                notes,
                judge_plan: None,
            });
        }
        let refined = flow::refine(
            &dirs,
            &rules,
            &drafted,
            judge,
            true,
            Some(cancel),
            &mut |_| {},
        )?;
        Ok(Outcome {
            rules,
            drafted,
            set: refined.set,
            notes,
            judge_plan: refined.judge_plan,
        })
    })
}

pub(super) struct ImportView {
    dirs: Option<Dirs>,
    runner: ImportRunner,
    target: Option<ExportTarget>,
    phase: Phase,
    scroll: gpui::ScrollHandle,
    /// 最後に案づくりへ渡した指摘(失敗して選びに戻ったとき、選びを残す)。
    last_chosen: Vec<String>,
    /// 整え直している間、いまの案と選びを持っておく(失敗したら戻す)。
    stash: Option<Box<Review>>,
}

enum Phase {
    Select {
        findings: Vec<Finding>,
        chosen: Vec<bool>,
        error: Option<String>,
    },
    Working {
        started: Instant,
        refining: bool,
        _cancel: CancelGuard,
        _complete: Task<()>,
        _timer: Task<()>,
    },
    Review(Box<Review>),
    Done {
        message: String,
        notes: Vec<String>,
        /// rules.json は置き換えたが、記録や書き出しが終わっていない。
        problem: bool,
    },
}

struct Review {
    outcome: Outcome,
    /// 案ごとに、採るか(案の番号 - 1)。
    picked: Vec<bool>,
    reasons: Vec<Entity<Textarea>>,
    _reason_events: Vec<Subscription>,
    preview: Preview,
    /// 指摘から案を作れなかったなどの、案づくりの経過(整え直しても残す)。
    draft_notes: Vec<String>,
    error: Option<String>,
}

enum Preview {
    Nothing,
    /// 当てられない・書き出せない。固定のルールを変える案の番号は、理由の欄のために残す。
    Blocked(String, Vec<usize>),
    Ready(Box<Ready>),
}

struct Ready {
    next: Rules,
    /// 固定のルールを変える、採る案の番号。理由が要る。
    pinned: Vec<usize>,
    rules_usage: Option<(usize, usize, usize, usize)>,
    diffs: Vec<(String, Entity<UnifiedDiff>)>,
    warnings: Vec<String>,
    /// 差分の元(書き出す前に、承認した差分と同じか確かめる)。
    changes: Vec<ja_readability_core::export::FileChange>,
}

impl EventEmitter<BackToList> for ImportView {}

impl ImportView {
    pub(super) fn new(
        dirs: Option<Dirs>,
        runner: ImportRunner,
        target: Option<ExportTarget>,
    ) -> Self {
        let phase = match &dirs {
            Some(dirs) => select_phase(dirs),
            None => Phase::Select {
                findings: Vec::new(),
                chosen: Vec::new(),
                error: None,
            },
        };
        Self {
            dirs,
            runner,
            target,
            phase,
            scroll: Default::default(),
            last_chosen: Vec::new(),
            stash: None,
        }
    }

    #[cfg(any(feature = "capture", test))]
    pub(super) fn example(scrolled: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let workspace = crate::examples::import_workspace();
        let mut view = Self {
            dirs: Some(workspace.dirs),
            runner: Arc::new(|_, _| Err(anyhow!("見本"))),
            target: Some(ExportTarget {
                claude_dir: workspace.claude_dir,
                home: None,
            }),
            phase: Phase::Select {
                findings: Vec::new(),
                chosen: Vec::new(),
                error: None,
            },
            scroll: Default::default(),
            last_chosen: Vec::new(),
            stash: None,
        };
        let outcome = Outcome {
            rules: workspace.rules,
            drafted: workspace.set.clone(),
            set: workspace.set,
            notes: Vec::new(),
            judge_plan: Some(JudgePlan {
                calls: 2,
                cached: 5,
                pending: 11,
            }),
        };
        view.enter_review(outcome, Vec::new(), None, cx);
        // 見本は、固定のルールを変える案を採って、理由を書いた状態にする。
        view.toggle(3, true, cx);
        if let Phase::Review(review) = &view.phase {
            review.reasons[2].update(cx, |input, cx| {
                input.set_text(
                    "「定着した」の基準を、例を付けて書き足すため。ルールの狙いは変えない。",
                    window,
                    cx,
                )
            });
        }
        if scrolled {
            view.scroll.scroll_to_bottom();
        }
        view
    }

    /// 閉じるとき(窓を閉じる・一覧へ戻る)に、動いている仕事を止める。
    pub(super) fn stop(&mut self, _: &mut Context<Self>) {
        self.stash = None;
        if matches!(self.phase, Phase::Working { .. }) {
            self.phase = Phase::Select {
                findings: Vec::new(),
                chosen: Vec::new(),
                error: None,
            };
        }
    }

    fn start(&mut self, job: Job, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Working { .. }) {
            return;
        }
        let refining = matches!(job, Job::Judge(_));
        if let Job::Draft(findings) = &job {
            self.last_chosen = findings.iter().map(|finding| finding.id.clone()).collect();
        }
        let draft_notes = match &self.phase {
            Phase::Review(review) => review.draft_notes.clone(),
            _ => Vec::new(),
        };
        let runner = self.runner.clone();
        let cancel = CancelHandle::default();
        let guard = cancel.guard();
        let (send, receive) = async_channel::bounded(1);
        let thread = std::thread::Builder::new()
            .name("rule-import".into())
            .spawn(move || {
                let _ = send.send_blocking(runner(job, &cancel));
            });
        if let Err(error) = thread {
            if refining && matches!(self.phase, Phase::Review(_)) {
                let placeholder = Phase::Select {
                    findings: Vec::new(),
                    chosen: Vec::new(),
                    error: None,
                };
                if let Phase::Review(review) = std::mem::replace(&mut self.phase, placeholder) {
                    self.stash = Some(review);
                }
            }
            self.fail(error.to_string(), cx);
            return;
        }
        let complete = cx.spawn(async move |view, cx| {
            let result = receive
                .recv()
                .await
                .unwrap_or_else(|error| Err(error.into()));
            let _ = view.update(cx, |view, cx| view.finish(result, draft_notes, cx));
        });
        let timer = cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if view.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        let previous = std::mem::replace(
            &mut self.phase,
            Phase::Working {
                started: Instant::now(),
                refining,
                _cancel: guard,
                _complete: complete,
                _timer: timer,
            },
        );
        if refining && let Phase::Review(review) = previous {
            self.stash = Some(review);
        }
        cx.notify();
    }

    fn fail(&mut self, message: String, cx: &mut Context<Self>) {
        if let Some(mut review) = self.stash.take() {
            review.error = Some(message);
            self.phase = Phase::Review(review);
            cx.notify();
            return;
        }
        let (findings, chosen) = match &self.dirs {
            Some(dirs) => match select_phase(dirs) {
                Phase::Select {
                    findings, chosen, ..
                } => (findings, chosen),
                _ => (Vec::new(), Vec::new()),
            },
            None => (Vec::new(), Vec::new()),
        };
        let chosen = findings
            .iter()
            .zip(chosen)
            .map(|(finding, chosen)| chosen || self.last_chosen.contains(&finding.id))
            .collect();
        self.phase = Phase::Select {
            findings,
            chosen,
            error: Some(message),
        };
        cx.notify();
    }

    fn finish(
        &mut self,
        result: Result<Outcome>,
        draft_notes: Vec<String>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(outcome) => {
                let carry = self.stash.take();
                self.enter_review(outcome, draft_notes, carry, cx)
            }
            Err(error) => self.fail(format!("{error:#}"), cx),
        }
    }

    /// `carry`: 整え直す前の案の画面。指摘から作った案の選びと理由は、そのまま引き継ぐ。
    fn enter_review(
        &mut self,
        outcome: Outcome,
        mut draft_notes: Vec<String>,
        carry: Option<Box<Review>>,
        cx: &mut Context<Self>,
    ) {
        // 案づくりの経過は、最初の仕事の分だけ持ち、整え直しでも残す。
        if draft_notes.is_empty() {
            draft_notes = outcome.notes.clone();
        }
        let count = outcome.set.proposals.len();
        let kept = carry
            .as_ref()
            .map_or(0, |old| old.outcome.drafted.proposals.len().min(count));
        let reasons: Vec<Entity<Textarea>> = (0..count)
            .map(|index| {
                if index < kept
                    && let Some(old) = &carry
                {
                    return old.reasons[index].clone();
                }
                cx.new(|cx| {
                    Textarea::new(strings::IMPORT_REASON_LABEL, cx)
                        .placeholder(strings::IMPORT_REASON_PLACEHOLDER)
                        .min_lines(2)
                        .max_lines(4)
                })
            })
            .collect();
        let events = reasons
            .iter()
            .map(|input| {
                cx.subscribe(input, |_, _, event, cx| {
                    if *event == TextareaEvent::Changed {
                        cx.notify();
                    }
                })
            })
            .collect();
        let (picked, _) = flow::default_picks(&outcome.rules, &outcome.set, &HashMap::new());
        let mut flags = vec![false; count];
        for n in picked {
            flags[n - 1] = true;
        }
        if let Some(old) = &carry {
            flags[..kept].copy_from_slice(&old.picked[..kept]);
            // 引き継いだ選びで前提の案が外れていれば、それを前提にする案も外す。
            loop {
                let mut changed = false;
                for index in 0..count {
                    let lacking = outcome.set.proposals[index]
                        .needs
                        .iter()
                        .any(|need| (1..=count).contains(need) && !flags[need - 1]);
                    if flags[index] && lacking {
                        flags[index] = false;
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
        }
        self.phase = Phase::Review(Box::new(Review {
            outcome,
            picked: flags,
            reasons,
            _reason_events: events,
            preview: Preview::Nothing,
            draft_notes,
            error: None,
        }));
        self.refresh_preview(cx);
    }

    /// 採る案を当てた rules.json と、書き出しの差分を作り直す。
    fn refresh_preview(&mut self, cx: &mut Context<Self>) {
        let Phase::Review(review) = &self.phase else {
            return;
        };
        let numbers: Vec<usize> = review
            .picked
            .iter()
            .enumerate()
            .filter(|(_, picked)| **picked)
            .map(|(index, _)| index + 1)
            .collect();
        let preview = if numbers.is_empty() {
            Preview::Nothing
        } else {
            self.build_preview(review, &numbers, cx)
        };
        if let Phase::Review(review) = &mut self.phase {
            review.preview = preview;
        }
        cx.notify();
    }

    fn build_preview(&self, review: &Review, numbers: &[usize], cx: &mut Context<Self>) -> Preview {
        let set = &review.outcome.set;
        let rules = &review.outcome.rules;
        let proposals: Vec<&Proposal> = numbers.iter().map(|n| &set.proposals[n - 1]).collect();
        let flags = import::pinned_flags(rules, &proposals);
        let pinned: Vec<usize> = numbers
            .iter()
            .zip(&flags)
            .filter(|(_, flag)| **flag)
            .map(|(n, _)| *n)
            .collect();
        // 差分を見せるために、理由が空でも当てる(承認は、理由が埋まるまで押せない)。
        let picks: Vec<Pick<'_>> = numbers
            .iter()
            .zip(&flags)
            .map(|(n, flag)| Pick {
                proposal: &set.proposals[n - 1],
                pinned_reason: flag.then_some("(理由は承認の前に書く)"),
            })
            .collect();
        let next = match import::apply_with(rules, &picks) {
            Ok(next) => next,
            Err(error) => return Preview::Blocked(format!("{error:#}"), pinned.clone()),
        };
        let Some(dirs) = self.dirs.as_ref() else {
            return Preview::Blocked(strings::IMPORT_NO_RULES.into(), pinned.clone());
        };
        let plan = match flow::export_plan(dirs, &next, self.target.as_ref()) {
            Ok(plan) => plan,
            Err(error) => return Preview::Blocked(format!("{error:#}"), pinned.clone()),
        };
        if let Err(error) = plan.check() {
            return Preview::Blocked(format!("{error:#}"), pinned.clone());
        }
        let usage = next.validate().ok().map(|usage| {
            (
                usage.rules,
                next.budget.max_rules,
                usage.chars,
                next.budget.max_chars,
            )
        });
        let diffs = plan
            .changes()
            .into_iter()
            .map(|change| {
                let name = change
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let diff = trimmed_diff(change.before.as_deref().unwrap_or(""), &change.after);
                (name, cx.new(|cx| UnifiedDiff::new(diff, cx)))
            })
            .collect();
        Preview::Ready(Box::new(Ready {
            next,
            pinned,
            rules_usage: usage,
            diffs,
            warnings: plan.warnings().to_vec(),
            changes: plan.changes(),
        }))
    }

    fn toggle(&mut self, n: usize, on: bool, cx: &mut Context<Self>) {
        if let Phase::Review(review) = &mut self.phase {
            flow::toggle(&review.outcome.set, &mut review.picked, n, on);
            review.error = None;
        }
        self.refresh_preview(cx);
    }

    fn reason(&self, review: &Review, n: usize, cx: &Context<Self>) -> String {
        review.reasons[n - 1].read(cx).text().trim().to_owned()
    }

    fn missing_reasons(&self, review: &Review, ready: &Ready, cx: &Context<Self>) -> Vec<usize> {
        ready
            .pinned
            .iter()
            .copied()
            .filter(|n| self.reason(review, *n, cx).is_empty())
            .collect()
    }

    /// 承認: rules.json を置き換え(版を上げる)、固定のルールの理由を残し、ja-readability.md と CLAUDE.md を書き出す。
    fn approve(&mut self, cx: &mut Context<Self>) {
        let Some(dirs) = self.dirs.clone() else {
            return;
        };
        let Phase::Review(review) = &self.phase else {
            return;
        };
        let Preview::Ready(ready) = &review.preview else {
            return;
        };
        if !self.missing_reasons(review, ready, cx).is_empty() {
            return;
        }
        let set = &review.outcome.set;
        let base = &review.outcome.rules;
        let result = (|| -> Result<(String, Vec<String>, bool)> {
            // 読んでから承認するまでの間に、rules.json が変わっていないことを確かめる。
            let current = Rules::load(&dirs)?.ok_or_else(|| anyhow!(strings::IMPORT_NO_RULES))?;
            anyhow::ensure!(
                current.version == base.version,
                "案を作ったあとに rules.json の版が変わりました(案 {} / いま {})。案を作り直してください",
                base.version,
                current.version
            );
            let numbers: Vec<usize> = review
                .picked
                .iter()
                .enumerate()
                .filter(|(_, picked)| **picked)
                .map(|(index, _)| index + 1)
                .collect();
            let reasons: HashMap<usize, String> = ready
                .pinned
                .iter()
                .map(|n| (*n, self.reason(review, *n, cx)))
                .collect();
            let picks: Vec<Pick<'_>> = numbers
                .iter()
                .map(|n| Pick {
                    proposal: &set.proposals[n - 1],
                    pinned_reason: reasons.get(n).map(String::as_str),
                })
                .collect();
            let next = import::apply_with(&current, &picks)?;
            let plan = flow::export_plan(&dirs, &next, self.target.as_ref())?;
            plan.check()?;
            anyhow::ensure!(plan.changes() == ready.changes, strings::IMPORT_STALE);
            let logged: Vec<flow::Logged<'_>> = ready
                .pinned
                .iter()
                .map(|n| (*n, &set.proposals[n - 1], reasons[n].as_str()))
                .collect();
            let now = Local::now();
            let committed = flow::commit(&dirs, current.version, &next, &logged, now)?;
            let mut notes = Vec::new();
            if let Some(path) = &committed.backup {
                notes.push(strings::import_backup(&path.display().to_string()));
            }
            let mut problem = false;
            if let Some(error) = &committed.log_error {
                // 入力した理由は、この画面を出ると消えるので、手で追記できるよう残す。
                problem = true;
                notes.push(format!("{error:#}"));
                for (n, _, reason) in &logged {
                    notes.push(format!("追記する理由: 案 {n} = {}", reason.escape_debug()));
                }
            }
            for warning in plan.warnings() {
                notes.push(warning.clone());
            }
            match export::apply(&plan, now) {
                Ok(applied) => {
                    for warning in applied.warnings {
                        if !plan.warnings().contains(&warning) {
                            notes.push(warning);
                        }
                    }
                    Ok((
                        strings::import_done(current.version, next.version),
                        notes,
                        problem,
                    ))
                }
                Err(error) => {
                    notes.push(format!("{error:#}"));
                    notes.push(strings::IMPORT_EXPORT_AGAIN.into());
                    Ok((strings::IMPORT_PARTIAL.into(), notes, true))
                }
            }
        })();
        match result {
            Ok((message, notes, problem)) => {
                self.phase = Phase::Done {
                    message,
                    notes,
                    problem,
                };
            }
            Err(error) => {
                if let Phase::Review(review) = &mut self.phase {
                    review.error = Some(format!("{error:#}"));
                }
            }
        }
        cx.notify();
    }
}

fn select_phase(dirs: &Dirs) -> Phase {
    let loaded = Rules::load(dirs).and_then(|rules| {
        let rules = rules.ok_or_else(|| anyhow!(strings::IMPORT_NO_RULES))?;
        import::importable(&Findings::new(dirs), &rules)
    });
    match loaded {
        Ok(findings) => Phase::Select {
            chosen: vec![false; findings.len()],
            findings,
            error: None,
        },
        Err(error) => Phase::Select {
            findings: Vec::new(),
            chosen: Vec::new(),
            error: Some(format!("{error:#}")),
        },
    }
}

/// 先頭と末尾の共通の行を除いてから差分を取る(長いファイルへの追記で、全文を突き合わせない)。
/// 文脈の 3 行は残し、行番号は元のファイルの番号に直す。
fn trimmed_diff(before: &str, after: &str) -> diff_model::FileDiff {
    const CONTEXT: usize = 3;
    let old: Vec<&str> = before.split_inclusive('\n').collect();
    let new: Vec<&str> = after.split_inclusive('\n').collect();
    let limit = old.len().min(new.len());
    let prefix = (0..limit).take_while(|&i| old[i] == new[i]).count();
    let suffix = (0..limit - prefix)
        .take_while(|&i| old[old.len() - 1 - i] == new[new.len() - 1 - i])
        .count();
    let skip = prefix.saturating_sub(CONTEXT);
    let tail = suffix.saturating_sub(CONTEXT);
    if skip == 0 && tail == 0 {
        return diff_model::diff(before, after, CONTEXT);
    }
    let old_middle: String = old[skip..old.len() - tail].concat();
    let new_middle: String = new[skip..new.len() - tail].concat();
    let mut diff = diff_model::diff(&old_middle, &new_middle, CONTEXT);
    let shift = skip as u32;
    for row in &mut diff.rows {
        row.old = row.old.map(|line| line + shift);
        row.new = row.new.map(|line| line + shift);
    }
    for hunk in &mut diff.hunks {
        if hunk.old_start > 0 {
            hunk.old_start += shift;
        }
        if hunk.new_start > 0 {
            hunk.new_start += shift;
        }
    }
    diff
}

fn check_label(check: &str) -> String {
    match check {
        "llm" => "LLM".into(),
        "none" => "なし".into(),
        name => format!("機械({name})"),
    }
}

fn op_tone(op: Op) -> Tone {
    match op {
        Op::Add => Tone::Info,
        Op::Remove => Tone::Danger,
        Op::Merge | Op::Rewrite | Op::AddExample => Tone::Neutral,
    }
}

fn card_title(proposal: &Proposal, rules: &Rules) -> String {
    let title_of = |id: &String| {
        rules
            .rules
            .iter()
            .find(|rule| &rule.id == id)
            .map_or_else(|| id.clone(), |rule| format!("{id}　{}", rule.title))
    };
    match (&proposal.rule, proposal.op) {
        (Some(rule), Op::Merge) => format!("{}　{}", proposal.targets.join("・"), rule.title),
        (Some(rule), Op::Rewrite) => proposal
            .targets
            .first()
            .map_or(rule.title.clone(), |id| format!("{id}　{}", rule.title)),
        (Some(rule), _) => rule.title.clone(),
        (None, _) => proposal
            .targets
            .iter()
            .map(title_of)
            .collect::<Vec<_>>()
            .join(" / "),
    }
}

fn pair(label: &'static str, text: &str, cx: &Context<ImportView>) -> impl IntoElement {
    let palette = *cx.palette();
    div()
        .flex()
        .gap_2()
        .child(
            div()
                .w(px(76.))
                .flex_none()
                .child(Text::new(label).size(TextSize::Small).muted()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_size(px(13.))
                .line_height(px(20.))
                .text_color(hsla(palette.text))
                .child(text.to_owned()),
        )
}

impl ImportView {
    fn header(&self, cx: &Context<Self>) -> impl IntoElement {
        let palette = *cx.palette();
        let action: gpui::AnyElement = match &self.phase {
            Phase::Select { chosen, .. } => {
                let ready = chosen.iter().any(|chosen| *chosen);
                div()
                    .id("import-start")
                    .debug_selector(|| "import-start".into())
                    .child(
                        Button::new("start", strings::IMPORT_START)
                            .disabled(!ready)
                            .on_click(cx.listener(|view, _, _, cx| {
                                let Phase::Select {
                                    findings, chosen, ..
                                } = &view.phase
                                else {
                                    return;
                                };
                                let picked: Vec<Finding> = findings
                                    .iter()
                                    .zip(chosen)
                                    .filter(|(_, chosen)| **chosen)
                                    .map(|(finding, _)| finding.clone())
                                    .collect();
                                if !picked.is_empty() {
                                    view.start(Job::Draft(picked), cx);
                                }
                            })),
                    )
                    .into_any_element()
            }
            Phase::Review(review) => {
                let (approvable, hint) = match &review.preview {
                    Preview::Ready(ready) => {
                        let missing = self.missing_reasons(review, ready, cx);
                        (missing.is_empty(), None::<String>)
                    }
                    Preview::Nothing => (false, Some(strings::IMPORT_NOTHING_PICKED.into())),
                    Preview::Blocked(..) => (false, None),
                };
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .when_some(hint, |row, hint| {
                        row.child(Text::new(hint).size(TextSize::Small).muted())
                    })
                    .child(
                        div()
                            .id("import-redo")
                            .debug_selector(|| "import-redo".into())
                            .child(
                                Button::new("redo", strings::IMPORT_REDO)
                                    .variant(Variant::Secondary)
                                    .on_click(cx.listener(|view, _, _, cx| {
                                        view.fail_clear(cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .id("import-approve")
                            .debug_selector(|| "import-approve".into())
                            .child(
                                Button::new("approve", strings::IMPORT_APPROVE)
                                    .disabled(!approvable)
                                    .on_click(cx.listener(|view, _, _, cx| view.approve(cx))),
                            ),
                    )
                    .into_any_element()
            }
            _ => div().into_any_element(),
        };
        div()
            .px_6()
            .py_3()
            .gap_4()
            .flex()
            .items_center()
            .justify_between()
            .flex_none()
            .bg(hsla(palette.surface))
            .border_b_1()
            .border_color(hsla(palette.border))
            .child(
                div()
                    .id("import-back")
                    .debug_selector(|| "import-back".into())
                    .child(
                        Button::new("back", strings::BACK_TO_LIST)
                            .variant(Variant::Secondary)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(BackToList))),
                    ),
            )
            .child(
                Heading::new(strings::IMPORT_TITLE)
                    .level(1)
                    .size(HeadingSize::Title),
            )
            .child(action)
    }

    /// 案を作り直す: 選び直しの画面に戻す。
    fn fail_clear(&mut self, cx: &mut Context<Self>) {
        let (findings, chosen) = match &self.dirs {
            Some(dirs) => match select_phase(dirs) {
                Phase::Select {
                    findings, chosen, ..
                } => (findings, chosen),
                _ => (Vec::new(), Vec::new()),
            },
            None => (Vec::new(), Vec::new()),
        };
        let chosen = findings
            .iter()
            .zip(chosen)
            .map(|(finding, chosen)| chosen || self.last_chosen.contains(&finding.id))
            .collect();
        self.phase = Phase::Select {
            findings,
            chosen,
            error: None,
        };
        cx.notify();
    }

    fn select_body(&self, cx: &Context<Self>) -> gpui::AnyElement {
        let Phase::Select {
            findings,
            chosen,
            error,
        } = &self.phase
        else {
            return div().into_any_element();
        };
        let palette = *cx.palette();
        let count = chosen.iter().filter(|chosen| **chosen).count();
        let weak = cx.weak_entity();
        let rows: Vec<_> = findings
            .iter()
            .enumerate()
            .map(|(index, finding)| {
                let excerpt = finding
                    .original
                    .trim()
                    .lines()
                    .next()
                    .unwrap_or(strings::NO_TEXT)
                    .to_owned();
                let label = format!(
                    "{}　{}　{}",
                    strings::finding_id(&finding.id),
                    excerpt,
                    finding.tags.join("・")
                );
                let view = weak.clone();
                div()
                    .id(("import-finding", index))
                    .debug_selector(move || format!("import-finding-{index}").into())
                    .px_3()
                    .py_2()
                    .border_b_1()
                    .border_color(hsla(palette.border))
                    .bg(hsla(palette.surface_raised))
                    .child(
                        Checkbox::new(("import-check", index), label)
                            .checked(chosen[index])
                            .on_toggle(move |on, _, cx| {
                                let r = view.update(cx, |view, cx| {
                                    if let Phase::Select { chosen, .. } = &mut view.phase {
                                        chosen[index] = on;
                                    }
                                    cx.notify();
                                });
                                let _ = r;
                            }),
                    )
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                Heading::new(strings::IMPORT_SELECT_HEADING)
                    .level(2)
                    .size(HeadingSize::Subsection),
            )
            .when_some(error.clone(), |body, error| {
                body.child(
                    div()
                        .id("import-error")
                        .debug_selector(|| "import-error".into())
                        .child(
                            Banner::new("import-failed", strings::IMPORT_FAILED)
                                .tone(Tone::Danger)
                                .text(error),
                        ),
                )
            })
            .when(findings.is_empty(), |body| {
                body.child(
                    div()
                        .id("import-empty")
                        .debug_selector(|| "import-empty".into())
                        .child(Text::new(strings::IMPORT_NO_FINDINGS).muted()),
                )
            })
            .when(!findings.is_empty(), |body| {
                body.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            Button::new("select-all", strings::IMPORT_SELECT_ALL)
                                .variant(Variant::Secondary)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    if let Phase::Select { chosen, .. } = &mut view.phase {
                                        chosen.iter_mut().for_each(|chosen| *chosen = true);
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("select-none", strings::IMPORT_SELECT_NONE)
                                .variant(Variant::Secondary)
                                .on_click(cx.listener(|view, _, _, cx| {
                                    if let Phase::Select { chosen, .. } = &mut view.phase {
                                        chosen.iter_mut().for_each(|chosen| *chosen = false);
                                    }
                                    cx.notify();
                                })),
                        )
                        .child(
                            Text::new(strings::import_selected(count, findings.len()))
                                .size(TextSize::Small)
                                .muted(),
                        )
                        .when(count > 0, |row| {
                            row.child(
                                Text::new(strings::import_calls(count + 1))
                                    .size(TextSize::Small)
                                    .muted(),
                            )
                        }),
                )
                .child(
                    div()
                        .id("import-findings")
                        .debug_selector(|| "import-findings".into())
                        .flex()
                        .flex_col()
                        .border_1()
                        .border_color(hsla(palette.border))
                        .rounded_md()
                        .overflow_hidden()
                        .children(rows),
                )
            })
            .into_any_element()
    }

    fn proposal_card(
        &self,
        review: &Review,
        ready: Option<&Ready>,
        index: usize,
        cx: &Context<Self>,
    ) -> gpui::AnyElement {
        let palette = *cx.palette();
        let n = index + 1;
        let proposal = &review.outcome.set.proposals[index];
        let rules = &review.outcome.rules;
        let picked = review.picked[index];
        let pinned = match &review.preview {
            Preview::Ready(ready) => ready.pinned.contains(&n),
            Preview::Blocked(_, pinned) => pinned.contains(&n),
            Preview::Nothing => false,
        };
        // 採らない案も、固定のルールを変えるか(採ったとして)を見せる。
        // 採る案は、前の案を当てたあとの状態で決まる(`pinned`)。採らない案は、いまのルールで見る。
        let pinned_if_picked = if picked {
            pinned
        } else {
            proposal.touches_pinned(rules)
        };
        let weak = cx.weak_entity();
        let mut meta = vec![strings::import_from(&proposal.from)];
        if let Some(rule) = &proposal.rule
            && !matches!(proposal.op, Op::Merge | Op::Rewrite)
        {
            meta.push(strings::import_check(&check_label(&rule.check)));
        }
        if matches!(proposal.op, Op::Merge | Op::Rewrite) {
            meta.push(strings::import_check("今のまま"));
        }
        if !proposal.basis.is_empty() {
            meta.push(strings::import_basis(&proposal.basis));
        }
        if !proposal.needs.is_empty() {
            meta.push(strings::import_needs(&proposal.needs));
        }
        div()
            .id(("import-proposal", index))
            .debug_selector(move || format!("import-proposal-{n}").into())
            .flex()
            .flex_col()
            .gap_2()
            .p_3()
            .bg(hsla(palette.surface_raised))
            .border_1()
            .border_color(hsla(palette.border))
            .rounded_md()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        Checkbox::new(("import-pick", index), strings::IMPORT_ADOPT)
                            .checked(picked)
                            .on_toggle(move |on, _, cx| {
                                let _ = weak.update(cx, |view, cx| view.toggle(n, on, cx));
                            }),
                    )
                    .child(Badge::new(proposal.op.label()).tone(op_tone(proposal.op)))
                    .when(pinned_if_picked, |row| {
                        row.child(Badge::new(strings::IMPORT_PINNED).tone(Tone::Danger))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(14.))
                            .font(sans(600))
                            .child(card_title(proposal, rules)),
                    ),
            )
            .child(Text::new(proposal.why.clone()))
            .child(Text::new(meta.join("　")).size(TextSize::Small).muted())
            .when_some(proposal.rule.as_ref(), |card, rule| {
                card.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(pair("代わりに", &rule.instead, cx))
                        .child(pair("理由", &rule.reason, cx))
                        .child(pair("悪い例", &rule.bad, cx))
                        .child(pair("良い例", &rule.good, cx)),
                )
            })
            .when_some(proposal.example.as_ref(), |card, example| {
                card.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(pair("試験の悪い例", &example.bad, cx))
                        .child(pair("試験の良い例", &example.good, cx)),
                )
            })
            .when(proposal.op == Op::Remove, |card| {
                card.child(
                    Text::new(strings::IMPORT_REMOVE_NOTE)
                        .size(TextSize::Small)
                        .muted(),
                )
            })
            .when(pinned, |card| {
                card.child(
                    div()
                        .id(("import-pinned", index))
                        .debug_selector(move || format!("import-pinned-{n}").into())
                        .flex()
                        .flex_col()
                        .gap_2()
                        .child(
                            div()
                                .border_1()
                                .border_color(hsla(palette.border))
                                .rounded_md()
                                .overflow_hidden()
                                .child(
                                    Banner::new(
                                        ("import-pinned-note", index),
                                        strings::IMPORT_PINNED,
                                    )
                                    .tone(Tone::Danger)
                                    .text(strings::IMPORT_PINNED_NOTE),
                                ),
                        )
                        .child(review.reasons[index].clone()),
                )
            })
            .into_any_element()
    }

    fn review_body(&self, review: &Review, cx: &Context<Self>) -> gpui::AnyElement {
        let palette = *cx.palette();
        let set = &review.outcome.set;
        let ready = match &review.preview {
            Preview::Ready(ready) => Some(ready.as_ref()),
            _ => None,
        };
        let adopted = review.picked.iter().filter(|picked| **picked).count();
        let refinement: Option<&Refinement> = set.refined.as_ref();
        let cards: Vec<_> = (0..set.proposals.len())
            .map(|index| self.proposal_card(review, ready, index, cx))
            .collect();
        let judge_note =
            refinement.is_some_and(|r| !r.judged) && review.outcome.judge_plan.is_some();
        div()
            .flex()
            .flex_col()
            .gap_3()
            .when(!review.draft_notes.is_empty(), |body| {
                body.child(
                    div()
                        .id("import-notes")
                        .debug_selector(|| "import-notes".into())
                        .border_1()
                        .border_color(hsla(palette.border))
                        .rounded_md()
                        .overflow_hidden()
                        .child(
                            Banner::new("import-draft-notes", strings::IMPORT_NOTES)
                                .tone(Tone::Info)
                                .text(review.draft_notes.join("\n")),
                        ),
                )
            })
            .child(
                Heading::new(strings::import_proposals(set.proposals.len()))
                    .level(2)
                    .size(HeadingSize::Subsection),
            )
            .when(set.proposals.is_empty(), |body| {
                body.child(Text::new(strings::IMPORT_NO_PROPOSALS).muted())
            })
            .children(cards)
            .when_some(refinement, |body, refinement| {
                body.child(self.refinement_block(review, refinement, judge_note, cx))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        Heading::new(ready.map_or_else(
                            || strings::IMPORT_DIFF_HEADING.to_owned(),
                            |ready| {
                                strings::import_version(
                                    review.outcome.rules.version,
                                    ready.next.version,
                                )
                            },
                        ))
                        .level(2)
                        .size(HeadingSize::Subsection),
                    )
                    .when_some(ready.and_then(|ready| ready.rules_usage), |row, usage| {
                        row.child(
                            Badge::new(strings::import_rules_usage(usage.0, usage.1))
                                .tone(Tone::Neutral),
                        )
                        .child(
                            Badge::new(strings::import_chars_usage(usage.2, usage.3))
                                .tone(Tone::Neutral),
                        )
                    })
                    .child(
                        Text::new(strings::import_counts(
                            adopted,
                            set.proposals.len() - adopted,
                        ))
                        .size(TextSize::Small)
                        .muted(),
                    ),
            )
            .when_some(review.error.clone(), |body, error| {
                body.child(
                    div()
                        .id("import-commit-error")
                        .debug_selector(|| "import-commit-error".into())
                        .border_1()
                        .border_color(hsla(palette.border))
                        .rounded_md()
                        .overflow_hidden()
                        .child(
                            Banner::new("import-commit-failed", strings::IMPORT_COMMIT_FAILED)
                                .tone(Tone::Danger)
                                .text(error),
                        ),
                )
            })
            .child(self.preview_block(review, cx))
            .into_any_element()
    }

    fn refinement_block(
        &self,
        review: &Review,
        refinement: &Refinement,
        judge_note: bool,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let palette = *cx.palette();
        let mut lines: Vec<String> = refinement
            .conflicts
            .iter()
            .map(|conflict| {
                strings::import_conflict(
                    &conflict.example_of,
                    &conflict.rule,
                    &conflict.check,
                    &conflict.text,
                )
            })
            .collect();
        lines.extend(refinement.warnings.iter().cloned());
        if refinement.other_failures > 0 {
            lines.push(strings::import_other_failures(refinement.other_failures));
        }
        lines.extend(refinement.notes.iter().cloned());
        let plan = review.outcome.judge_plan;
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when(!lines.is_empty(), |block| {
                block.child(
                    div()
                        .id("import-refinement")
                        .debug_selector(|| "import-refinement".into())
                        .border_1()
                        .border_color(hsla(palette.border))
                        .rounded_md()
                        .overflow_hidden()
                        .child(
                            Banner::new("import-refinement-banner", strings::IMPORT_CONFLICTS)
                                .tone(if refinement.conflicts.is_empty() {
                                    Tone::Info
                                } else {
                                    Tone::Danger
                                })
                                .text(lines.join("\n")),
                        ),
                )
            })
            .when(judge_note, |block| {
                block.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(
                            Text::new(strings::IMPORT_NOT_JUDGED)
                                .size(TextSize::Small)
                                .muted(),
                        )
                        .child(
                            div()
                                .id("import-judge")
                                .debug_selector(|| "import-judge".into())
                                .child(
                                    Button::new("judge", strings::IMPORT_JUDGE)
                                        .variant(Variant::Secondary)
                                        .on_click(cx.listener(|view, _, _, cx| {
                                            let Phase::Review(review) = &view.phase else {
                                                return;
                                            };
                                            let set = review.outcome.drafted.clone();
                                            view.start(Job::Judge(set), cx);
                                        })),
                                ),
                        )
                        .when_some(plan, |row, plan| {
                            row.child(
                                Text::new(strings::import_calls(plan.calls))
                                    .size(TextSize::Small)
                                    .muted(),
                            )
                        }),
                )
            })
    }

    fn preview_block(&self, review: &Review, cx: &Context<Self>) -> gpui::AnyElement {
        let palette = *cx.palette();
        match &review.preview {
            Preview::Nothing => div()
                .id("import-nothing")
                .debug_selector(|| "import-nothing".into())
                .child(Text::new(strings::IMPORT_NOTHING_PICKED).muted())
                .into_any_element(),
            Preview::Blocked(reason, _) => div()
                .id("import-blocked")
                .debug_selector(|| "import-blocked".into())
                .border_1()
                .border_color(hsla(palette.border))
                .rounded_md()
                .overflow_hidden()
                .child(
                    Banner::new("import-blocked-banner", strings::IMPORT_BLOCKED)
                        .tone(Tone::Danger)
                        .text(reason.clone()),
                )
                .into_any_element(),
            Preview::Ready(ready) => {
                let missing = self.missing_reasons(review, ready, cx);
                div()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .when(!missing.is_empty(), |block| {
                        block.child(
                            div()
                                .id("import-missing-reason")
                                .debug_selector(|| "import-missing-reason".into())
                                .child(
                                    Text::new(strings::import_missing_reason(&missing))
                                        .size(TextSize::Small),
                                ),
                        )
                    })
                    .when(!ready.warnings.is_empty(), |block| {
                        block.child(
                            div()
                                .id("import-plan-warnings")
                                .debug_selector(|| "import-plan-warnings".into())
                                .border_1()
                                .border_color(hsla(palette.border))
                                .rounded_md()
                                .overflow_hidden()
                                .child(
                                    Banner::new(
                                        "import-plan-warnings-banner",
                                        strings::IMPORT_PLAN_WARNINGS,
                                    )
                                    .tone(Tone::Info)
                                    .text(ready.warnings.join("\n")),
                                ),
                        )
                    })
                    .when(ready.diffs.is_empty(), |block| {
                        block.child(Text::new(strings::IMPORT_DIFF_EMPTY).muted())
                    })
                    .children(ready.diffs.iter().enumerate().map(|(index, (name, diff))| {
                        let rows = diff.read(cx).row_count();
                        div()
                            .id(("import-diff", index))
                            .debug_selector(move || format!("import-diff-{index}").into())
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                div()
                                    .font(mono(500))
                                    .text_size(px(12.))
                                    .child(SharedString::from(name.clone())),
                            )
                            .child(
                                div()
                                    .h(px((rows as f32 * 22. + 4.).clamp(48., 520.)))
                                    .border_1()
                                    .border_color(hsla(palette.border))
                                    .rounded_md()
                                    .overflow_hidden()
                                    .child(diff.clone()),
                            )
                    }))
                    .into_any_element()
            }
        }
    }
}

impl Render for ImportView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = *cx.palette();
        let body: gpui::AnyElement = match &self.phase {
            Phase::Select { .. } => self.select_body(cx),
            Phase::Working {
                started, refining, ..
            } => div()
                .id("import-running")
                .debug_selector(|| "import-running".into())
                .flex()
                .items_center()
                .gap_3()
                .py_4()
                .child(
                    Badge::new(if *refining {
                        strings::IMPORT_RUNNING_REFINE
                    } else {
                        strings::IMPORT_RUNNING
                    })
                    .tone(Tone::Info),
                )
                .child(
                    Text::new(strings::rewrite_elapsed(started.elapsed().as_secs()))
                        .size(TextSize::Small)
                        .muted(),
                )
                .into_any_element(),
            Phase::Review(review) => {
                let review: &Review = review;
                // 借用の都合で、一度外に出して描く。
                let element = self.review_body(review, cx);
                element
            }
            Phase::Done {
                message,
                notes,
                problem,
            } => div()
                .id("import-done")
                .debug_selector(|| "import-done".into())
                .border_1()
                .border_color(hsla(palette.border))
                .rounded_md()
                .overflow_hidden()
                .child(
                    Banner::new(
                        "import-done-banner",
                        if *problem {
                            strings::IMPORT_PARTIAL
                        } else {
                            strings::IMPORT_DONE
                        },
                    )
                    .tone(if *problem {
                        Tone::Danger
                    } else {
                        Tone::Success
                    })
                    .text(
                        std::iter::once(message.clone())
                            .chain(notes.iter().cloned())
                            .collect::<Vec<_>>()
                            .join("\n"),
                    ),
                )
                .into_any_element(),
        };
        div()
            .id("import-view")
            .size_full()
            .flex()
            .flex_col()
            .bg(hsla(palette.bg))
            .text_color(hsla(palette.text))
            .font(sans(400))
            .child(self.header(cx))
            .child(
                div()
                    .id("import-content")
                    .track_scroll(&self.scroll)
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .px_6()
                    .py_4()
                    .child(body),
            )
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use lievre_gpui::core::theme::{Mode, Theme};
    use lievre_gpui::tokens::SCHEMES;
    use lievre_gpui::ui::LievreTheme;

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        draw(cx);
        let center = cx.debug_bounds(selector).unwrap().center();
        cx.simulate_click(center, Modifiers::none());
        draw(cx);
    }

    fn setup(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(LievreTheme(Theme::new(SCHEMES[0].clone(), Mode::Paper)));
            lievre_gpui::ui::composer::init(cx);
        });
    }

    #[gpui::test]
    fn approving_replaces_rules_logs_the_pinned_reason_and_writes_the_markdown(
        cx: &mut TestAppContext,
    ) {
        setup(cx);
        let (view, cx) = cx.add_window_view(|window, cx| ImportView::example(false, window, cx));
        cx.simulate_resize(super::super::window_size());
        draw(cx);
        // 見本は、固定のルールを変える案を採って、理由を書いた状態。
        let dirs = view.read_with(cx, |view, _| view.dirs.clone().unwrap());
        let claude = view.read_with(cx, |view, _| view.target.clone().unwrap().claude_dir);
        click(cx, "import-approve");
        cx.read(|cx| {
            assert!(matches!(view.read(cx).phase, Phase::Done { .. }));
        });
        let rules = Rules::load(&dirs).unwrap().unwrap();
        assert_eq!(rules.version, 8);
        assert!(
            rules
                .rules
                .iter()
                .any(|rule| rule.title == "矢印だけの箇条書きにしない")
        );
        // 落とす案は、既定では採らない。
        assert!(rules.rules.iter().any(|rule| rule.id == "R05"));
        let log = std::fs::read_to_string(dirs.rules().join("changes.jsonl")).unwrap();
        assert!(log.contains("「定着した」の基準を"));
        let markdown = std::fs::read_to_string(claude.join("ja-readability.md")).unwrap();
        assert!(markdown.contains("版 8"));
        assert!(markdown.contains("矢印だけの箇条書きにしない"));
    }

    #[gpui::test]
    fn a_pinned_change_cannot_be_approved_without_a_reason_and_unpicking_everything_disables_approval(
        cx: &mut TestAppContext,
    ) {
        setup(cx);
        let (view, cx) = cx.add_window_view(|window, cx| ImportView::example(false, window, cx));
        cx.simulate_resize(super::super::window_size());
        draw(cx);
        let dirs = view.read_with(cx, |view, _| view.dirs.clone().unwrap());
        // 理由を消すと、承認しても何も変わらない。
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                if let Phase::Review(review) = &view.phase {
                    review.reasons[2].update(cx, |input, cx| input.set_text("  ", window, cx));
                }
            })
        });
        draw(cx);
        assert!(cx.debug_bounds("import-missing-reason").is_some());
        click(cx, "import-approve");
        assert_eq!(Rules::load(&dirs).unwrap().unwrap().version, 7);
        cx.read(|cx| assert!(matches!(view.read(cx).phase, Phase::Review(_))));
        // 全部外すと「採る案がありません」。
        view.update(cx, |view, cx| {
            for n in 1..=4 {
                view.toggle(n, false, cx);
            }
        });
        draw(cx);
        assert!(cx.debug_bounds("import-nothing").is_some());
        click(cx, "import-approve");
        assert_eq!(Rules::load(&dirs).unwrap().unwrap().version, 7);
    }

    #[gpui::test]
    fn a_changed_rules_version_stops_the_approval(cx: &mut TestAppContext) {
        setup(cx);
        let (view, cx) = cx.add_window_view(|window, cx| ImportView::example(false, window, cx));
        cx.simulate_resize(super::super::window_size());
        draw(cx);
        let dirs = view.read_with(cx, |view, _| view.dirs.clone().unwrap());
        let mut other = Rules::load(&dirs).unwrap().unwrap();
        other.version += 1;
        other.replace(&dirs, Local::now()).unwrap();
        click(cx, "import-approve");
        assert!(cx.debug_bounds("import-commit-error").is_some());
        assert_eq!(Rules::load(&dirs).unwrap().unwrap().version, 8);
        cx.read(|cx| assert!(matches!(view.read(cx).phase, Phase::Review(_))));
    }

    #[gpui::test]
    fn selecting_findings_runs_the_runner_and_failures_return_to_the_selection(
        cx: &mut TestAppContext,
    ) {
        use std::sync::Mutex;
        cx.background_executor.allow_parking();
        setup(cx);
        let workspace = crate::examples::import_workspace();
        let store = Findings::new(&workspace.dirs);
        let mut finding = crate::examples::finding(
            "2026-01-02-0001",
            ja_readability_core::finding::Status::Confirmed,
            ja_readability_core::finding::Source::Chat,
            "example-app",
            "上記の変更は次の PR に入れます。",
        );
        finding.tags = vec!["指示語".into()];
        store.save(&finding).unwrap();
        let calls: Arc<Mutex<Vec<usize>>> = Arc::default();
        let recorded = calls.clone();
        let (rules, set) = (workspace.rules.clone(), workspace.set.clone());
        let fail = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let failing = fail.clone();
        let runner: ImportRunner = Arc::new(move |job, _| {
            let Job::Draft(findings) = job else {
                panic!("案づくり以外は呼ばない")
            };
            recorded.lock().unwrap().push(findings.len());
            if failing.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(anyhow!("claude を起動できません"));
            }
            Ok(Outcome {
                rules: rules.clone(),
                drafted: set.clone(),
                set: set.clone(),
                notes: vec![strings::import_failed_finding(
                    "2026-01-02-0009",
                    "時間切れ",
                )],
                judge_plan: Some(JudgePlan {
                    calls: 2,
                    cached: 0,
                    pending: 4,
                }),
            })
        });
        let dirs = workspace.dirs.clone();
        let (view, cx) = cx.add_window_view(move |_, _| ImportView::new(Some(dirs), runner, None));
        cx.simulate_resize(super::super::window_size());
        draw(cx);
        // 選ぶまでは、案を作れない。
        click(cx, "import-start");
        assert!(calls.lock().unwrap().is_empty());
        let row = cx.debug_bounds("import-finding-0").unwrap();
        cx.simulate_click(
            gpui::point(row.left() + px(200.), row.center().y),
            Modifiers::none(),
        );
        draw(cx);
        cx.read(|cx| {
            let Phase::Select { chosen, .. } = &view.read(cx).phase else {
                panic!("選びの画面ではありません")
            };
            assert_eq!(chosen, &[true, false]);
        });
        click(cx, "import-start");
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while cx.debug_bounds("import-error").is_none() {
            draw(cx);
            assert!(std::time::Instant::now() < deadline, "失敗の表示");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(*calls.lock().unwrap(), vec![1]);
        // 失敗すると選びの画面に戻り、選びは残る。
        cx.read(|cx| {
            let Phase::Select { chosen, error, .. } = &view.read(cx).phase else {
                panic!("選びの画面ではありません")
            };
            assert_eq!(chosen, &[true, false]);
            assert!(error.as_deref().unwrap().contains("起動できません"));
        });
        fail.store(false, std::sync::atomic::Ordering::SeqCst);
        click(cx, "import-start");
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while cx.debug_bounds("import-proposal-1").is_none() {
            draw(cx);
            assert!(std::time::Instant::now() < deadline, "案の表示");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(cx.debug_bounds("import-notes").is_some());
        assert!(cx.debug_bounds("import-judge").is_some());
    }

    #[gpui::test]
    fn a_failed_rejudge_returns_to_the_review_with_the_picks_and_reasons(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        setup(cx);
        let (view, cx) = cx.add_window_view(|window, cx| ImportView::example(false, window, cx));
        cx.simulate_resize(super::super::window_size());
        draw(cx);
        view.update(cx, |view, cx| view.toggle(2, false, cx));
        view.read_with(cx, |view, _| view.scroll.scroll_to_bottom());
        draw(cx);
        draw(cx);
        click(cx, "import-judge");
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while cx.debug_bounds("import-commit-error").is_none() {
            draw(cx);
            if std::time::Instant::now() >= deadline {
                cx.read(|cx| {
                    let phase = match &view.read(cx).phase {
                        Phase::Select { error, .. } => format!("select {error:?}"),
                        Phase::Working { .. } => "working".into(),
                        Phase::Review(r) => format!("review {:?}", r.error),
                        Phase::Done { .. } => "done".into(),
                    };
                    panic!("失敗の表示 {phase}");
                });
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        cx.read(|cx| {
            let Phase::Review(review) = &view.read(cx).phase else {
                panic!("案の画面に戻っていません")
            };
            assert_eq!(review.picked, [true, false, true, false]);
            assert_eq!(
                review.reasons[2].read(cx).text(),
                "「定着した」の基準を、例を付けて書き足すため。ルールの狙いは変えない。"
            );
        });
    }

    #[cfg(unix)]
    #[gpui::test]
    fn a_failed_export_after_the_rules_were_replaced_says_so(cx: &mut TestAppContext) {
        use std::os::unix::fs::PermissionsExt;
        setup(cx);
        let (view, cx) = cx.add_window_view(|window, cx| ImportView::example(false, window, cx));
        cx.simulate_resize(super::super::window_size());
        draw(cx);
        let dirs = view.read_with(cx, |view, _| view.dirs.clone().unwrap());
        let claude = view.read_with(cx, |view, _| view.target.clone().unwrap().claude_dir);
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o555)).unwrap();
        click(cx, "import-approve");
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        // 書き出せない環境(root など)では、成功する。この試験は書き出せなかった場合だけ確かめる。
        cx.read(|cx| {
            let Phase::Done { problem, notes, .. } = &view.read(cx).phase else {
                panic!("終わりの画面ではありません")
            };
            if *problem {
                assert!(notes.iter().any(|note| note.contains("jr rules export")));
                assert_eq!(Rules::load(&dirs).unwrap().unwrap().version, 8);
            }
        });
    }

    #[gpui::test]
    fn a_file_changed_after_the_preview_stops_the_approval(cx: &mut TestAppContext) {
        setup(cx);
        let (view, cx) = cx.add_window_view(|window, cx| ImportView::example(false, window, cx));
        cx.simulate_resize(super::super::window_size());
        draw(cx);
        let dirs = view.read_with(cx, |view, _| view.dirs.clone().unwrap());
        let claude = view.read_with(cx, |view, _| view.target.clone().unwrap().claude_dir);
        // 承認の前に、CLAUDE.md から読み込み行が消える(書き出す差分が、見せたものと変わる)。
        let path = claude.join("CLAUDE.md");
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("ja-readability.md")
        );
        std::fs::write(&path, "# 手で書いた行\n").unwrap();
        click(cx, "import-approve");
        assert!(cx.debug_bounds("import-commit-error").is_some());
        assert_eq!(Rules::load(&dirs).unwrap().unwrap().version, 7);
    }

    #[test]
    fn the_runner_drops_findings_that_are_no_longer_importable() {
        let workspace = crate::examples::import_workspace();
        let store = Findings::new(&workspace.dirs);
        // 確定でなくなった(下書きに戻った)指摘は、画面が持っていた写しが確定でも外す。
        let mut finding = crate::examples::finding(
            "2026-01-02-0001",
            ja_readability_core::finding::Status::Draft,
            ja_readability_core::finding::Source::Chat,
            "example-app",
            "上記の変更は次の PR に入れます。",
        );
        store.save(&finding).unwrap();
        finding.status = ja_readability_core::finding::Status::Confirmed;
        let runner = claude_runner(workspace.dirs);
        let error = runner(Job::Draft(vec![finding]), &CancelHandle::default())
            .err()
            .unwrap();
        assert!(format!("{error:#}").contains("外した"));
    }

    #[test]
    fn a_trimmed_diff_shows_the_same_changes_with_the_original_line_numbers() {
        use diff_model::Kind;
        let before: String = (1..=500).map(|n| format!("行 {n}\n")).collect();
        let mut after = before.clone();
        after.push_str("@~/.claude/ja-readability.md\n");
        let full = diff_model::diff(&before, &after, 3);
        let trimmed = trimmed_diff(&before, &after);
        let changed = |diff: &diff_model::FileDiff| {
            diff.rows
                .iter()
                .filter(|row| row.kind != Kind::Context)
                .map(|row| (row.kind, row.old, row.new, row.text.clone()))
                .collect::<Vec<_>>()
        };
        assert_eq!(changed(&trimmed), changed(&full));
        assert!(trimmed.rows.len() < 10);
        assert_eq!(trimmed.hunks[0].header(), full.hunks[0].header());
        // 変わらないファイル・全部違うファイルも壊れない。
        assert!(
            trimmed_diff("a\n", "a\n")
                .rows
                .iter()
                .all(|row| row.kind == Kind::Context)
        );
        assert_eq!(changed(&trimmed_diff("a\nb\n", "c\n")).len(), 3);
    }

    #[gpui::test]
    fn a_successful_rejudge_keeps_the_picks_and_reasons_of_the_drafted_proposals(
        cx: &mut TestAppContext,
    ) {
        setup(cx);
        let (view, cx) = cx.add_window_view(|window, cx| ImportView::example(false, window, cx));
        cx.simulate_resize(super::super::window_size());
        draw(cx);
        view.update(cx, |view, cx| {
            view.toggle(2, false, cx);
            let Phase::Review(review) = std::mem::replace(
                &mut view.phase,
                Phase::Select {
                    findings: Vec::new(),
                    chosen: Vec::new(),
                    error: None,
                },
            ) else {
                panic!("案の画面ではありません")
            };
            let outcome = Outcome {
                rules: review.outcome.rules.clone(),
                drafted: review.outcome.drafted.clone(),
                set: review.outcome.set.clone(),
                notes: Vec::new(),
                judge_plan: None,
            };
            view.stash = Some(review);
            view.finish(Ok(outcome), Vec::new(), cx);
        });
        cx.read(|cx| {
            let Phase::Review(review) = &view.read(cx).phase else {
                panic!("案の画面ではありません")
            };
            assert_eq!(review.picked, [true, false, true, false]);
            assert!(review.reasons[2].read(cx).text().contains("定着した"));
        });
    }
}
