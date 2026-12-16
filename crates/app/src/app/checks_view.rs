use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Result;
use chrono::Local;
use gpui::prelude::FluentBuilder;
use gpui::{
    Context, EventEmitter, InteractiveElement, IntoElement, ParentElement, Render, SharedString,
    StatefulInteractiveElement, Styled, Task, Window, div, px,
};
use ja_readability_core::check::Check;
use ja_readability_core::matrix::{CheckStatus, Failure, MatrixReport, Tally};
use ja_readability_core::proc::{CancelGuard, CancelHandle};
use lievre_gpui::tokens::COMPACT;
use lievre_gpui::ui::banner::Banner;
use lievre_gpui::ui::button::{Badge, Button, Tone, Variant};
use lievre_gpui::ui::table::{Align, Cell, Column, Row, Table, Width};
use lievre_gpui::ui::text::{Heading, HeadingSize, Text, TextSize};
use lievre_gpui::ui::{ActiveTheme, hsla, sans};

use crate::checks::Report;
use crate::model::absolute_time;
use crate::strings;

pub(super) type CheckRunner = Arc<dyn Fn(&CancelHandle) -> Result<Option<Report>> + Send + Sync>;
pub(super) struct BackToList;

pub(super) struct ChecksView {
    runner: CheckRunner,
    state: State,
    selected: Option<SharedString>,
}

enum State {
    Empty,
    Running {
        started: Instant,
        _cancel: CancelGuard,
        _complete: Task<()>,
        _timer: Task<()>,
    },
    Ready {
        report: Report,
        at: String,
    },
    Failed(String),
}

impl EventEmitter<BackToList> for ChecksView {}

