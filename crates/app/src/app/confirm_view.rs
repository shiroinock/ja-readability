use anyhow::Result;
use chrono::Local;
use gpui::prelude::FluentBuilder;
use gpui::{
    AppContext, Context, Entity, EventEmitter, InteractiveElement, IntoElement, ParentElement,
    Render, StatefulInteractiveElement, Styled, Window, div, px,
};
use ja_readability_core::finding::{Finding, Findings, Status};
use lievre_gpui::ui::button::{Badge, Button, Variant};
use lievre_gpui::ui::prose_view::ProseView;
use lievre_gpui::ui::text::{Heading, HeadingSize, Text, TextSize};
use lievre_gpui::ui::textarea::{Textarea, TextareaEvent};
use lievre_gpui::ui::{ActiveTheme, hsla, sans};

use crate::confirm::{Decision, Preview, Tags, commit, unknown_count};
use crate::model::project_name;
use crate::strings;

pub(super) enum ConfirmEvent {
    Back,
    Saved,
}

pub(super) struct ConfirmView {
    finding: Finding,
    store: Option<Findings>,
    prose: Entity<ProseView>,
    round: u32,
    unknowns: usize,
    tags: Tags,
    note: Option<Entity<Textarea>>,
    tags_failed: bool,
    save_error: Option<&'static str>,
    discard_requested: bool,
    finished: bool,
}

impl EventEmitter<ConfirmEvent> for ConfirmView {}

impl ConfirmView {
    pub(super) fn new(
        finding: Finding,
        store: Option<Findings>,
        extra_tags: Result<Vec<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (round, text) = finding
            .rounds
            .last()
            .map_or((1, finding.original.as_str()), |round| {
                (round.n, round.text.as_str())
            });
        let prose = cx.new(|cx| ProseView::new("confirm-prose", text.to_owned().into(), cx));
        let unknowns = unknown_count(text);
        let tags_failed = extra_tags.is_err();
        let tags = Tags::new(&extra_tags.unwrap_or_default(), &finding.tags);
        let note = (finding.status == Status::Draft).then(|| {
            let input = cx.new(|cx| {
                let mut input = Textarea::new(strings::CONFIRM_NOTE, cx)
                    .placeholder(strings::NOTE_PLACEHOLDER)
                    .min_lines(3)
                    .max_lines(6);
                if let Some(note) = &finding.note {
                    input.set_text(note, window, cx);
                }
                input
            });
            cx.subscribe(&input, |_, _, event, cx| {
                if *event == TextareaEvent::Changed {
                    cx.notify();
                }
            })
            .detach();
            input
        });
        Self {
            finding,
            store,
            prose,
            round,
            unknowns,
            tags,
            note,
            tags_failed,
            save_error: None,
            discard_requested: false,
            finished: false,
        }
    }

    pub(super) fn finding(&self) -> &Finding {
        &self.finding
    }

    fn save(&mut self, discard: bool, cx: &mut Context<Self>) {
        let Some(note) = &self.note else { return };
        if self.finished {
            return;
        }
        if discard && !self.discard_requested {
            self.discard_requested = true;
            cx.notify();
            return;
        }
        let Some(store) = &self.store else { return };
        let decision = if discard {
            Decision::Discard
        } else {
            Decision::Confirm {
                tags: &self.tags.selected,
                note: note.read(cx).text(),
            }
        };
        match commit(store, &self.finding, decision, Local::now()) {
            Ok(finding) => {
                self.finished = true;
                self.finding = finding;
                cx.emit(ConfirmEvent::Saved);
            }
            Err(error) => {
                let message = if error.to_string() == strings::CONFIRM_CHANGED {
                    strings::CONFIRM_CHANGED
                } else {
                    strings::CONFIRM_SAVE_FAILED
                };
                self.save_error = Some(message);
                cx.notify();
            }
        }
    }

