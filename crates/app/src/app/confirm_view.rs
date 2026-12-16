use std::sync::Arc;

use anyhow::Result;
use chrono::Local;
use gpui::prelude::FluentBuilder;
use gpui::{
    AppContext, Context, Entity, EventEmitter, InteractiveElement, IntoElement, ParentElement,
    Render, StatefulInteractiveElement, Styled, Task, Window, div, px,
};
use ja_readability_core::claude_cli::ClaudeCli;
use ja_readability_core::dirs::Dirs;
use ja_readability_core::finding::{Finding, Findings};
use ja_readability_core::proc::CancelGuard;
use ja_readability_core::tags::TagRequest;
use lievre_gpui::ui::button::{Badge, Button, Variant};
use lievre_gpui::ui::prose_view::ProseView;
use lievre_gpui::ui::text::{Heading, HeadingSize, Text, TextSize};
use lievre_gpui::ui::textarea::{Textarea, TextareaEvent};
use lievre_gpui::ui::{ActiveTheme, hsla, sans};

use crate::confirm::{
    Decision, Preview, Tags, can_confirm, can_discard, commit, discard_comment_draft,
    read_for_decision, read_previewed, unknown_count,
};
use crate::model::project_name;
use crate::strings;

pub(super) enum ConfirmEvent {
    Back,
    Saved,
    CommentDraftDiscarded,
}

/// タグの案を作る口。試験と見本では作り物に差し替える。
pub(super) type TagSuggester = Arc<dyn Fn(&TagRequest) -> Result<Vec<String>> + Send + Sync>;

pub(super) fn claude_suggester(dirs: Dirs) -> TagSuggester {
    Arc::new(move |request| Ok(ClaudeCli::from_dirs(&dirs)?.suggest_tags(request)?))
}

enum Suggestion {
    /// 案を頼まない画面(確定済み・破棄だけ)。
    Off,
    Waiting {
        _cancel: CancelGuard,
        _complete: Task<()>,
    },
    Ready(Vec<String>),
    Failed,
}

pub(super) struct ConfirmView {
    finding: Finding,
    store: Option<Findings>,
    prose: Entity<ProseView>,
    round: u32,
    unknowns: usize,
    tags: Tags,
    suggestion: Suggestion,
    note: Option<Entity<Textarea>>,
    tags_failed: bool,
    save_error: Option<&'static str>,
    discard_requested: bool,
    discard_draft_requested: bool,
    finished: bool,
}

impl EventEmitter<ConfirmEvent> for ConfirmView {}

impl ConfirmView {
    pub(super) fn new(
        finding: Finding,
        store: Option<Findings>,
        extra_tags: Result<Vec<String>>,
        suggester: Option<TagSuggester>,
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
        let note = can_confirm(&finding).then(|| {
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
            cx.subscribe(&input, |view, _, event, cx| {
                if *event == TextareaEvent::Changed {
                    view.discard_requested = false;
                    view.discard_draft_requested = false;
                    cx.notify();
                }
            })
            .detach();
            input
        });
        let mut view = Self {
            finding,
            store,
            prose,
            round,
            unknowns,
            tags,
            suggestion: Suggestion::Off,
            note,
            tags_failed,
            save_error: None,
            discard_requested: false,
            discard_draft_requested: false,
            finished: false,
        };
        if view.note.is_some()
            && let Some(suggester) = suggester
        {
            view.request_suggestion(suggester, cx);
        }
        view
    }