impl ChecksView {
    pub(super) fn new(runner: CheckRunner, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            runner,
            state: State::Empty,
            selected: None,
        };
        view.start(cx);
        view
    }

    #[cfg(feature = "capture")]
    pub(super) fn example(report: Report, cx: &mut Context<Self>) -> Self {
        let mut view = Self {
            runner: Arc::new(|_| Ok(Some(crate::examples::checks()))),
            state: State::Empty,
            selected: None,
        };
        view.finish(Ok(Some(report)), "2026-01-01 10:12:00".into(), cx);
        view
    }

    pub(super) fn stop(&mut self, _: &mut Context<Self>) {
        if matches!(self.state, State::Running { .. }) {
            self.state = State::Empty;
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        if matches!(self.state, State::Running { .. }) {
            return;
        }
        let runner = self.runner.clone();
        let cancel = CancelHandle::default();
        let guard = cancel.guard();
        let (send, receive) = async_channel::bounded(1);
        let thread = std::thread::Builder::new()
            .name("rule-checks".into())
            .spawn(move || {
                let _ = send.send_blocking(runner(&cancel));
            });
        if let Err(error) = thread {
            self.finish(Err(error.into()), String::new(), cx);
            return;
        }
        let started = Instant::now();
        let complete = cx.spawn(async move |view, cx| {
            let result = receive
                .recv()
                .await
                .unwrap_or_else(|error| Err(error.into()));
            let _ = view.update(cx, |view, cx| {
                view.finish(result, absolute_time(Local::now()), cx)
            });
        });
        let timer = cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if view.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        });
        self.state = State::Running {
            started,
            _cancel: guard,
            _complete: complete,
            _timer: timer,
        };
        cx.notify();
    }

    fn finish(&mut self, result: Result<Option<Report>>, at: String, cx: &mut Context<Self>) {
        self.state = match result {
            Ok(Some(report)) if !report.matrix.rules.is_empty() => {
                if !self.selected.as_ref().is_some_and(|selected| {
                    report
                        .matrix
                        .rules
                        .iter()
                        .any(|row| row.rule_id == selected.as_ref())
                }) {
                    self.selected = report
                        .matrix
                        .failures
                        .first()
                        .map(|failure| failure.rule_id.clone())
                        .or_else(|| report.matrix.rules.first().map(|row| row.rule_id.clone()))
                        .map(Into::into);
                }
                State::Ready { report, at }
            }
            Ok(_) => State::Empty,
            Err(error) => State::Failed(format!("{error:#}")),
        };
        cx.notify();
    }

    fn results(&self, report: &Report, at: &str, cx: &Context<Self>) -> impl IntoElement {
        let matrix = &report.matrix;
        let summary = summary(matrix);
        let palette = *cx.palette();
        let warnings = matrix
            .rules
            .iter()
            .filter_map(|row| {
                row.reason
                    .as_deref()
                    .map(|reason| format!("{}　{reason}", row.rule_id))
            })
            .collect::<Vec<_>>()
            .join("　/　");
        let mut table = Table::new("checks-table")
            .height(px((matrix.rules.len() as f32 * 41. + 38.).min(366.)))
            .density(COMPACT)
            .column(
                Column::new("rule")
                    .label(strings::CHECKS_COL_RULE)
                    .width(Width::Flex(1.))
                    .min_width(270.)
                    .sticky(),
            )
            .column(column("judge", strings::CHECKS_COL_JUDGE, 104.))
            .column(column("bad", strings::CHECKS_COL_BAD, 132.))
            .column(column("good", strings::CHECKS_COL_GOOD, 142.))
            .column(column("findings", strings::CHECKS_COL_FINDINGS, 168.))
            .column(column(
                "false-positives",
                strings::CHECKS_COL_FALSE_POSITIVES,
                168.,
            ))
            .column(column("accuracy", strings::CHECKS_COL_ACCURACY, 96.))
            .selectable(true)
            .selected(self.selected.clone())
            .on_select(cx.listener(|view, key: &SharedString, _, cx| {
                view.selected = Some(key.clone());
                cx.notify();
            }));
        for row in &matrix.rules {
            let rule = report
                .rules
                .rules
                .iter()
                .find(|rule| rule.id == row.rule_id);
            let judge = detector(
                &Check::parse(rule.and_then(|rule| rule.check.as_ref())),
                row.status,
            );
            let failed = matrix
                .failures
                .iter()
                .any(|failure| concerns(matrix, failure, &row.rule_id));
            // 検査できなかった・未対応のルールは、他のルールの検出が絡んでも赤にしない。
            let judge_tone = if row.status == CheckStatus::Checked && failed {
                Tone::Danger
            } else if row.status == CheckStatus::Checked {
                Tone::Info
            } else {
                Tone::Neutral
            };
            let name = rule.map_or_else(
                || row.rule_id.clone(),
                |rule| format!("{}　{}", row.rule_id, rule.title),
            );
            table = table.row(
                Row::new(row.rule_id.clone())
                    .cell(Cell::text(name))
                    .cell(Cell::badge(judge, judge_tone))
                    .cell(verdict(
                        row.own_bad_hit,
                        strings::CHECKS_HIT,
                        strings::CHECKS_MISSED,
                    ))
                    .cell(verdict(
                        row.own_good_clean,
                        strings::CHECKS_CLEAN,
                        strings::CHECKS_FALSE_POSITIVE,
                    ))
                    .cell(Cell::mono(tally(row.finding_bad)))
                    .cell(Cell::number(row.finding_good_false_positives))
                    .cell(Cell::mono(tally(row.accuracy))),
            );
        }
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(
                div()
                    .flex()
                    .gap_3()
                    .items_center()
                    .flex_wrap()
                    .child(Badge::new(strings::checks_failed(summary.failed)).tone(
                        if summary.failed > 0 {
                            Tone::Danger
                        } else {
                            Tone::Success
                        },
                    ))
                    .child(
                        Text::new(strings::checks_examples(summary.examples)).size(TextSize::Small),
                    )
                    .child(
                        Text::new(strings::checks_unavailable(summary.unavailable))
                            .size(TextSize::Small)
                            .muted(),
                    )
                    .child(
                        Text::new(strings::checks_at(at))
                            .size(TextSize::Small)
                            .muted(),
                    ),
            )
            .when(!warnings.is_empty(), |body| {
                body.child(
                    div()
                        .id("checks-warning")
                        .debug_selector(|| "checks-warning".into())
                        .border_1()
                        .border_color(hsla(palette.border))
                        .rounded_md()
                        .overflow_hidden()
                        .child(
                            Banner::new("check-notice", strings::CHECKS_WARNINGS)
                                .tone(Tone::Info)
                                .text(warnings),
                        ),
                )
            })
            .when(matrix.skipped_finding_examples > 0, |body| {
                body.child(
                    Text::new(strings::checks_skipped(matrix.skipped_finding_examples))
                        .size(TextSize::Small)
                        .muted(),
                )
            })
            .child(
                div()
                    .id("checks-grid")
                    .debug_selector(|| "checks-grid".into())
                    .flex_none()
                    .border_1()
                    .border_color(hsla(palette.border))
                    .rounded_md()
                    .overflow_hidden()
                    .child(table),
            )
            .when_some(self.selected.as_deref(), |body, selected| {
                body.child(details(matrix, selected, cx))
            })
    }
}

