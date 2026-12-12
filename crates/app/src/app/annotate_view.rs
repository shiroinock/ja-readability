use anyhow::{Context as _, Result, ensure};
use chrono::{DateTime, Local};
use gpui::prelude::FluentBuilder;
use gpui::{
    AppContext, Context, Entity, EventEmitter, Focusable, InteractiveElement, IntoElement,
    ParentElement, Render, ScrollHandle, StatefulInteractiveElement, Styled, Subscription, Window,
    div, point, px,
};
use ja_readability_core::finding::{AnswerStatus, Comment, Finding, Findings, Range, Round};
use lievre_gpui::ui::button::{Badge, Button, Size, Tone, Variant};
use lievre_gpui::ui::composer::{Composer, ComposerEvent, ComposerOptions};
use lievre_gpui::ui::prose_view::{ProseMark, ProseView, ProseViewEvent};
use lievre_gpui::ui::status_bar::{StatusBar, StatusItem};
use lievre_gpui::ui::tabs::{Tab, Tabs};
use lievre_gpui::ui::text::{Heading, HeadingSize, Text, TextSize};
use lievre_gpui::ui::thread_card::{
    AnswerMark, ThreadCard, ThreadCardEvent, ThreadData, ThreadEntry, ThreadRole, ThreadState,
};
use lievre_gpui::ui::{ActiveTheme, hsla, sans};

use super::RequestRewrite;
use crate::annotate::{self, DraftComment};
use crate::model::{absolute_time, project_name};
use crate::strings;

pub(super) struct BackToList;

pub(super) struct AnnotateView {
    finding: Finding,
    store: Option<Findings>,
    index: usize,
    prose: Entity<ProseView>,
    _prose_events: Subscription,
    editor: Option<Editor>,
    selected: Option<usize>,
    pending_delete: Option<String>,
    thread_scroll: ScrollHandle,
    saved_at: Option<String>,
    error: Option<&'static str>,
}

struct Editor {
    composer: Entity<Composer>,
    draft: DraftComment,
    _events: Subscription,
}

impl EventEmitter<BackToList> for AnnotateView {}
impl EventEmitter<RequestRewrite> for AnnotateView {}

impl AnnotateView {
    pub(super) fn new(
        mut finding: Finding,
        store: Option<Findings>,
        saved_at: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        if finding.rounds.is_empty() {
            finding.rounds.push(Round {
                n: 1,
                text: finding.original.clone(),
                comments: Vec::new(),
                generated: None,
                extra: Default::default(),
            });
        }
        let index = finding.rounds.len() - 1;
        let (prose, events) = Self::make_prose(&finding.rounds[index], window, cx);
        let mut view = Self {
            finding,
            store,
            index,
            prose,
            _prose_events: events,
            editor: None,
            selected: None,
            pending_delete: None,
            thread_scroll: ScrollHandle::new(),
            saved_at,
            error: None,
        };
        view.restore_editor(window, cx);
        view
    }

    pub(super) fn finding(&self) -> &Finding {
        &self.finding
    }

    fn round(&self) -> &Round {
        &self.finding.rounds[self.index]
    }

    fn make_prose(
        round: &Round,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> (Entity<ProseView>, Subscription) {
        let prose = cx.new(|cx| {
            ProseView::new("finding-prose", round.text.clone().into(), cx).marks(marks(round))
        });
        let events = cx.subscribe_in(&prose, window, |view, _, event, window, cx| match event {
            ProseViewEvent::Selected { range } => {
                let range = Range {
                    start: range.start,
                    end: range.end,
                };
                view.select_range(range, window, cx);
            }
            ProseViewEvent::MarkClicked { id } => {
                let index = *id as usize;
                view.select_thread(index, cx);
                view.thread_scroll
                    .scroll_to_item(1 + usize::from(view.editor.is_some()) + index);
            }
            ProseViewEvent::Cleared => {}
        });
        (prose, events)
    }

    pub(super) fn switch_round(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.index == index || !self.flush_editor(cx) {
            return;
        }
        self.index = index;
        self.selected = None;
        self.pending_delete = None;
        self.editor = None;
        self.thread_scroll.set_offset(point(px(0.), px(0.)));
        (self.prose, self._prose_events) = Self::make_prose(self.round(), window, cx);
        self.restore_editor(window, cx);
        cx.notify();
    }

    fn select_thread(&mut self, index: usize, cx: &mut Context<Self>) {
        self.selected = Some(index);
        self.prose
            .update(cx, |view, cx| view.set_active_mark(Some(index as u64), cx));
        cx.notify();
    }

    fn select_range(&mut self, range: Range, window: &mut Window, cx: &mut Context<Self>) {
        if !annotate::can_comment(&self.finding, self.index)
            || annotate::quote(&self.round().text, &range).is_none()
        {
            return;
        }
        if let Some(editor) = &self.editor {
            // 一つの指摘に保存する入力欄は一つ。入力中の下書きがあれば引用を保つ。
            if editor.draft.comment_id.is_some() || !editor.composer.read(cx).text(cx).is_empty() {
                return;
            }
        }
        self.selected = None;
        self.prose
            .update(cx, |view, cx| view.set_active_mark(None, cx));
        let draft = DraftComment {
            range,
            body: String::new(),
            round: Some(self.round().n),
            comment_id: None,
        };
        self.open_editor(draft, window, cx);
    }

    fn restore_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = DraftComment::restore(&self.finding, self.index) {
            self.open_editor(draft, window, cx);
        }
    }