    fn request_suggestion(&mut self, suggester: TagSuggester, cx: &mut Context<Self>) {
        // 選べるタグは、初期のタグと設定のタグだけ(指摘に残っていた古いタグは渡さない)。
        let request = TagRequest::new(&self.finding, self.tags.candidates.clone());
        let cancel = request.cancel.guard();
        let (send, receive) = async_channel::bounded(1);
        let thread = std::thread::Builder::new()
            .name("jr-tags".into())
            .spawn(move || {
                let _ = send.send_blocking(suggester(&request));
            });
        if thread.is_err() {
            self.suggestion = Suggestion::Failed;
            return;
        }
        let complete = cx.spawn(async move |view, cx| {
            let result = receive.recv().await;
            let _ = view.update(cx, |view, cx| {
                view.suggestion = match result {
                    Ok(Ok(tags)) => {
                        view.tags.suggest(&tags);
                        Suggestion::Ready(tags)
                    }
                    Ok(Err(error)) => {
                        eprintln!("jr: タグの案を作れない: {error:#}");
                        Suggestion::Failed
                    }
                    Err(_) => Suggestion::Failed,
                };
                view.discard_requested = false;
                view.discard_draft_requested = false;
                cx.notify();
            });
        });
        self.suggestion = Suggestion::Waiting {
            _cancel: cancel,
            _complete: complete,
        };
    }

    /// 待っている呼び出しを止める(画面やアプリを閉じるとき)。
    pub(super) fn stop_suggestion(&mut self) {
        if matches!(self.suggestion, Suggestion::Waiting { .. }) {
            self.suggestion = Suggestion::Off;
        }
    }

    #[cfg(feature = "capture")]
    pub(super) fn show_sample_suggestion(&mut self, tags: Vec<String>, cx: &mut Context<Self>) {
        self.tags.suggest(&tags);
        self.suggestion = Suggestion::Ready(tags);
        cx.notify();
    }

    fn suggested(&self) -> Option<&[String]> {
        match &self.suggestion {
            Suggestion::Ready(tags) => Some(tags),
            _ => None,
        }
    }

    pub(super) fn finding(&self) -> &Finding {
        &self.finding
    }

    fn save(&mut self, discard: bool, cx: &mut Context<Self>) {
        if self.finished {
            return;
        }
        let Some(store) = &self.store else { return };
        self.discard_draft_requested = false;
        let decision = if discard {
            Decision::Discard
        } else {
            let Some(note) = &self.note else { return };
            Decision::Confirm {
                tags: &self.tags.selected,
                suggested: match &self.suggestion {
                    Suggestion::Ready(tags) => Some(tags),
                    _ => None,
                },
                note: note.read(cx).text(),
            }
        };
        if discard && !self.discard_requested {
            match read_for_decision(store, &self.finding, &decision) {
                Ok(_) => {
                    self.discard_requested = true;
                    self.save_error = None;
                    cx.notify();
                }
                Err(error) => self.report_save_error(&error, discard, cx),
            }
            return;
        }
        match commit(store, &self.finding, decision, Local::now()) {
            Ok(finding) => {
                self.finished = true;
                self.stop_suggestion();
                self.finding = finding;
                cx.emit(ConfirmEvent::Saved);
            }
            Err(error) => self.report_save_error(&error, discard, cx),
        }
    }

    fn discard_saved_draft(&mut self, cx: &mut Context<Self>) {
        let Some(store) = &self.store else { return };
        if self.finished {
            return;
        }
        match discard_comment_draft(store, &self.finding, self.discard_draft_requested) {
            Ok(Some(finding)) => {
                self.finding = finding;
                self.save_error = None;
                self.discard_requested = false;
                self.discard_draft_requested = false;
                cx.emit(ConfirmEvent::CommentDraftDiscarded);
                cx.notify();
            }
            Ok(None) => {
                self.discard_requested = false;
                self.discard_draft_requested = true;
                cx.notify();
            }
            Err(error) => self.report_save_error(
                &error,
                self.preview_status() == strings::PREVIEW_DISCARDED,
                cx,
            ),
        }
    }