impl Render for ChecksView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = *cx.palette();
        let running = matches!(self.state, State::Running { .. });
        let body = match &self.state {
            State::Running { started, .. } => div()
                .id("checks-running")
                .debug_selector(|| "checks-running".into())
                .flex()
                .items_center()
                .gap_3()
                .py_4()
                .child(Badge::new(strings::CHECKS_RUNNING).tone(Tone::Info))
                .child(
                    Text::new(strings::rewrite_elapsed(started.elapsed().as_secs()))
                        .size(TextSize::Small)
                        .muted(),
                )
                .into_any_element(),
            State::Ready { report, at } => self.results(report, at, cx).into_any_element(),
            State::Empty => div()
                .id("checks-empty")
                .debug_selector(|| "checks-empty".into())
                .py_4()
                .child(Text::new(strings::CHECKS_EMPTY).muted())
                .into_any_element(),
            State::Failed(reason) => div()
                .id("checks-error")
                .debug_selector(|| "checks-error".into())
                .child(
                    Banner::new("check-error", strings::CHECKS_FAILED)
                        .tone(Tone::Danger)
                        .text(reason.clone()),
                )
                .into_any_element(),
        };
        div()
            .id("checks-view")
            .size_full()
            .flex()
            .flex_col()
            .bg(hsla(palette.bg))
            .text_color(hsla(palette.text))
            .font(sans(400))
            .child(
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
                            .id("checks-back")
                            .debug_selector(|| "checks-back".into())
                            .child(
                                Button::new("back", strings::BACK_TO_LIST)
                                    .variant(Variant::Secondary)
                                    .on_click(cx.listener(|_, _, _, cx| cx.emit(BackToList))),
                            ),
                    )
                    .child(
                        Heading::new(strings::CHECKS_TITLE)
                            .level(1)
                            .size(HeadingSize::Title),
                    )
                    .child(
                        div()
                            .id("checks-rerun")
                            .debug_selector(|| "checks-rerun".into())
                            .child(
                                Button::new("rerun", strings::CHECKS_RERUN)
                                    .disabled(running)
                                    .on_click(cx.listener(|view, _, _, cx| view.start(cx))),
                            ),
                    ),
            )
            .child(
                div()
                    .id("checks-content")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .px_6()
                    .py_4()
                    .child(
                        Text::new(strings::CHECKS_RULE)
                            .size(TextSize::Small)
                            .muted(),
                    )
                    .child(body),
            )
    }
}

fn column(key: &'static str, label: &'static str, width: f32) -> Column {
    Column::new(key)
        .label(label)
        .width(Width::Fixed(width))
        .align(Align::Center)
}

fn detector(check: &Check, status: CheckStatus) -> &'static str {
    match (check, status) {
        (_, CheckStatus::Unavailable | CheckStatus::Unchecked) => strings::CHECKS_UNAVAILABLE,
        (Check::Builtin(_), _) => strings::CHECKS_BUILTIN,
        (Check::Textlint { .. }, _) => strings::CHECKS_TEXTLINT,
        (Check::Llm, CheckStatus::Unsupported) => strings::CHECKS_UNSUPPORTED,
        (Check::Llm, _) => strings::CHECKS_LLM,
        (Check::Unchecked(_), _) => strings::CHECKS_UNAVAILABLE,
    }
}