    fn start_edit(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.is_some() || !annotate::can_edit(&self.finding, self.index, id) {
            return;
        }
        let (index, comment) = self
            .round()
            .comments
            .iter()
            .enumerate()
            .find(|(_, comment)| comment.id == id)
            .expect("編集できるコメントが存在する");
        let draft = DraftComment {
            range: comment.range.clone(),
            body: comment.body.clone(),
            round: Some(self.round().n),
            comment_id: Some(comment.id.clone()),
        };
        self.select_thread(index, cx);
        self.open_editor(draft, window, cx);
    }

    fn open_editor(&mut self, draft: DraftComment, window: &mut Window, cx: &mut Context<Self>) {
        self.pending_delete = None;
        let label = if draft.comment_id.is_some() {
            strings::SAVE_COMMENT
        } else {
            strings::SEND_COMMENT
        };
        let composer = cx.new(|cx| {
            Composer::new(
                ComposerOptions {
                    aria_label: strings::COMMENT_BODY.into(),
                    placeholder: strings::COMMENT_PLACEHOLDER.into(),
                    initial_text: draft.body.clone().into(),
                    submit_label: label.into(),
                    cancel_label: strings::CANCEL.into(),
                },
                window,
                cx,
            )
        });
        let events =
            cx.subscribe_in(
                &composer,
                window,
                |view, composer, event, window, cx| match event {
                    ComposerEvent::Changed { text } => {
                        view.save_draft(text, cx);
                    }
                    ComposerEvent::Submit { text } => {
                        if view.submit(text, cx) {
                            composer.update(cx, |composer, cx| composer.finish_submit(window, cx));
                            view.editor = None;
                            view.prose.read(cx).focus_handle(cx).focus(window, cx);
                        } else {
                            composer.update(cx, |composer, cx| {
                                composer.set_error(strings::SAVE_FAILED, cx);
                                composer.fail_submit(window, cx);
                            });
                        }
                    }
                    ComposerEvent::Cancel => {
                        view.editor = None;
                        let mut finding = view.finding.clone();
                        DraftComment::clear(&mut finding);
                        if !view.save(finding, cx) {
                            view.restore_editor(window, cx);
                        } else {
                            view.prose.read(cx).focus_handle(cx).focus(window, cx);
                        }
                        cx.notify();
                    }
                    ComposerEvent::DiscardRequested => {
                        composer.update(cx, |composer, cx| composer.flush_draft(cx))
                    }
                },
            );
        composer.read(cx).focus_handle(cx).focus(window, cx);
        self.thread_scroll.set_offset(point(px(0.), px(0.)));
        self.editor = Some(Editor {
            composer,
            draft,
            _events: events,
        });
        cx.notify();
    }

    fn save_draft(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let Some(editor) = &self.editor else {
            return true;
        };
        let mut draft = editor.draft.clone();
        draft.body = text.to_owned();
        let mut finding = self.finding.clone();
        let result = if draft.comment_id.is_none() && text.is_empty() {
            DraftComment::clear(&mut finding);
            Ok(())
        } else {
            draft.save(&mut finding)
        };
        result.is_ok() && self.save(finding, cx)
    }