    fn report_save_error(&mut self, error: &anyhow::Error, discard: bool, cx: &mut Context<Self>) {
        let message = match error.to_string().as_str() {
            strings::CONFIRM_CHANGED => strings::CONFIRM_CHANGED,
            strings::CONFIRM_COMMENT_DRAFT if discard => {
                strings::DISCARD_FINDING_WITH_COMMENT_DRAFT
            }
            strings::CONFIRM_COMMENT_DRAFT => strings::CONFIRM_COMMENT_DRAFT,
            _ => strings::CONFIRM_SAVE_FAILED,
        };
        self.save_error = Some(message);
        if matches!(
            message,
            strings::CONFIRM_COMMENT_DRAFT | strings::DISCARD_FINDING_WITH_COMMENT_DRAFT
        ) && let Some(store) = &self.store
        {
            match read_previewed(store, &self.finding) {
                Ok(finding) if finding.status == self.finding.status => {
                    self.finding = finding;
                }
                Ok(_) => self.save_error = Some(strings::CONFIRM_CHANGED),
                Err(error) if error.to_string() == strings::CONFIRM_CHANGED => {
                    self.save_error = Some(strings::CONFIRM_CHANGED);
                }
                Err(_) => {}
            }
        }
        self.discard_requested = false;
        self.discard_draft_requested = false;
        cx.notify();
    }

    fn comment_draft_actions(&self, cx: &Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap_2()
            .when(self.discard_draft_requested, |panel| {
                panel.child(
                    div()
                        .id("confirm-discard-draft-prompt")
                        .debug_selector(|| "confirm-discard-draft-prompt".into())
                        .child(Text::new(strings::DISCARD_SAVED_COMMENT_DRAFT_PROMPT)),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .when(self.discard_draft_requested, |actions| {
                        actions.child(
                            div()
                                .id("confirm-keep-comment-draft")
                                .debug_selector(|| "confirm-keep-comment-draft".into())
                                .child(
                                    Button::new("keep-comment-draft", strings::CANCEL).on_click(
                                        cx.listener(|view, _, _, cx| {
                                            view.discard_draft_requested = false;
                                            cx.notify();
                                        }),
                                    ),
                                ),
                        )
                    })
                    .child(
                        div()
                            .id("confirm-discard-comment-draft")
                            .debug_selector(|| "confirm-discard-comment-draft".into())
                            .child(
                                Button::new(
                                    "discard-comment-draft",
                                    strings::DISCARD_SAVED_COMMENT_DRAFT,
                                )
                                .variant(if self.discard_draft_requested {
                                    Variant::Danger
                                } else {
                                    Variant::Secondary
                                })
                                .on_click(
                                    cx.listener(|view, _, _, cx| view.discard_saved_draft(cx)),
                                ),
                            ),
                    ),
            )
    }

    fn preview_status(&self) -> &'static str {
        if self.discard_requested || (self.note.is_none() && can_discard(&self.finding)) {
            strings::PREVIEW_DISCARDED
        } else {
            strings::PREVIEW_CONFIRMED
        }
    }

    fn draft_warning(&self, has_comment_draft: bool) -> Option<&'static str> {
        if !can_discard(&self.finding) {
            return None;
        }
        match self.save_error {
            Some(
                warning @ (strings::CONFIRM_COMMENT_DRAFT
                | strings::DISCARD_FINDING_WITH_COMMENT_DRAFT),
            ) => Some(warning),
            _ if has_comment_draft && self.preview_status() == strings::PREVIEW_DISCARDED => {
                Some(strings::DISCARD_FINDING_WITH_COMMENT_DRAFT)
            }
            _ if has_comment_draft => Some(strings::CONFIRM_COMMENT_DRAFT),
            _ => None,
        }
    }

    fn suggestion_note(&self) -> Option<&'static str> {
        match &self.suggestion {
            Suggestion::Off => None,
            Suggestion::Waiting { .. } => Some(strings::SUGGESTING_TAGS),
            Suggestion::Ready(tags) if tags.is_empty() => Some(strings::SUGGESTED_NOTHING),
            Suggestion::Ready(_) => Some(strings::SUGGESTED_TAGS),
            Suggestion::Failed => Some(strings::SUGGEST_FAILED),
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
                let suggested = self.suggested().is_some_and(|tags| tags.contains(tag));
                let selector = format!("confirm-tag-{index}");
                div()
                    .id(gpui::SharedString::from(selector.clone()))
                    .debug_selector(|| selector)
                    .role(gpui::Role::CheckBox)
                    .aria_label(if suggested {
                        strings::suggested_tag(tag)
                    } else {
                        tag.clone()
                    })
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
                    .when(suggested, |chip| {
                        chip.child(
                            div()
                                .debug_selector(move || format!("confirm-suggested-{index}"))
                                .child(
                                    Text::new(strings::SUGGESTED_MARK)
                                        .size(TextSize::Small)
                                        .muted(),
                                ),
                        )
                    })
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.tags.set(index, !checked);
                        view.discard_requested = false;
                        view.discard_draft_requested = false;
                        cx.notify();
                    }))
            }))
    }
}