fn tally(tally: Tally) -> String {
    if tally.total == 0 {
        "—".into()
    } else {
        format!("{}/{}", tally.hits, tally.total)
    }
}

fn verdict(value: Option<bool>, yes: &'static str, no: &'static str) -> Cell {
    match value {
        Some(true) => Cell::badge(yes, Tone::Success),
        Some(false) => Cell::badge(no, Tone::Danger),
        None => Cell::empty(),
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Summary {
    failed: usize,
    examples: usize,
    unavailable: usize,
}

fn summary(matrix: &MatrixReport) -> Summary {
    Summary {
        failed: matrix
            .failures
            .iter()
            .map(|failure| failure.example)
            .collect::<HashSet<_>>()
            .len(),
        examples: matrix.examples.len(),
        unavailable: matrix
            .rules
            .iter()
            .filter(|row| row.status != CheckStatus::Checked)
            .count(),
    }
}

fn concerns(matrix: &MatrixReport, failure: &Failure, selected: &str) -> bool {
    failure.rule_id == selected
        || matrix
            .examples
            .get(failure.example)
            .is_some_and(|example| example.rule_id == selected)
}

fn selected_failures<'a>(
    matrix: &'a MatrixReport,
    selected: &'a str,
) -> impl Iterator<Item = &'a Failure> {
    matrix
        .failures
        .iter()
        .filter(move |failure| concerns(matrix, failure, selected))
}