    fn tag_options(&self, cx: &Context<Self>) -> impl IntoElement {
        let palette = *cx.palette();
        div()
            .flex()
            .flex_wrap()
            .gap_2()
            .children(self.tags.options.iter().enumerate().map(|(index, tag)| {
                let checked = self.tags.selected.contains(tag);
                let selector = format!("confirm-tag-{index}");
                div()
                    .id(gpui::SharedString::from(selector.clone()))
                    .debug_selector(|| selector)
                    .role(gpui::Role::CheckBox)
                    .aria_label(tag.clone())
                    .aria_toggled(if checked {
                        gpui::Toggled::True
                    } else {
                        gpui::Toggled::False
                    })
                    .focusable()
                    .tab_stop(true)
                    .cursor_pointer()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_2()
                    .rounded_full()
                    .border_1()
                    .border_color(hsla(if checked {
                        palette.focus
                    } else {
                        palette.border
                    }))
                    .bg(hsla(if checked {
                        palette.accent_soft
                    } else {
                        palette.surface_raised
                    }))
                    .hover(move |chip| chip.bg(hsla(palette.surface_sunken)))
                    .focus_visible(move |chip| chip.border_color(hsla(palette.focus)).underline())
                    .px_3()
                    .py_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(px(15.))
                            .flex_none()
                            .rounded_sm()
                            .border_1()
                            .border_color(hsla(palette.border_strong))
                            .when(checked, |mark| {
                                mark.bg(hsla(palette.accent))
                                    .text_color(hsla(palette.on_accent))
                                    .text_size(px(11.))
                                    .child("✓")
                            }),
                    )
                    .child(Text::new(tag.clone()).size(TextSize::Small))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.tags.set(index, !checked);
                        view.discard_requested = false;
                        cx.notify();
                    }))
            }))
    }
}

impl Render for ConfirmView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = *cx.palette();
        let editable = self.note.is_some();
        let (tags, note) = match &self.note {
            Some(input) => (&self.tags.selected, input.read(cx).text()),
            None => (
                &self.finding.tags,
                self.finding.note.as_deref().unwrap_or_default(),
            ),
        };
        let preview = Preview::new(&self.finding, tags, note);
        div()
            .size_full()
            .flex()
            .flex_col()
            .font(sans(400))
            .text_color(hsla(palette.text))
            .bg(hsla(palette.bg))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .px_6()
                    .py_4()
                    .bg(hsla(palette.surface))
                    .border_b_1()
                    .border_color(hsla(palette.border))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                Text::new(format!(
                                    "{} · {}",
                                    project_name(&self.finding.project.name),
                                    strings::finding_id(preview.id)
                                ))
                                .size(TextSize::Small)
                                .muted(),
                            )
                            .child(
                                Heading::new(if editable {
                                    strings::CONFIRM_TITLE
                                } else {
                                    strings::CONFIRMED_TITLE
                                })
                                .level(1)
                                .size(HeadingSize::Title),
                            ),
                    )
                    .child(Badge::new(strings::status(self.finding.status))),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .p_5()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_3()
                                    .child(Heading::new(strings::final_round(self.round)).level(2))
                                    .child(Badge::new(strings::unknowns(self.unknowns))),
                            )
                            .when(self.unknowns > 0, |body| {
                                body.child(
                                    Text::new(if editable {
                                        strings::CONFIRM_UNKNOWN_HINT
                                    } else {
                                        strings::CONFIRMED_UNKNOWN_HINT
                                    })
                                    .size(TextSize::Small)
                                    .muted(),
                                )
                            })
                            .child(
                                div()
                                    .id("confirm-body")
                                    .debug_selector(|| "confirm-body".into())
                                    .flex_1()
                                    .min_h_0()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(hsla(palette.border))
                                    .bg(hsla(palette.surface_raised))
                                    .overflow_hidden()
                                    .child(self.prose.clone()),
                            ),
                    )
                    .child(
                        div()
                            .id("confirm-fields")
                            .flex_none()
                            .w(px(450.))
                            .max_w(gpui::relative(0.52))
                            .min_h_0()
                            .flex()
                            .flex_col()
                            .gap_5()
                            .p_5()
                            .overflow_y_scroll()
                            .bg(hsla(palette.surface))
                            .border_l_1()
                            .border_color(hsla(palette.border))
                            .when_some(self.note.clone(), |panel, input| {
                                panel
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .child(Heading::new(strings::TAGS).level(2))
                                            .child(self.tag_options(cx))
                                            .child(
                                                Text::new(strings::CONFIRM_TAGS_HINT)
                                                    .size(TextSize::Small)
                                                    .muted(),
                                            )
                                            .when(self.tags_failed, |tags| {
                                                tags.child(Text::new(strings::CONFIRM_TAGS_FAILED))
                                            }),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .child(Heading::new(strings::CONFIRM_NOTE).level(2))
                                            .child(
                                                div()
                                                    .id("confirm-note")
                                                    .debug_selector(|| "confirm-note".into())
                                                    .child(input),
                                            ),
                                    )
                            })
                            .child(
                                div()
                                    .id("confirm-preview")
                                    .debug_selector(|| "confirm-preview".into())
                                    .flex()
                                    .flex_col()
                                    .gap_2()
                                    .child(
                                        Heading::new(if editable {
                                            strings::CONFIRM_PREVIEW
                                        } else {
                                            strings::CONFIRMED_PREVIEW
                                        })
                                        .level(2),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_col()
                                            .gap_2()
                                            .rounded_md()
                                            .p_3()
                                            .bg(hsla(palette.surface_raised))
                                            .border_1()
                                            .border_color(hsla(palette.border))
                                            .child(preview_row("id", preview.id.to_owned()))
                                            .child(preview_row("status", "confirmed".to_owned()))
                                            .child(preview_row(
                                                "rounds",
                                                strings::preview_rounds(
                                                    preview.rounds,
                                                    preview.comments,
                                                ),
                                            ))
                                            .child(preview_row(
                                                "tags",
                                                if preview.tags.is_empty() {
                                                    strings::EMPTY_FIELD.into()
                                                } else {
                                                    preview.tags.join("、")
                                                },
                                            ))
                                            .child(preview_row(
                                                "note",
                                                if preview.note.trim().is_empty() {
                                                    strings::EMPTY_FIELD.into()
                                                } else {
                                                    preview.note.to_owned()
                                                },
                                            )),
                                    ),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap_3()
                    .px_6()
                    .py_3()
                    .bg(hsla(palette.surface))
                    .border_t_1()
                    .border_color(hsla(palette.border))
                    .child(
                        div()
                            .id("confirm-back")
                            .debug_selector(|| "confirm-back".into())
                            .child(
                                Button::new(
                                    "back",
                                    if editable {
                                        strings::back_to_round(self.round)
                                    } else {
                                        strings::BACK_TO_LIST.into()
                                    },
                                )
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(ConfirmEvent::Back))),
                            ),
                    )
                    .when_some(self.save_error, |bar, error| {
                        bar.child(
                            div()
                                .id("confirm-error")
                                .debug_selector(|| "confirm-error".into())
                                .child(Text::new(error)),
                        )
                    })
                    .child(div().flex_1())
                    .when(editable, |bar| {
                        bar.when(self.discard_requested, |bar| {
                            bar.child(Text::new(strings::DISCARD_FINDING_PROMPT)).child(
                                Button::new("keep-finding", strings::CANCEL).on_click(cx.listener(
                                    |view, _, _, cx| {
                                        view.discard_requested = false;
                                        cx.notify();
                                    },
                                )),
                            )
                        })
                        .child(
                            div()
                                .id("confirm-discard")
                                .debug_selector(|| "confirm-discard".into())
                                .child(
                                    Button::new(
                                        "discard",
                                        if self.discard_requested {
                                            strings::CONFIRM_DISCARD_FINDING
                                        } else {
                                            strings::DISCARD_FINDING
                                        },
                                    )
                                    .variant(if self.discard_requested {
                                        Variant::Danger
                                    } else {
                                        Variant::Ghost
                                    })
                                    .disabled(self.finished)
                                    .on_click(cx.listener(|view, _, _, cx| view.save(true, cx))),
                                ),
                        )
                        .child(
                            div()
                                .id("confirm-save")
                                .debug_selector(|| "confirm-save".into())
                                .child(
                                    Button::new("save", strings::CONFIRM)
                                        .variant(Variant::Primary)
                                        .disabled(self.finished)
                                        .on_click(
                                            cx.listener(|view, _, _, cx| view.save(false, cx)),
                                        ),
                                ),
                        )
                    }),
            )
    }
}