    pub(super) fn flush_editor(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(editor) = &self.editor else {
            return true;
        };
        let text = editor.composer.read(cx).text(cx).to_owned();
        editor
            .composer
            .update(cx, |composer, cx| composer.flush_draft(cx));
        // Changed は後で届くので、画面を閉じる前には直接保存の結果も確かめる。
        self.save_draft(&text, cx)
    }

    fn submit(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let result = self.with_comment(text);
        if let Ok(finding) = result
            && self.save(finding, cx)
        {
            let marks = marks(self.round());
            let edited = self
                .editor
                .as_ref()
                .and_then(|editor| editor.draft.comment_id.as_ref());
            let selected = match edited {
                Some(id) => self
                    .round()
                    .comments
                    .iter()
                    .position(|comment| &comment.id == id),
                None => self.round().comments.len().checked_sub(1),
            };
            self.prose
                .update(cx, |prose, cx| prose.set_marks(marks, cx));
            if let Some(index) = selected {
                self.select_thread(index, cx);
            }
            return true;
        }
        self.error = Some(strings::SAVE_FAILED);
        cx.notify();
        false
    }

    fn with_comment(&self, text: &str) -> Result<Finding> {
        let draft = &self.editor.as_ref().context(strings::SAVE_FAILED)?.draft;
        let mut finding = self.finding.clone();
        ensure!(
            annotate::can_comment(&finding, self.index),
            strings::SAVE_FAILED
        );
        if let Some(id) = &draft.comment_id {
            let comment = finding.rounds[self.index]
                .comments
                .iter_mut()
                .find(|comment| comment.id == *id)
                .context(strings::SAVE_FAILED)?;
            comment.body = text.to_owned();
        } else {
            let quote = annotate::quote(&self.round().text, &draft.range)
                .context(strings::RANGE_MISSING)?;
            let id = annotate::next_comment_id(&mut finding)?;
            finding.rounds[self.index].comments.push(Comment {
                id,
                range: draft.range.clone(),
                quote,
                body: text.to_owned(),
                created_at: Local::now().to_rfc3339(),
                extra: Default::default(),
            });
        }
        DraftComment::clear(&mut finding);
        Ok(finding)
    }

    fn delete(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.pending_delete.as_deref() != Some(id)
            || self.editor.is_some()
            || !annotate::can_edit(&self.finding, self.index, id)
        {
            return;
        }
        let mut finding = self.finding.clone();
        finding.rounds[self.index]
            .comments
            .retain(|comment| comment.id != id);
        if self.save(finding, cx) {
            let marks = marks(self.round());
            self.selected = None;
            self.pending_delete = None;
            self.prose.update(cx, |prose, cx| {
                prose.set_marks(marks, cx);
                prose.set_active_mark(None, cx);
            });
        }
    }

    fn save(&mut self, finding: Finding, cx: &mut Context<Self>) -> bool {
        if finding == self.finding {
            return true;
        }
        if let Some(store) = &self.store
            && store.save(&finding).is_err()
        {
            self.error = Some(strings::SAVE_FAILED);
            cx.notify();
            return false;
        }
        self.finding = finding;
        self.saved_at = Some(absolute_time(Local::now()));
        self.error = None;
        cx.notify();
        true
    }

    fn thread(&self, index: usize, comment: &Comment, cx: &Context<Self>) -> ThreadCard {
        let data = thread_data(&self.finding, self.index, index, comment);
        let outdated = data.state == ThreadState::Outdated;
        let mut card = ThreadCard::new(("thread", index), data)
            .selected(self.selected == Some(index))
            .on_click(
                cx.listener(move |view, ThreadCardEvent::Clicked { .. }, _, cx| {
                    view.select_thread(index, cx);
                }),
            );
        let editable =
            self.editor.is_none() && annotate::can_edit(&self.finding, self.index, &comment.id);
        if editable || outdated {
            card = card.footer(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when(outdated, |footer| {
                        footer.child(Text::new(strings::RANGE_MISSING).muted())
                    })
                    .when(editable, |footer| {
                        footer.child(self.comment_actions(&comment.id, cx))
                    }),
            );
        }
        card
    }