impl Render for ConfirmView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = *cx.palette();
        let editable = self.note.is_some();
        let discardable = can_discard(&self.finding);
        let (tags, note) = match &self.note {
            Some(input) => (&self.tags.selected, input.read(cx).text().trim()),
            None => (
                &self.finding.tags,
                self.finding.note.as_deref().unwrap_or_default(),
            ),
        };
        let suggested = if editable {
            self.suggested()
        } else {
            self.finding.suggested_tags.as_deref()
        };
        let suggested = suggested.map(|tags| {
            if tags.is_empty() {
                strings::EMPTY_FIELD.to_owned()
            } else {
                tags.join("、")
            }
        });
        let preview = Preview::new(&self.finding, tags, note);
        let draft_warning = self.draft_warning(preview.has_comment_draft);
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
                                } else if discardable {
                                    strings::DISCARD_TITLE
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
                                            .when_some(self.suggestion_note(), |tags, note| {
                                                tags.child(
                                                    div()
                                                        .id("confirm-suggestion")
                                                        .debug_selector(|| {
                                                            "confirm-suggestion".into()
                                                        })
                                                        .child(
                                                            Text::new(note)
                                                                .size(TextSize::Small)
                                                                .muted(),
                                                        ),
                                                )
                                            })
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
                                        Heading::new(if discardable {
                                            strings::CONFIRM_PREVIEW
                                        } else {
                                            strings::CONFIRMED_PREVIEW
                                        })
                                        .level(2),
                                    )
                                    .when_some(draft_warning, |panel, warning| {
                                        panel.child(
                                            div()
                                                .id("confirm-comment-draft")
                                                .debug_selector(|| "confirm-comment-draft".into())
                                                .flex()
                                                .flex_col()
                                                .gap_2()
                                                .child(Text::new(warning))
                                                .when(preview.has_comment_draft, |notice| {
                                                    notice.child(self.comment_draft_actions(cx))
                                                }),
                                        )
                                    })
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
                                            .child(preview_row(
                                                "status",
                                                self.preview_status().into(),
                                            ))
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
                                            .when_some(suggested, |preview, suggested| {
                                                preview.child(preview_row("suggested", suggested))
                                            })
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
                                    if discardable {
                                        strings::back_to_round(self.round)
                                    } else {
                                        strings::BACK_TO_LIST.into()
                                    },
                                )
                                .on_click(cx.listener(|_, _, _, cx| cx.emit(ConfirmEvent::Back))),
                            ),
                    )
                    .when_some(
                        self.save_error
                            .filter(|error| Some(*error) != draft_warning),
                        |bar, error| {
                            bar.child(
                                div()
                                    .id("confirm-error")
                                    .debug_selector(|| "confirm-error".into())
                                    .child(Text::new(error)),
                            )
                        },
                    )
                    .child(div().flex_1())
                    .when(discardable, |bar| {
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
                                    .disabled(self.finished || preview.has_comment_draft)
                                    .on_click(cx.listener(|view, _, _, cx| view.save(true, cx))),
                                ),
                        )
                    })
                    .when(editable, |bar| {
                        bar.child(
                            div()
                                .id("confirm-save")
                                .debug_selector(|| "confirm-save".into())
                                .child(
                                    Button::new("save", strings::CONFIRM)
                                        .variant(Variant::Primary)
                                        .disabled(self.finished || preview.has_comment_draft)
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
                .w(px(72.))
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
    use std::sync::Mutex;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::time::{Duration, Instant};

    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use ja_readability_core::finding::Status;
    use lievre_gpui::core::theme::Mode;

    use super::*;
    use crate::annotate::DraftComment;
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

    fn fake_suggester(
        result: std::result::Result<Vec<&'static str>, &'static str>,
    ) -> (TagSuggester, Receiver<TagRequest>, Sender<()>) {
        let (seen, requests) = mpsc::channel();
        let (release, wait) = mpsc::channel::<()>();
        let wait = Mutex::new(wait);
        let suggester: TagSuggester = Arc::new(move |request: &TagRequest| {
            seen.send(request.clone()).unwrap();
            while !request.cancel.is_cancelled() {
                if wait
                    .lock()
                    .unwrap()
                    .recv_timeout(Duration::from_millis(5))
                    .is_ok()
                {
                    return match &result {
                        Ok(tags) => Ok(tags.iter().map(|tag| (*tag).into()).collect()),
                        Err(message) => Err(anyhow::anyhow!(*message)),
                    };
                }
            }
            Err(anyhow::anyhow!("取り消し"))
        });
        (suggester, requests, release)
    }

    fn wait_for_suggestion(cx: &mut VisualTestContext, page: &Entity<ConfirmView>) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            draw(cx);
            if cx.read(|cx| !matches!(page.read(cx).suggestion, Suggestion::Waiting { .. })) {
                return;
            }
            assert!(Instant::now() < deadline, "案が届かない");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    impl Fixture {
        fn open(cx: &mut TestAppContext) -> (Self, &mut VisualTestContext) {
            Self::open_with(cx, |_| {})
        }

        fn open_with(
            cx: &mut TestAppContext,
            prepare: impl FnOnce(&mut Finding),
        ) -> (Self, &mut VisualTestContext) {
            Self::open_suggesting(cx, None, prepare)
        }

        fn open_suggesting(
            cx: &mut TestAppContext,
            suggester: Option<TagSuggester>,
            prepare: impl FnOnce(&mut Finding),
        ) -> (Self, &mut VisualTestContext) {
            cx.background_executor.allow_parking();
            let temp = tempfile::tempdir().unwrap();
            let dirs = temporary_dirs(temp.path());
            let store = Findings::new(&dirs);
            std::fs::create_dir_all(&dirs.config).unwrap();
            std::fs::write(dirs.config_file(), "[tags]\nextra = ['用語']\n").unwrap();
            let mut finding = confirmation();
            finding.tags.clear();
            finding.note = None;
            prepare(&mut finding);
            store.save(&finding).unwrap();
            cx.update(|cx| load_theme(cx, Mode::Paper));
            let (root, cx) = cx.add_window_view(move |window, cx| {
                FindingList::attach(window, cx);
                FindingList {
                    dirs: Some(dirs),
                    model: Model::new(vec![finding], Default::default()),
                    tag_suggester: suggester,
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
        let page = fixture.page(cx);
        assert_eq!(
            cx.read(|cx| page.read(cx).preview_status()),
            strings::PREVIEW_CONFIRMED
        );
        click(cx, "confirm-discard");
        assert_eq!(fixture.current().status, Status::Draft);
        assert!(cx.debug_bounds("confirm-discard").is_some());
        assert_eq!(
            cx.read(|cx| page.read(cx).preview_status()),
            strings::PREVIEW_DISCARDED
        );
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

    #[gpui::test]
    fn both_actions_offer_to_discard_a_draft_added_after_opening(cx: &mut TestAppContext) {
        for discard in [false, true] {
            let (fixture, window) = Fixture::open(cx);
            let page = fixture.page(window);
            if discard {
                click(window, "confirm-discard");
                assert!(window.read(|cx| page.read(cx).discard_requested));
            }
            let mut current = fixture.current();
            DraftComment {
                range: ja_readability_core::finding::Range { start: 2, end: 11 },
                body: "日付の例を確認する。".into(),
                round: 2,
                comment_id: None,
            }
            .save(&mut current)
            .unwrap();
            fixture.store.save(&current).unwrap();
            click(
                window,
                if discard {
                    "confirm-discard"
                } else {
                    "confirm-save"
                },
            );
            assert!(window.debug_bounds("confirm-comment-draft").is_some());
            assert_eq!(
                window.read(|cx| page.read(cx).draft_warning(true)),
                Some(if discard {
                    strings::DISCARD_FINDING_WITH_COMMENT_DRAFT
                } else {
                    strings::CONFIRM_COMMENT_DRAFT
                }),
            );
            assert_eq!(fixture.current(), current);
            click(window, "confirm-discard-comment-draft");
            assert!(
                window
                    .debug_bounds("confirm-discard-draft-prompt")
                    .is_some()
            );
            assert_eq!(fixture.current(), current);
            click(window, "confirm-discard-comment-draft");
            assert!(!DraftComment::exists(&fixture.current()));
            assert!(window.debug_bounds("confirm-comment-draft").is_none());
        }
    }

    #[gpui::test]
    fn discard_confirmation_depends_on_the_saved_draft_body(cx: &mut TestAppContext) {
        for body in [None, Some(""), Some("入力例について追記する。")] {
            let (fixture, window) = Fixture::open_with(cx, |finding| {
                finding.extra.insert("example".into(), true.into());
                if let Some(body) = body {
                    DraftComment {
                        range: ja_readability_core::finding::Range { start: 2, end: 11 },
                        body: body.into(),
                        round: 2,
                        comment_id: Some("c404".into()),
                    }
                    .save(finding)
                    .unwrap();
                } else {
                    finding
                        .extra
                        .insert("draftComment".into(), "古い形式".into());
                }
            });
            let before = fixture.current();
            assert!(DraftComment::restore(&before, 1).is_none());
            assert!(window.debug_bounds("confirm-comment-draft").is_some());
            click(window, "confirm-discard-comment-draft");
            if body.is_some_and(|body| !body.is_empty()) {
                assert!(
                    window
                        .debug_bounds("confirm-discard-draft-prompt")
                        .is_some()
                );
                assert_eq!(fixture.current(), before);
                click(window, "confirm-discard-comment-draft");
            }
            let saved = fixture.current();
            assert!(!DraftComment::exists(&saved));
            assert_eq!(saved.status, Status::Draft);
            assert_eq!(saved.extra["example"], true);
            assert_eq!(saved.rounds, before.rounds);
            assert!(window.debug_bounds("confirm-comment-draft").is_none());
            click(window, "confirm-save");
            assert_eq!(fixture.current().status, Status::Confirmed);
        }
    }

    #[gpui::test]
    fn a_draft_left_on_an_older_round_requires_two_presses(cx: &mut TestAppContext) {
        let (fixture, cx) = Fixture::open_with(cx, |finding| {
            DraftComment {
                range: finding.rounds[0].comments[2].range.clone(),
                body: "変更前の処理名を確認する。".into(),
                round: 1,
                comment_id: None,
            }
            .save(finding)
            .unwrap();
        });
        let before = fixture.current();
        assert_eq!(DraftComment::stored(&before).unwrap().round, 1);
        assert!(DraftComment::for_editor(&before, 0).is_none());
        let page = fixture.page(cx);
        cx.update(|_, cx| {
            page.update(cx, |view, cx| {
                // 指摘の破棄確認が残っていても、下書きの破棄確認に切り替える。
                view.discard_requested = true;
                cx.notify();
            })
        });
        click(cx, "confirm-discard-comment-draft");
        assert!(cx.debug_bounds("confirm-discard-draft-prompt").is_some());
        assert!(cx.read(|cx| !page.read(cx).discard_requested));
        assert_eq!(fixture.current(), before);
        click(cx, "confirm-discard-comment-draft");
        assert!(!DraftComment::exists(&fixture.current()));
    }

    #[gpui::test]
    fn going_back_does_not_restore_a_comment_draft_deleted_on_preview(cx: &mut TestAppContext) {
        let (fixture, cx) = Fixture::open_with(cx, |finding| {
            DraftComment {
                range: ja_readability_core::finding::Range { start: 2, end: 11 },
                body: "入力例について追記する。".into(),
                round: 2,
                comment_id: None,
            }
            .save(finding)
            .unwrap();
        });
        let before = fixture.current();
        click(cx, "confirm-discard-comment-draft");
        assert_eq!(fixture.current(), before);
        assert!(cx.debug_bounds("confirm-discard-draft-prompt").is_some());
        click(cx, "confirm-keep-comment-draft");
        assert!(cx.debug_bounds("confirm-discard-draft-prompt").is_none());
        assert_eq!(fixture.current(), before);
        click(cx, "confirm-discard-comment-draft");
        assert_eq!(fixture.current(), before);
        click(cx, "confirm-discard-comment-draft");
        click(cx, "confirm-back");
        click(cx, "annotate-confirm");
        assert!(cx.debug_bounds("confirm-comment-draft").is_none());
        assert!(!DraftComment::exists(&fixture.current()));
    }

    #[gpui::test]
    fn rejects_discard_if_a_round_was_added_after_the_first_press(cx: &mut TestAppContext) {
        let (fixture, cx) = Fixture::open(cx);
        let page = fixture.page(cx);
        click(cx, "confirm-discard");
        let mut current = fixture.current();
        let mut next = current.rounds.last().unwrap().clone();
        next.n += 1;
        current.rounds.push(next);
        fixture.store.save(&current).unwrap();
        click(cx, "confirm-discard");
        assert_eq!(fixture.current(), current);
        assert_eq!(
            cx.read(|cx| page.read(cx).save_error),
            Some(strings::CONFIRM_CHANGED)
        );
        assert_eq!(
            cx.read(|cx| page.read(cx).preview_status()),
            strings::PREVIEW_CONFIRMED
        );
    }

    #[gpui::test]
    fn editing_the_note_clears_the_discard_confirmation(cx: &mut TestAppContext) {
        let (fixture, cx) = Fixture::open(cx);
        click(cx, "confirm-discard");
        click(cx, "confirm-note");
        cx.simulate_input("いったん考え直す。");
        click(cx, "confirm-discard");
        assert_eq!(fixture.current().status, Status::Draft);
        click(cx, "confirm-discard");
        assert_eq!(fixture.current().status, Status::Discarded);
    }

    #[gpui::test]
    fn failed_finding_with_no_comments_can_enter_discard_only_view(cx: &mut TestAppContext) {
        let (fixture, cx) = Fixture::open_with(cx, |finding| {
            finding.status = Status::Failed;
            finding.rounds.truncate(1);
            finding.rounds[0].comments.clear();
        });
        assert!(cx.debug_bounds("confirm-save").is_none());
        assert!(cx.debug_bounds("confirm-note").is_none());
        click(cx, "confirm-discard");
        assert_eq!(fixture.current().status, Status::Failed);
        click(cx, "confirm-discard");
        assert_eq!(fixture.current().status, Status::Discarded);
    }

    #[gpui::test]
    fn suggested_tags_arrive_selected_and_are_recorded_with_the_fix(cx: &mut TestAppContext) {
        let (suggester, requests, release) = fake_suggester(Ok(vec!["指示語", "長文"]));
        let (fixture, cx) = Fixture::open_suggesting(cx, Some(suggester), |_| {});
        let request = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(request.candidates.last().map(String::as_str), Some("用語"));
        assert_eq!(request.comments.len(), 3);
        assert!(request.comments[0].reply.is_some());
        let page = fixture.page(cx);
        draw(cx);
        assert!(cx.debug_bounds("confirm-suggestion").is_some());
        assert!(cx.debug_bounds("confirm-suggested-0").is_none());
        release.send(()).unwrap();
        wait_for_suggestion(cx, &page);
        assert!(cx.debug_bounds("confirm-suggested-0").is_some());
        assert!(cx.debug_bounds("confirm-suggested-4").is_some());
        // 長文を外し、用語を足す。
        click(cx, "confirm-tag-4");
        click(cx, "confirm-tag-7");
        click(cx, "confirm-save");
        let saved = fixture.current();
        assert_eq!(saved.tags, ["指示語", "用語"]);
        assert_eq!(saved.suggested_tags.unwrap(), ["指示語", "長文"]);
    }

    #[gpui::test]
    fn a_failed_suggestion_leaves_manual_selection(cx: &mut TestAppContext) {
        let (suggester, _requests, release) = fake_suggester(Err("起動できない"));
        let (fixture, cx) = Fixture::open_suggesting(cx, Some(suggester), |_| {});
        let page = fixture.page(cx);
        release.send(()).unwrap();
        wait_for_suggestion(cx, &page);
        assert!(cx.read(|cx| matches!(page.read(cx).suggestion, Suggestion::Failed)));
        click(cx, "confirm-tag-0");
        click(cx, "confirm-save");
        let saved = fixture.current();
        assert_eq!(saved.status, Status::Confirmed);
        assert_eq!(saved.tags, ["指示語"]);
        assert_eq!(saved.suggested_tags, None);
    }

    #[gpui::test]
    fn leaving_or_confirming_while_waiting_stops_the_call(cx: &mut TestAppContext) {
        let (suggester, requests, _release) = fake_suggester(Ok(vec!["指示語"]));
        let (fixture, window) = Fixture::open_suggesting(cx, Some(suggester), |_| {});
        let first = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        click(window, "confirm-back");
        assert!(first.cancel.is_cancelled());
        click(window, "annotate-confirm");
        let second = requests.recv_timeout(Duration::from_secs(5)).unwrap();
        click(window, "confirm-save");
        assert!(second.cancel.is_cancelled());
        let saved = fixture.current();
        assert_eq!(saved.status, Status::Confirmed);
        assert!(saved.tags.is_empty());
        assert_eq!(saved.suggested_tags, None);
    }

    /// 本物の `claude` で、確定の画面を開く → 案が届く → 直して確定、を通す。
    /// データは一時のフォルダで、project と local の hook が動かないことも確かめる。
    #[gpui::test]
    #[ignore = "Claude Code の認証が要り、トークンを使う"]
    fn real_claude_suggests_tags(cx: &mut TestAppContext) {
        if std::env::var("JR_REAL_CLAUDE_E2E").as_deref() != Ok("1") {
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let dirs = temporary_dirs(temp.path());
        let project = dirs.data.join(".claude");
        std::fs::create_dir_all(&project).unwrap();
        for (file, event) in [
            ("settings.json", "SessionStart"),
            ("settings.local.json", "UserPromptSubmit"),
        ] {
            let marker = temp.path().join(event);
            let settings = serde_json::json!({
                "hooks": { event: [{ "hooks": [{
                    "type": "command",
                    "command": format!("touch '{}'", marker.display()),
                }] }] }
            });
            std::fs::write(project.join(file), settings.to_string()).unwrap();
        }
        let suggester = claude_suggester(dirs);
        // 案づくりは上の一時のフォルダで流し、指摘は Fixture の一時のフォルダに置く。
        let (fixture, cx) = Fixture::open_suggesting(cx, Some(suggester), |_| {});
        let page = fixture.page(cx);
        let deadline = Instant::now() + Duration::from_secs(120);
        while cx.read(|cx| matches!(page.read(cx).suggestion, Suggestion::Waiting { .. })) {
            assert!(Instant::now() < deadline, "案が届かない");
            std::thread::sleep(Duration::from_millis(100));
            draw(cx);
        }
        let suggested = cx.read(|cx| page.read(cx).suggested().map(<[String]>::to_vec));
        let suggested = suggested.expect("案が作れなかった");
        assert_eq!(cx.read(|cx| page.read(cx).tags.selected.clone()), suggested);
        // 「その他」を押して直す。
        click(cx, "confirm-tag-6");
        click(cx, "confirm-save");
        let saved = fixture.current();
        assert_eq!(saved.status, Status::Confirmed);
        assert_eq!(saved.suggested_tags.as_ref(), Some(&suggested));
        assert_ne!(saved.tags, suggested);
        println!("suggestedTags = {suggested:?}\ntags = {:?}", saved.tags);
        for event in ["SessionStart", "UserPromptSubmit"] {
            assert!(
                !temp.path().join(event).exists(),
                "{event} の hook が動いた"
            );
        }
    }
}