fn preview_row(label: &'static str, value: String) -> impl IntoElement {
    div()
        .flex()
        .gap_2()
        .child(
            div()
                .w(px(62.))
                .flex_none()
                .child(Text::new(label).size(TextSize::Small).muted()),
        )
        .child(
            div()
                .min_w_0()
                .flex_1()
                .child(Text::new(value).size(TextSize::Small)),
        )
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use lievre_gpui::core::theme::Mode;

    use super::*;
    use crate::app::{FindingList, load_theme, window_size};
    use crate::examples::{confirmation, temporary_dirs};
    use crate::model::Model;

    const ID: &str = "2026-01-01-0042";
    const ROW: &str = "finding-2026-01-01-0042";

    struct Fixture {
        _temp: tempfile::TempDir,
        store: Findings,
        root: Entity<FindingList>,
    }

    impl Fixture {
        fn open(cx: &mut TestAppContext) -> (Self, &mut VisualTestContext) {
            let temp = tempfile::tempdir().unwrap();
            let dirs = temporary_dirs(temp.path());
            let store = Findings::new(&dirs);
            std::fs::create_dir_all(&dirs.config).unwrap();
            std::fs::write(dirs.config_file(), "[tags]\nextra = ['用語']\n").unwrap();
            let mut finding = confirmation();
            finding.tags.clear();
            finding.note = None;
            store.save(&finding).unwrap();
            cx.update(|cx| load_theme(cx, Mode::Paper));
            let (root, cx) = cx.add_window_view(move |window, cx| {
                FindingList::attach(window, cx);
                FindingList {
                    dirs: Some(dirs),
                    model: Model::new(vec![finding], Default::default()),
                    ..Default::default()
                }
            });
            cx.simulate_resize(window_size());
            click(cx, ROW);
            click(cx, "annotate-confirm");
            (
                Self {
                    _temp: temp,
                    store,
                    root,
                },
                cx,
            )
        }

        fn current(&self) -> Finding {
            self.store.load(ID).unwrap()
        }

        fn page(&self, cx: &mut VisualTestContext) -> Entity<ConfirmView> {
            cx.read(|cx| self.root.read(cx).confirmation.as_ref().unwrap().0.clone())
        }
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        draw(cx);
        let bounds = cx.debug_bounds(selector).unwrap();
        cx.simulate_click(bounds.center(), Modifiers::none());
        draw(cx);
    }

    #[gpui::test]
    fn confirms_from_the_last_round_and_reopens_read_only(cx: &mut TestAppContext) {
        let (fixture, cx) = Fixture::open(cx);
        assert!(cx.debug_bounds("confirm-body").is_some());
        click(cx, "confirm-back");
        assert!(cx.debug_bounds("annotate-confirm").is_some());
        click(cx, "annotate-confirm");
        click(cx, "confirm-tag-0");
        click(cx, "confirm-tag-7");
        click(cx, "confirm-note");
        cx.simulate_input("日付の例を残す。\nエラー名も残す。");
        let page = fixture.page(cx);
        cx.read(|cx| assert_eq!(page.read(cx).unknowns, 1));
        click(cx, "confirm-save");

        let saved = fixture.current();
        assert_eq!(saved.status, Status::Confirmed);
        assert_eq!(saved.tags, ["指示語", "用語"]);
        assert_eq!(
            saved.note.as_deref(),
            Some("日付の例を残す。\nエラー名も残す。")
        );
        assert!(
            chrono::DateTime::parse_from_rfc3339(saved.confirmed_at.as_deref().unwrap()).is_ok()
        );
        cx.read(|cx| {
            assert_eq!(
                fixture.root.read(cx).model.finding(ID).unwrap().status,
                Status::Confirmed
            )
        });
        // 古い画面のイベントが二度届いても、保存済みの画面は再保存しない。
        cx.update(|_, cx| page.update(cx, |view, cx| view.save(false, cx)));
        assert_eq!(fixture.current(), saved);
        click(cx, ROW);
        assert!(cx.debug_bounds("confirm-body").is_some());
        assert!(cx.debug_bounds("confirm-preview").is_some());
        for selector in [
            "confirm-note",
            "confirm-tag-0",
            "confirm-save",
            "confirm-discard",
            "annotate-rewrite",
            "annotate-prose",
        ] {
            assert!(cx.debug_bounds(selector).is_none(), "{selector}");
        }
        click(cx, "confirm-back");
        assert!(cx.debug_bounds(ROW).is_some());
    }

    #[gpui::test]
    fn failed_save_keeps_the_form_and_allows_retry(cx: &mut TestAppContext) {
        let (fixture, cx) = Fixture::open(cx);
        click(cx, "confirm-tag-0");
        click(cx, "confirm-note");
        cx.simulate_input("戻り値を明記した。");
        let directory = temporary_dirs(fixture._temp.path()).findings().join("2026");
        let moved = directory.with_extension("example");
        std::fs::rename(&directory, &moved).unwrap();
        click(cx, "confirm-save");
        assert!(cx.debug_bounds("confirm-error").is_some());
        assert!(cx.debug_bounds("confirm-note").is_some());
        std::fs::rename(&moved, &directory).unwrap();
        assert_eq!(fixture.current().status, Status::Draft);
        click(cx, "confirm-save");
        let saved = fixture.current();
        assert_eq!(saved.status, Status::Confirmed);
        assert_eq!(saved.tags, ["指示語"]);
        assert_eq!(saved.note.as_deref(), Some("戻り値を明記した。"));
    }

    #[gpui::test]
    fn discards_on_the_second_press_and_returns_to_the_list(cx: &mut TestAppContext) {
        let (fixture, cx) = Fixture::open(cx);
        click(cx, "confirm-discard");
        assert_eq!(fixture.current().status, Status::Draft);
        assert!(cx.debug_bounds("confirm-discard").is_some());
        click(cx, "confirm-discard");
        assert_eq!(fixture.current().status, Status::Discarded);
        cx.read(|cx| {
            assert_eq!(
                fixture.root.read(cx).model.finding(ID).unwrap().status,
                Status::Discarded
            )
        });
        assert!(cx.debug_bounds(ROW).is_some());
    }
}