    fn comment_actions(&self, id: &str, cx: &Context<Self>) -> impl IntoElement {
        let id = id.to_owned();
        let button = |name, action: Button| {
            let selector = format!("{name}-{id}");
            div()
                .id(gpui::SharedString::from(selector.clone()))
                .debug_selector(|| selector)
                .child(action.size(Size::Sm))
        };
        let delete_id = id.clone();
        let actions = div().flex().flex_wrap().items_center().gap_2();
        if self.pending_delete.as_deref() == Some(id.as_str()) {
            return actions
                .child(Text::new(strings::DELETE_PROMPT))
                .child(button(
                    "keep",
                    Button::new("keep", strings::CANCEL).on_click(cx.listener(|view, _, _, cx| {
                        view.pending_delete = None;
                        cx.notify();
                    })),
                ))
                .child(button(
                    "confirm-delete",
                    Button::new("confirm-delete", strings::CONFIRM_DELETE)
                        .variant(Variant::Danger)
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.delete(&delete_id, cx);
                        })),
                ));
        }
        let edit_id = id.clone();
        actions
            .child(button(
                "edit",
                Button::new("edit", strings::EDIT).on_click(
                    cx.listener(move |view, _, window, cx| view.start_edit(&edit_id, window, cx)),
                ),
            ))
            .child(button(
                "delete",
                Button::new("delete", strings::DELETE).on_click(cx.listener(
                    move |view, _, _, cx| {
                        view.pending_delete = Some(delete_id.clone());
                        cx.notify();
                    },
                )),
            ))
    }

    fn composer_card(&self) -> Option<impl IntoElement> {
        let editor = self.editor.as_ref()?;
        let quote = editor
            .draft
            .comment_id
            .as_ref()
            .and_then(|id| {
                self.round()
                    .comments
                    .iter()
                    .find(|comment| &comment.id == id)
            })
            .map(|comment| comment.quote.clone())
            .or_else(|| annotate::quote(&self.round().text, &editor.draft.range));
        Some(
            ThreadCard::new(
                "comment-composer",
                ThreadData {
                    id: "comment-composer".into(),
                    quote: quote.map(|quote| quote.exact),
                    entries: Vec::new(),
                    state: ThreadState::Open,
                },
            )
            .selected(true)
            .footer(editor.composer.clone()),
        )
    }
}

impl Render for AnnotateView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = *cx.palette();
        let round = self.round();
        let tabs = (self.finding.rounds.len() > 1).then(|| {
            let labels = self
                .finding
                .rounds
                .iter()
                .map(|round| Tab::new(strings::round(round.n)))
                .collect();
            let view = cx.weak_entity();
            Tabs::new("rounds", labels, self.index).on_select(move |index, window, cx| {
                let _ = view.update(cx, |view, cx| view.switch_round(index, window, cx));
            })
        });
        let mut status = StatusBar::new("annotate-status")
            .start(StatusItem::text(strings::comments(round.comments.len())))
            .start(StatusItem::text(strings::status(self.finding.status)))
            .end(StatusItem::text(self.saved_at.as_deref().map_or_else(
                || strings::NO_SAVE_TIME.into(),
                strings::saved,
            )));
        if let Some(error) = self.error {
            status = status.start(StatusItem::badge(error, Tone::Danger));
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .font(sans(400))
            .bg(hsla(palette.bg))
            .text_color(hsla(palette.text))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap_3()
                    .px_4()
                    .h(px(58.))
                    .bg(hsla(palette.surface))
                    .border_b_1()
                    .border_color(hsla(palette.border))
                    .child(
                        div()
                            .id("annotate-back")
                            .debug_selector(|| "annotate-back".into())
                            .child(Button::new("back", strings::BACK_TO_LIST).on_click(
                                cx.listener(|view, _, _, cx| {
                                    if view.flush_editor(cx) {
                                        cx.emit(BackToList);
                                    }
                                }),
                            )),
                    )
                    .child(Text::new(strings::finding_id(&self.finding.id)).muted())
                    .child(div().flex_1())
                    .child(
                        Text::new(strings::REWRITE_CONDITION)
                            .size(TextSize::Small)
                            .muted(),
                    )
                    .child(
                        Button::new("rewrite", strings::REQUEST_REWRITE)
                            .variant(Variant::Primary)
                            .disabled(true)
                            .on_click(cx.listener(|view, _, _, cx| {
                                cx.emit(RequestRewrite(view.finding.id.clone()))
                            })),
                    ),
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
                            .p_4()
                            .gap_3()
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .items_center()
                                    .gap_3()
                                    .child(
                                        Heading::new(
                                            project_name(&self.finding.project.name).to_owned(),
                                        )
                                        .level(1)
                                        .size(HeadingSize::Title),
                                    )
                                    .child(Badge::new(strings::round(round.n)))
                                    .child(
                                        Text::new(strings::source(self.finding.source))
                                            .size(TextSize::Small)
                                            .muted(),
                                    ),
                            )
                            .children(tabs)
                            .when(annotate::can_comment(&self.finding, self.index), |panel| {
                                panel.child(
                                    Text::new(strings::SELECT_RANGE)
                                        .size(TextSize::Small)
                                        .muted(),
                                )
                            })
                            .child(
                                div()
                                    .id("annotate-prose")
                                    .debug_selector(|| "annotate-prose".into())
                                    .flex_1()
                                    .min_h_0()
                                    .rounded_md()
                                    .border_1()
                                    .border_color(hsla(palette.border))
                                    .overflow_hidden()
                                    .bg(hsla(palette.surface_raised))
                                    .child(self.prose.clone()),
                            ),
                    )
                    .child(
                        div()
                            .id("annotate-threads")
                            .w(px(368.))
                            .max_w(gpui::relative(0.48))
                            .min_h_0()
                            .flex_none()
                            .flex()
                            .flex_col()
                            .gap_3()
                            .p_3()
                            .overflow_y_scroll()
                            .track_scroll(&self.thread_scroll)
                            .border_l_1()
                            .border_color(hsla(palette.border))
                            .bg(hsla(palette.surface))
                            .child(Heading::new(strings::COMMENTS).level(2))
                            .children(self.composer_card())
                            .children(
                                round
                                    .comments
                                    .iter()
                                    .enumerate()
                                    .map(|(index, comment)| self.thread(index, comment, cx)),
                            ),
                    ),
            )
            .child(status)
    }
}