fn details(matrix: &MatrixReport, selected: &str, cx: &Context<ChecksView>) -> impl IntoElement {
    let palette = *cx.palette();
    let mut failures = selected_failures(matrix, selected).peekable();
    let mut panel = div()
        .id("checks-details")
        .debug_selector(|| "checks-details".into())
        .flex()
        .flex_col()
        .gap_3()
        .pb_2()
        .child(
            Heading::new(strings::checks_details(selected))
                .level(2)
                .size(HeadingSize::Subsection),
        );
    if failures.peek().is_none() {
        return panel.child(
            div()
                .id("checks-no-failures")
                .debug_selector(|| "checks-no-failures".into())
                .child(Text::new(strings::CHECKS_NO_FAILURES).muted()),
        );
    }
    for (index, failure) in failures.enumerate() {
        let Some(example) = matrix.examples.get(failure.example) else {
            continue;
        };
        let label = strings::checks_example(
            &example.rule_id,
            example.good,
            example
                .finding
                .as_ref()
                .map(|source| (source.finding_id.as_str(), source.comment_id.as_str())),
        );
        panel = panel.child(
            div()
                .id(("checks-failure", index))
                .debug_selector(move || {
                    if index == 0 {
                        "checks-failure".into()
                    } else {
                        format!("checks-failure-{index}").into()
                    }
                })
                .p_3()
                .flex()
                .flex_col()
                .gap_1()
                .bg(hsla(palette.surface))
                .border_1()
                .border_color(hsla(palette.border))
                .rounded_md()
                .child(div().flex().child(Badge::new(label).tone(Tone::Danger)))
                .child(Text::new(example.text.clone()))
                .child(
                    Text::new(strings::checks_detector(&failure.rule_id, &failure.check))
                        .size(TextSize::Small)
                        .muted(),
                )
                .when(failure.hits.is_empty(), |card| {
                    card.child(Text::new(strings::CHECKS_NO_HIT).size(TextSize::Small))
                })
                .children(failure.hits.iter().map(|hit| {
                    Text::new(strings::checks_hit(hit.start, hit.end, &hit.message))
                        .size(TextSize::Small)
                }))
                .child(Text::new(strings::CHECKS_FIX).size(TextSize::Small).muted()),
        );
    }
    panel
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn formats_badge_kinds_precision_and_summary() {
        let check = Check::parse(Some(&json!({"kind":"builtin","name":"comma-count"})));
        assert_eq!(
            detector(&check, CheckStatus::Checked),
            strings::CHECKS_BUILTIN
        );
        let check = Check::parse(Some(&json!({"kind":"textlint","rule":"prh"})));
        assert_eq!(
            detector(&check, CheckStatus::Checked),
            strings::CHECKS_TEXTLINT
        );
        assert_eq!(
            detector(&check, CheckStatus::Unavailable),
            strings::CHECKS_UNAVAILABLE
        );
        assert_eq!(
            detector(&Check::Llm, CheckStatus::Unsupported),
            strings::CHECKS_UNSUPPORTED
        );
        assert_eq!(tally(Tally { hits: 2, total: 3 }), "2/3");
        assert_eq!(tally(Tally::default()), "—");
        let report = crate::examples::checks();
        assert_eq!(
            summary(&report.matrix),
            Summary {
                failed: 2,
                examples: 18,
                unavailable: 3
            }
        );
        assert_eq!(selected_failures(&report.matrix, "R04").count(), 1);
        assert_eq!(selected_failures(&report.matrix, "R01").count(), 0);
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn opens_runs_selects_reruns_and_returns_to_the_list(cx: &mut gpui::TestAppContext) {
        use gpui::{Modifiers, VisualTestContext, point};
        use lievre_gpui::core::theme::{Mode, Theme};
        use lievre_gpui::tokens::SCHEMES;
        use lievre_gpui::ui::LievreTheme;
        use std::sync::mpsc;
        cx.background_executor.allow_parking();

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
        fn wait_for(cx: &mut VisualTestContext, selector: &'static str) {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                draw(cx);
                if cx.debug_bounds(selector).is_some() {
                    break;
                }
                assert!(Instant::now() < deadline, "{selector}");
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        let (called, calls) = mpsc::channel();
        let runner: CheckRunner = Arc::new(move |cancel| {
            let (reply, result) = mpsc::channel();
            called.send((cancel.clone(), reply)).unwrap();
            Ok(result.recv()?)
        });
        cx.update(|cx| cx.set_global(LievreTheme(Theme::new(SCHEMES[0].clone(), Mode::Paper))));
        let (root, cx) = cx.add_window_view(move |window, cx| {
            let mut view = super::super::FindingList::example(window, cx);
            view.check_runner = Some(runner);
            view
        });
        cx.simulate_resize(super::super::window_size());
        click(cx, "open-checks");
        assert!(cx.debug_bounds("checks-running").is_some());
        let (cancel, reply) = calls.recv_timeout(Duration::from_secs(2)).unwrap();
        click(cx, "checks-rerun");
        assert!(calls.try_recv().is_err());
        reply.send(Some(crate::examples::checks())).unwrap();
        wait_for(cx, "checks-grid");
        assert!(cx.debug_bounds("checks-warning").is_some());
        assert!(cx.debug_bounds("checks-failure").is_some());
        cx.read(|cx| {
            let page = &root.read(cx).checks_page.as_ref().unwrap().0;
            let State::Ready { report, .. } = &page.read(cx).state else {
                panic!("結果がありません")
            };
            assert_eq!(report.matrix.rules.len(), 8);
            assert_eq!(page.read(cx).selected.as_deref(), Some("R04"));
        });

        let grid = cx.debug_bounds("checks-grid").unwrap();
        cx.simulate_click(
            point(grid.left() + px(80.), grid.top() + px(48.)),
            Modifiers::none(),
        );
        draw(cx);
        assert!(cx.debug_bounds("checks-no-failures").is_some());
        click(cx, "checks-rerun");
        let (_, reply) = calls.recv_timeout(Duration::from_secs(2)).unwrap();
        reply.send(None).unwrap();
        wait_for(cx, "checks-empty");

        click(cx, "checks-rerun");
        let (closing, reply) = calls.recv_timeout(Duration::from_secs(2)).unwrap();
        click(cx, "checks-back");
        assert!(cancel.is_cancelled());
        assert!(closing.is_cancelled());
        reply.send(Some(crate::examples::checks())).unwrap();
        wait_for(cx, "finding-rows");
        assert!(cx.debug_bounds("checks-grid").is_none());
    }
}