fn marks(round: &Round) -> Vec<ProseMark> {
    round
        .comments
        .iter()
        .enumerate()
        .filter_map(|(index, comment)| {
            let range = annotate::resolve(&round.text, &comment.range, &comment.quote)?;
            Some(ProseMark {
                id: index as u64,
                range,
                number: (index + 1) as u32,
            })
        })
        .collect()
}

fn thread_data(finding: &Finding, round: usize, index: usize, comment: &Comment) -> ThreadData {
    let time = |time: &str| {
        DateTime::parse_from_rfc3339(time)
            .ok()
            .map(|time| absolute_time(time.with_timezone(&Local)))
            .unwrap_or_default()
    };
    let mut entries = vec![ThreadEntry {
        author: strings::COMMENT_AUTHOR.into(),
        role: ThreadRole::Author,
        body: comment.body.clone(),
        time: time(&comment.created_at),
        answer: None,
    }];
    let generated = finding
        .rounds
        .get(round + 1)
        .and_then(|round| round.generated.as_ref());
    if let Some((generated, answer)) = generated.and_then(|generated| {
        generated
            .answers
            .iter()
            .find(|answer| answer.comment == comment.id)
            .map(|answer| (generated, answer))
    }) {
        let mark = match answer.status {
            AnswerStatus::Filled => AnswerMark::Filled,
            AnswerStatus::Unknown => AnswerMark::Unknown,
            AnswerStatus::Declined => AnswerMark::Declined,
        };
        entries.push(ThreadEntry {
            author: strings::ANSWER_AUTHOR.into(),
            role: ThreadRole::Reply,
            body: answer.reply.clone(),
            time: time(&generated.at),
            answer: Some(mark),
        });
    }
    let anchored =
        annotate::resolve(&finding.rounds[round].text, &comment.range, &comment.quote).is_some();
    let state = if !anchored {
        ThreadState::Outdated
    } else if entries
        .iter()
        .any(|entry| entry.answer == Some(AnswerMark::Filled))
    {
        ThreadState::Resolved
    } else {
        ThreadState::Open
    };
    ThreadData {
        id: comment.id.clone(),
        quote: Some(strings::numbered_quote(index + 1, &comment.quote.exact)),
        entries,
        state,
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use ja_readability_core::finding::{Source, Status};
    use lievre_gpui::core::theme::Mode;
    use std::time::Duration;

    use crate::app::{FindingList, load_theme, window_size};
    use crate::examples::{finding, temporary_dirs};
    use crate::model::Model;

    #[gpui::test]
    fn window_opens_a_finding_restores_a_draft_and_saves_the_comment(cx: &mut TestAppContext) {
        let temp = tempfile::tempdir().unwrap();
        let dirs = temporary_dirs(temp.path());
        let store = Findings::new(&dirs);
        let id = "2026-01-01-0042";
        let report = "parseDate の戻り値は日付です。";
        let mut sample = finding(
            id,
            Status::Draft,
            Source::Chat,
            "example-app",
            "日付の検査を追加しました。",
        );
        let mut revision = sample.rounds[0].clone();
        revision.n = 2;
        revision.text = report.into();
        sample.rounds.push(revision);
        store.save(&sample).unwrap();
        cx.update(|cx| load_theme(cx, Mode::Paper));
        let (root, cx) = cx.add_window_view(move |window, cx| {
            FindingList::attach(window, cx);
            FindingList {
                model: Model::new(vec![sample], Default::default()),
                dirs: Some(dirs),
                last_loaded: Some("2026-01-01 10:08:00".into()),
                ..Default::default()
            }
        });
        let draw = |cx: &mut VisualTestContext| {
            cx.run_until_parked();
            cx.update(|window, cx| window.draw(cx).clear(cx));
        };
        let click = |cx: &mut VisualTestContext, selector: &'static str| {
            let bounds = cx.debug_bounds(selector).unwrap();
            cx.simulate_click(bounds.center(), Modifiers::none());
        };
        cx.simulate_resize(window_size());
        draw(cx);
        click(cx, "finding-2026-01-01-0042");
        draw(cx);
        let prose = cx.debug_bounds("annotate-prose").unwrap();
        cx.simulate_click(
            point(prose.left() + px(110.), prose.top() + px(24.)),
            Modifiers::none(),
        );
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        });
        draw(cx);
        cx.read(|cx| {
            let (view, _, _) = root.read(cx).annotation.as_ref().unwrap();
            let view = view.read(cx);
            assert_eq!(view.round().n, 2);
            assert_eq!(view.prose.read(cx).selected_range(), Some(0..report.len()));
            assert!(view.editor.is_some());
        });
        cx.simulate_input("戻り値の例");
        let clock = cx.update(|_, cx| cx.background_executor().clone());
        clock.advance_clock(Duration::from_millis(300));
        draw(cx);
        let pending = store.load(id).unwrap();
        assert_eq!(
            DraftComment::restore(&pending, 1).unwrap().body,
            "戻り値の例"
        );
        assert!(pending.rounds[1].comments.is_empty());
        cx.simulate_input("を書いてください。");
        click(cx, "annotate-back");
        draw(cx);
        let body = "戻り値の例を書いてください。";
        assert_eq!(
            DraftComment::restore(&store.load(id).unwrap(), 1)
                .unwrap()
                .body,
            body
        );
        click(cx, "finding-2026-01-01-0042");
        draw(cx);
        cx.read(|cx| {
            let (view, _, _) = root.read(cx).annotation.as_ref().unwrap();
            let editor = view.read(cx).editor.as_ref().unwrap();
            assert_eq!(editor.composer.read(cx).text(cx), body);
        });
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-enter"
        } else {
            "ctrl-enter"
        });
        draw(cx);
        let saved = store.load(id).unwrap();
        assert_eq!(saved.status, Status::Draft);
        assert!(DraftComment::restore(&saved, 1).is_none());
        let comment = &saved.rounds[1].comments[0];
        assert_eq!(comment.id, "c1");
        assert_eq!(comment.body, body);
        assert_eq!(comment.quote.exact, report);
        assert_eq!(
            comment.range,
            Range {
                start: 0,
                end: report.len()
            }
        );
        click(cx, "edit-c1");
        draw(cx);
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-a"
        } else {
            "ctrl-a"
        });
        let edited_body = "日付の戻り値をコードの例で示してください。";
        cx.simulate_input(edited_body);
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-enter"
        } else {
            "ctrl-enter"
        });
        draw(cx);
        let edited = store.load(id).unwrap();
        let mut expected = comment.clone();
        expected.body = edited_body.into();
        assert_eq!(edited.rounds[1].comments, [expected]);

        click(cx, "delete-c1");
        draw(cx);
        assert_eq!(store.load(id).unwrap(), edited);
        click(cx, "keep-c1");
        draw(cx);
        assert_eq!(store.load(id).unwrap(), edited);
        click(cx, "delete-c1");
        draw(cx);
        click(cx, "confirm-delete-c1");
        draw(cx);
        assert!(store.load(id).unwrap().rounds[1].comments.is_empty());
    }
}
