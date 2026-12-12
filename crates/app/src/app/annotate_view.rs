use std::time::Instant;

use anyhow::{Context as _, Result, ensure};
use chrono::{DateTime, Local};
use gpui::prelude::FluentBuilder;
use gpui::{
    AppContext, Context, Entity, EventEmitter, Focusable, InteractiveElement, IntoElement,
    ParentElement, Render, ScrollHandle, StatefulInteractiveElement, Styled, Subscription, Window,
    div, point, px,
};
use ja_readability_core::finding::{
    AnswerStatus, Comment, Finding, Findings, Range, Round, Status,
};
use ja_readability_core::rewrite::{
    changed_comments, mark_changed_comment, rewrite_error, rewrite_failed_at,
};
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
pub(super) struct OpenConfirmation(pub String);
pub(super) struct CancelRewrite {
    pub id: String,
    pub confirmed_owner: Option<u32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LeaveAction {
    BackToList,
    CloseWindow,
}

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
    saved_changes: bool,
    error: Option<&'static str>,
    unsaved_leave: Option<LeaveAction>,
    rewrite_started: Option<Instant>,
    confirm_rewrite_owner: Option<u32>,
    #[cfg(feature = "capture")]
    sample_elapsed: Option<u64>,
}

struct Editor {
    composer: Entity<Composer>,
    draft: DraftComment,
    _events: Subscription,
}

impl EventEmitter<BackToList> for AnnotateView {}
impl EventEmitter<OpenConfirmation> for AnnotateView {}
impl EventEmitter<RequestRewrite> for AnnotateView {}
impl EventEmitter<CancelRewrite> for AnnotateView {}

impl AnnotateView {
    pub(super) fn new(
        mut finding: Finding,
        store: Option<Findings>,
        saved_at: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        ensure_first_round(&mut finding);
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
            saved_changes: false,
            error: None,
            unsaved_leave: None,
            rewrite_started: None,
            confirm_rewrite_owner: None,
            #[cfg(feature = "capture")]
            sample_elapsed: None,
        };
        if DraftComment::relocated(&view.finding).is_some() {
            view.save(cx, DraftComment::relocate_saved);
        }
        view.restore_editor(window, cx);
        view
    }

    pub(super) fn saved_finding(&self) -> Option<&Finding> {
        self.saved_changes.then_some(&self.finding)
    }

    pub(super) fn id(&self) -> &str {
        &self.finding.id
    }

    pub(super) fn ready_to_rewrite(&self) -> bool {
        matches!(self.finding.status, Status::Draft | Status::Failed)
            && annotate::can_comment(&self.finding, self.index)
            && !self.round().comments.is_empty()
    }

    fn can_open_confirmation(&self) -> bool {
        self.index + 1 == self.finding.rounds.len() && crate::confirm::can_discard(&self.finding)
    }

    pub(super) fn show_confirmation_unavailable(&mut self, cx: &mut Context<Self>) {
        self.error = Some(strings::CONFIRM_CHANGED);
        cx.notify();
    }

    pub(super) fn comment_draft_discarded(
        &mut self,
        mut finding: Finding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        ensure_first_round(&mut finding);
        let before = self.round();
        let index = finding
            .rounds
            .iter()
            .position(|round| round.n == before.n)
            .unwrap_or(finding.rounds.len() - 1);
        let text_changed = before.text != finding.rounds[index].text;
        self.index = index;
        self.record_saved_finding(finding);
        self.close_editor(text_changed, window, cx);
    }

    pub(super) fn show_rewrite(&mut self, started: Instant, cx: &mut Context<Self>) {
        self.rewrite_started = Some(started);
        self.confirm_rewrite_owner = None;
        cx.notify();
    }

    #[cfg(feature = "capture")]
    pub(super) fn show_sample_elapsed(&mut self, seconds: u64, cx: &mut Context<Self>) {
        self.sample_elapsed = Some(seconds);
        cx.notify();
    }

    fn elapsed(&self) -> Option<u64> {
        #[cfg(feature = "capture")]
        if self.sample_elapsed.is_some() {
            return self.sample_elapsed;
        }
        self.rewrite_started
            .map(|started| started.elapsed().as_secs())
    }

    pub(super) fn apply_rewrite(
        &mut self,
        mut finding: Finding,
        select_latest: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rewrite_started = None;
        self.confirm_rewrite_owner = None;
        ensure_first_round(&mut finding);
        let index = if select_latest {
            finding.rounds.len() - 1
        } else {
            self.index.min(finding.rounds.len() - 1)
        };
        let before = self.round();
        let after = &finding.rounds[index];
        let round_changed = before.n != after.n || before.text != after.text;
        self.record_save(finding, cx);
        if index != self.index || round_changed {
            self.show_round(index, window, cx);
        }
    }

    pub(super) fn show_rewrite_notice(&mut self, message: &'static str, cx: &mut Context<Self>) {
        self.rewrite_started = None;
        self.confirm_rewrite_owner = None;
        self.error = Some(message);
        cx.notify();
    }

    pub(super) fn confirm_rewrite_reset(&mut self, owner: u32, cx: &mut Context<Self>) {
        self.confirm_rewrite_owner = Some(owner);
        cx.notify();
    }

    pub(super) fn show_comment_save_failed(&mut self, cx: &mut Context<Self>) {
        self.error = Some(strings::SAVE_FAILED);
        cx.notify();
    }

    pub(super) fn round(&self) -> &Round {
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
        self.show_round(index, window, cx);
    }

    fn show_round(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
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

    pub(super) fn select_range(
        &mut self,
        range: Range,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !annotate::can_comment(&self.finding, self.index)
            || annotate::quote(&self.round().text, &range).is_none()
        {
            return;
        }
        if let Some(previous) = self.draft_in_other_round() {
            if previous.comment_id.is_none() {
                self.reselect_draft_range(previous, range, window, cx);
            } else {
                self.prompt_other_draft(cx);
            }
            return;
        }
        // 一つの指摘に保存する入力欄は一つ。入力中の下書きがあれば引用を保つ。
        if self.editor.as_ref().is_some_and(|editor| {
            editor.draft.comment_id.is_some() || !editor.composer.read(cx).text(cx).is_empty()
        }) || !self.flush_editor(cx)
        {
            return;
        }
        self.selected = None;
        self.prose
            .update(cx, |view, cx| view.set_active_mark(None, cx));
        let draft = DraftComment {
            range,
            body: String::new(),
            round: self.round().n,
            comment_id: None,
        };
        self.open_editor(draft, window, cx);
    }

    fn reselect_draft_range(
        &mut self,
        previous: DraftComment,
        range: Range,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let round = self.round().n;
        let draft = DraftComment {
            range,
            round,
            body: previous.body.clone(),
            comment_id: None,
        };
        if self.save(cx, |finding| {
            ensure!(
                DraftComment::stored(finding).as_ref() == Some(&previous),
                strings::SAVE_FAILED
            );
            let latest = finding.rounds.last().context(strings::RANGE_MISSING)?;
            ensure!(
                latest.n == round && annotate::quote(&latest.text, &draft.range).is_some(),
                strings::RANGE_MISSING
            );
            draft.save(finding)
        }) {
            self.open_editor(draft, window, cx);
        }
    }

    fn restore_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(draft) = DraftComment::for_editor(&self.finding, self.index) {
            self.open_editor(draft, window, cx);
        }
    }

    fn start_edit(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.editor.is_some() || !annotate::can_edit(&self.finding, self.index, id) {
            return;
        }
        if self.draft_in_other_round().is_some() {
            self.prompt_other_draft(cx);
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
            round: self.round().n,
            comment_id: Some(comment.id.clone()),
        };
        self.select_thread(index, cx);
        self.open_editor(draft, window, cx);
    }

    fn prompt_other_draft(&mut self, cx: &mut Context<Self>) {
        self.error = Some(strings::RESOLVE_OTHER_DRAFT);
        cx.notify();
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
                    ComposerEvent::Cancel => view.cancel_editor(window, cx),
                    ComposerEvent::DiscardRequested => {
                        let unchanged = view.editor.as_ref().is_some_and(|editor| {
                            view.original_comment_body(&editor.draft)
                                == Some(composer.read(cx).text(cx))
                        });
                        if unchanged {
                            view.cancel_editor(window, cx);
                        } else {
                            composer.update(cx, |composer, cx| composer.flush_draft(cx));
                        }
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

    fn cancel_editor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.save(cx, |finding| {
            DraftComment::clear(finding);
            Ok(())
        }) {
            self.close_editor(false, window, cx);
            self.prose.read(cx).focus_handle(cx).focus(window, cx);
        }
        cx.notify();
    }

    fn close_editor(&mut self, text_changed: bool, window: &Window, cx: &mut Context<Self>) {
        self.editor = None;
        self.selected = None;
        if text_changed || self.prose.read(cx).selected_range().is_some() {
            (self.prose, self._prose_events) = Self::make_prose(self.round(), window, cx);
        } else {
            let marks = marks(self.round());
            self.prose.update(cx, |prose, cx| {
                prose.set_marks(marks, cx);
                prose.set_active_mark(None, cx);
            });
        }
        cx.notify();
    }

    fn original_comment_body(&self, draft: &DraftComment) -> Option<&str> {
        let id = draft.comment_id.as_ref()?;
        self.round()
            .comments
            .iter()
            .find(|comment| &comment.id == id)
            .map(|comment| comment.body.as_str())
    }

    fn save_draft(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let Some(editor) = &self.editor else {
            return true;
        };
        let mut draft = editor.draft.clone();
        draft.body = text.to_owned();
        self.save(cx, |finding| {
            let original = find_draft_comment(finding, &draft).map(|comment| comment.body.as_str());
            ensure!(
                draft.comment_id.is_none() || original.is_some(),
                strings::SAVE_FAILED
            );
            if original.unwrap_or_default() == text {
                DraftComment::clear(finding);
                Ok(())
            } else {
                draft.move_to_latest(finding);
                draft.save(finding)
            }
        })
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

    pub(super) fn try_leave(&mut self, action: LeaveAction, cx: &mut Context<Self>) -> bool {
        if self.flush_editor(cx) || self.unsaved_leave == Some(action) {
            return true;
        }
        self.unsaved_leave = Some(action);
        cx.notify();
        false
    }

    fn submit(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let draft = self.editor.as_ref().map(|editor| editor.draft.clone());
        if let Some(draft) = draft
            && self.save(cx, |finding| Self::write_comment(finding, draft, text))
        {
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
                None if annotate::can_comment(&self.finding, self.index) => {
                    self.round().comments.len().checked_sub(1)
                }
                None => None,
            };
            if let Some(index) = selected {
                self.select_thread(index, cx);
            }
            return true;
        }
        self.error = Some(strings::SAVE_FAILED);
        cx.notify();
        false
    }

    fn write_comment(finding: &mut Finding, mut draft: DraftComment, text: &str) -> Result<()> {
        draft.move_to_latest(finding);
        let index = finding
            .rounds
            .iter()
            .position(|round| round.n == draft.round)
            .context(strings::SAVE_FAILED)?;
        ensure!(
            annotate::can_comment(finding, index)
                || (draft.comment_id.is_some()
                    && DraftComment::restore(finding, index).is_some_and(|stored| {
                        stored.round == draft.round
                            && stored.comment_id == draft.comment_id
                            && stored.range == draft.range
                    })),
            strings::SAVE_FAILED
        );
        if let Some(id) = &draft.comment_id {
            let comment = finding.rounds[index]
                .comments
                .iter_mut()
                .find(|comment| comment.id == *id)
                .context(strings::SAVE_FAILED)?;
            if comment.body != text {
                comment.body = text.to_owned();
                if let Some(next) = finding.rounds.get_mut(index + 1)
                    && next.generated.is_some()
                {
                    mark_changed_comment(next, id);
                }
            }
        } else {
            let quote = annotate::quote(&finding.rounds[index].text, &draft.range)
                .context(strings::RANGE_MISSING)?;
            let id = annotate::next_comment_id(finding)?;
            finding.rounds[index].comments.push(Comment {
                id,
                range: draft.range.clone(),
                quote,
                body: text.to_owned(),
                created_at: Local::now().to_rfc3339(),
                extra: Default::default(),
            });
        }
        DraftComment::clear(finding);
        Ok(())
    }

    fn delete(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.pending_delete.as_deref() != Some(id)
            || self.editor.is_some()
            || !annotate::can_edit(&self.finding, self.index, id)
        {
            return;
        }
        let index = self.index;
        if self.save(cx, |finding| {
            ensure!(annotate::can_edit(finding, index, id), strings::SAVE_FAILED);
            finding.rounds[index]
                .comments
                .retain(|comment| comment.id != id);
            Ok(())
        }) {
            self.pending_delete = None;
        }
    }

    fn save(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Finding) -> Result<()>,
    ) -> bool {
        let saved = (|| -> Result<_> {
            let before = match &self.store {
                Some(store) => store.load(self.id())?,
                None => self.finding.clone(),
            };
            let mut finding = before.clone();
            ensure_first_round(&mut finding);
            change(&mut finding)?;
            if let Some(store) = &self.store
                && finding != before
            {
                store.save(&finding)?;
            }
            Ok(finding)
        })();
        let Ok(finding) = saved else {
            self.error = Some(strings::SAVE_FAILED);
            cx.notify();
            return false;
        };
        if self.finding == finding {
            if self.unsaved_leave.take().is_some() {
                self.error = None;
                cx.notify();
            }
            return true;
        }
        self.record_save(finding, cx);
        true
    }

    fn record_save(&mut self, finding: Finding, cx: &mut Context<Self>) {
        if let Some(round) = finding.rounds.get(self.index)
            && self.round().comments != round.comments
        {
            let marks = marks(round);
            self.selected = None;
            self.prose.update(cx, |prose, cx| {
                prose.set_marks(marks, cx);
                prose.set_active_mark(None, cx);
            });
        }
        self.record_saved_finding(finding);
        self.error = None;
        self.unsaved_leave = None;
        cx.notify();
    }

    fn record_saved_finding(&mut self, finding: Finding) {
        self.finding = finding;
        self.saved_at = Some(absolute_time(Local::now()));
        self.saved_changes = true;
    }

    fn draft_in_other_round(&self) -> Option<DraftComment> {
        DraftComment::stored(&self.finding).filter(|draft| draft.round != self.round().n)
    }

    fn draft_notice(&self, cx: &Context<Self>) -> Option<impl IntoElement> {
        let draft = DraftComment::stored(&self.finding)?;
        let latest = self.finding.rounds.len() - 1;
        let needs_range =
            draft.comment_id.is_none() && draft.round != self.finding.rounds[latest].n;
        let in_other_round = draft.round != self.round().n;
        if !needs_range && !in_other_round {
            return None;
        }
        let (message, target, open_label) = if needs_range {
            (
                strings::comment_draft_range_missing(draft.round),
                Some(latest),
                strings::OPEN_LATEST_ROUND,
            )
        } else {
            let original = self
                .finding
                .rounds
                .iter()
                .position(|round| round.n == draft.round);
            (
                strings::comment_draft_in_round(draft.round),
                original,
                strings::OPEN_COMMENT_DRAFT,
            )
        };
        Some(
            div()
                .id("draft-notice")
                .debug_selector(|| "draft-notice".into())
                .flex()
                .flex_col()
                .gap_2()
                .child(Text::new(message).size(TextSize::Small))
                .when(needs_range && !in_other_round, |notice| {
                    notice.child(Text::new(draft.body).size(TextSize::Small).muted())
                })
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .when_some(
                            target.filter(|target| *target != self.index),
                            |actions, index| {
                                actions.child(
                                    Button::new("open-draft-round", open_label)
                                        .size(Size::Sm)
                                        .on_click(cx.listener(move |view, _, window, cx| {
                                            view.switch_round(index, window, cx)
                                        })),
                                )
                            },
                        )
                        .child(
                            div()
                                .id("discard-comment-draft")
                                .debug_selector(|| "discard-comment-draft".into())
                                .child(
                                    Button::new("discard-draft", strings::DISCARD_COMMENT_DRAFT)
                                        .size(Size::Sm)
                                        .on_click(cx.listener(|view, _, window, cx| {
                                            view.cancel_editor(window, cx)
                                        })),
                                ),
                        ),
                ),
        )
    }

    fn thread(&self, index: usize, comment: &Comment, cx: &Context<Self>) -> ThreadCard {
        let data = thread_data(&self.finding, self.index, index, comment);
        let outdated = data.state == ThreadState::Outdated;
        let changed = self
            .finding
            .rounds
            .get(self.index + 1)
            .is_some_and(|round| changed_comments(round).any(|id| id == comment.id));
        let mut card = ThreadCard::new(("thread", index), data)
            .selected(self.selected == Some(index))
            .on_click(
                cx.listener(move |view, ThreadCardEvent::Clicked { .. }, _, cx| {
                    view.select_thread(index, cx);
                }),
            );
        let editable =
            self.editor.is_none() && annotate::can_edit(&self.finding, self.index, &comment.id);
        if editable || outdated || changed {
            card = card.footer(
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .when(outdated, |footer| {
                        footer.child(Text::new(strings::RANGE_MISSING).muted())
                    })
                    .when(changed, |footer| {
                        footer.child(Badge::new(strings::COMMENT_CHANGED).tone(Tone::Info))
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
                Button::new("delete", strings::DELETE)
                    .disabled(self.draft_in_other_round().is_some())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        view.pending_delete = Some(delete_id.clone());
                        cx.notify();
                    })),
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
        let can_comment = annotate::can_comment(&self.finding, self.index);
        let past_round = self.index + 1 < self.finding.rounds.len();
        let rewrite_enabled = self.ready_to_rewrite();
        let failed = self.finding.status == Status::Failed;
        let elapsed = self.elapsed();
        let orphaned = self.finding.status == Status::Generating && elapsed.is_none();
        let other_draft = self.draft_in_other_round();
        let next = self.finding.rounds.get(self.index + 1);
        let comments_changed = changed_comments(round).next().is_some()
            || next.is_some_and(|next| changed_comments(next).next().is_some());
        let deleted = next
            .into_iter()
            .flat_map(changed_comments)
            .filter(|id| {
                !round
                    .comments
                    .iter()
                    .any(|comment| comment.id.as_str() == *id)
            })
            .count();
        let no_conversation = round
            .generated
            .as_ref()
            .is_some_and(|generated| generated.backend == "claude-cli" && generated.fork.is_none());
        let rewrite_hint = if past_round {
            Some(strings::PAST_ROUND_READ_ONLY)
        } else if can_comment && round.comments.is_empty() && elapsed.is_none() {
            Some(strings::REWRITE_CONDITION)
        } else {
            None
        };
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
        if let Some(action) = self.unsaved_leave {
            let hint = match action {
                LeaveAction::BackToList => strings::BACK_WITHOUT_SAVING,
                LeaveAction::CloseWindow => strings::CLOSE_WITHOUT_SAVING,
            };
            status = status.start(StatusItem::text(hint));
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
                                    if view.try_leave(LeaveAction::BackToList, cx) {
                                        cx.emit(BackToList);
                                    }
                                }),
                            )),
                    )
                    .child(Text::new(strings::finding_id(self.id())).muted())
                    .child(div().flex_1())
                    .when_some(elapsed, |bar, seconds| {
                        bar.child(Text::new(strings::REWRITING))
                            .child(Text::new(strings::rewrite_elapsed(seconds)).muted())
                            .child(
                                div()
                                    .id("annotate-stop")
                                    .debug_selector(|| "annotate-stop".into())
                                    .child(Button::new("stop", strings::STOP_REWRITE).on_click(
                                        cx.listener(|view, _, _, cx| {
                                            cx.emit(CancelRewrite {
                                                id: view.id().to_owned(),
                                                confirmed_owner: None,
                                            })
                                        }),
                                    )),
                            )
                    })
                    .when(orphaned, |bar| {
                        bar.child(
                            div()
                                .id("annotate-reset-rewrite")
                                .debug_selector(|| "annotate-reset-rewrite".into())
                                .child(
                                    Button::new(
                                        "reset-rewrite",
                                        if self.confirm_rewrite_owner.is_some() {
                                            strings::FORCE_RESET_REWRITE
                                        } else {
                                            strings::RESET_REWRITE
                                        },
                                    )
                                    .on_click(cx.listener(
                                        |view, _, _, cx| {
                                            cx.emit(CancelRewrite {
                                                id: view.id().to_owned(),
                                                confirmed_owner: view.confirm_rewrite_owner,
                                            })
                                        },
                                    )),
                                ),
                        )
                    })
                    .when_some(rewrite_hint, |bar, hint| {
                        bar.child(Text::new(hint).size(TextSize::Small).muted())
                    })
                    .when(!past_round || failed || elapsed.is_some(), |bar| {
                        bar.child(
                            div()
                                .id("annotate-rewrite")
                                .debug_selector(|| "annotate-rewrite".into())
                                .child(
                                    Button::new(
                                        "rewrite",
                                        if failed {
                                            strings::RETRY_REWRITE
                                        } else {
                                            strings::REQUEST_REWRITE
                                        },
                                    )
                                    .variant(Variant::Primary)
                                    .disabled(!rewrite_enabled)
                                    .on_click(cx.listener(
                                        |view, _, _, cx| {
                                            cx.emit(RequestRewrite(view.finding.id.clone()))
                                        },
                                    )),
                                ),
                        )
                    })
                    .when(self.can_open_confirmation(), |bar| {
                        bar.child(
                            div()
                                .id("annotate-confirm")
                                .debug_selector(|| "annotate-confirm".into())
                                .child(
                                    Button::new(
                                        "open-confirm",
                                        if crate::confirm::can_confirm(&self.finding) {
                                            strings::CONFIRM
                                        } else {
                                            strings::DISCARD_FINDING
                                        },
                                    )
                                    .on_click(cx.listener(
                                        |view, _, _, cx| {
                                            if view.can_open_confirmation() && view.flush_editor(cx)
                                            {
                                                cx.emit(OpenConfirmation(view.id().to_owned()));
                                            }
                                        },
                                    )),
                                ),
                        )
                    }),
            )
            .when(orphaned && self.confirm_rewrite_owner.is_some(), |view| {
                view.child(
                    div()
                        .id("confirm-rewrite-reset")
                        .debug_selector(|| "confirm-rewrite-reset".into())
                        .px_4()
                        .py_2()
                        .child(Text::new(strings::CONFIRM_RESET_REWRITE)),
                )
            })
            .when(failed, |view| {
                let error = rewrite_error(&self.finding).unwrap_or_default();
                let stopped_at = rewrite_failed_at(&self.finding)
                    .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
                    .map(|at| absolute_time(at.with_timezone(&Local)));
                view.child(
                    div()
                        .id("rewrite-error")
                        .debug_selector(|| "rewrite-error".into())
                        .flex_none()
                        .max_h(px(160.))
                        .overflow_y_scroll()
                        .px_4()
                        .py_2()
                        .bg(hsla(palette.surface))
                        .border_b_1()
                        .border_color(hsla(palette.border))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .child(Badge::new(strings::REWRITE_FAILED).tone(Tone::Danger))
                                .when_some(stopped_at, |bar, at| {
                                    bar.child(
                                        Text::new(strings::rewrite_failed_at(&at))
                                            .size(TextSize::Small)
                                            .muted(),
                                    )
                                }),
                        )
                        .children(
                            error
                                .lines()
                                .map(|line| div().child(Text::new(line.to_owned()))),
                        ),
                )
            })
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
                            .when(comments_changed, |panel| {
                                panel.child(Badge::new(strings::COMMENTS_CHANGED).tone(Tone::Info))
                            })
                            .when(deleted > 0, |panel| {
                                panel.child(
                                    Text::new(strings::comments_deleted_after_request(deleted))
                                        .size(TextSize::Small)
                                        .muted(),
                                )
                            })
                            .when(no_conversation, |panel| {
                                panel.child(
                                    Text::new(strings::NO_CONVERSATION)
                                        .size(TextSize::Small)
                                        .muted(),
                                )
                            })
                            .children(self.draft_notice(cx))
                            .when(can_comment && other_draft.is_none(), |panel| {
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

fn find_draft_comment<'a>(finding: &'a Finding, draft: &DraftComment) -> Option<&'a Comment> {
    let id = draft.comment_id.as_ref()?;
    finding
        .rounds
        .iter()
        .find(|round| round.n == draft.round)?
        .comments
        .iter()
        .find(|comment| &comment.id == id)
}

fn ensure_first_round(finding: &mut Finding) {
    if finding.rounds.is_empty() {
        finding.rounds.push(Round {
            n: 1,
            text: finding.original.clone(),
            comments: Vec::new(),
            generated: None,
            extra: Default::default(),
        });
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
    use std::fs;
    use std::time::Duration;

    use crate::app::{FindingList, load_theme, window_size};
    use crate::examples::{finding, temporary_dirs};
    use crate::model::Model;

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
    }

    fn click(cx: &mut VisualTestContext, selector: &'static str) {
        let bounds = cx.debug_bounds(selector).unwrap();
        cx.simulate_click(bounds.center(), Modifiers::none());
    }

    fn select(cx: &mut VisualTestContext, view: &Entity<AnnotateView>, range: Range) {
        cx.update(|_, cx| {
            let prose = view.read(cx).prose.clone();
            prose.update(cx, |_, cx| {
                cx.emit(ProseViewEvent::Selected {
                    range: range.start..range.end,
                })
            });
        });
        draw(cx);
    }

    #[gpui::test]
    fn discarding_a_draft_from_preview_clears_selection_but_keeps_rewrite_state(
        cx: &mut TestAppContext,
    ) {
        let sample = finding(
            "2026-01-01-0042",
            Status::Draft,
            Source::Chat,
            "example-app",
            "parseDate の戻り値は日付です。",
        );
        cx.update(|cx| load_theme(cx, Mode::Paper));
        let (view, cx) =
            cx.add_window_view(move |window, cx| AnnotateView::new(sample, None, None, window, cx));
        cx.simulate_resize(window_size());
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
        cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                assert!(view.editor.is_some());
                assert!(view.prose.read(cx).selected_range().is_some());
                view.select_thread(0, cx);
                let started = Instant::now();
                view.rewrite_started = Some(started);
                view.confirm_rewrite_owner = Some(42);
                view.error = Some(strings::REWRITE_SAVE_FAILED);
                let refreshed = view.finding.clone();
                view.comment_draft_discarded(refreshed, window, cx);
                assert!(view.editor.is_none());
                assert!(view.selected.is_none());
                assert!(view.prose.read(cx).selected_range().is_none());
                assert_eq!(view.rewrite_started, Some(started));
                assert_eq!(view.confirm_rewrite_owner, Some(42));
                assert_eq!(view.error, Some(strings::REWRITE_SAVE_FAILED));
            })
        });
    }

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
        cx.simulate_resize(window_size());
        draw(cx);
        click(cx, "finding-2026-01-01-0042");
        draw(cx);
        click(cx, "annotate-rewrite");
        assert_eq!(store.load(id).unwrap().status, Status::Draft);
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
        cx.simulate_keystrokes("escape");
        draw(cx);
        let view = cx.read(|cx| root.read(cx).annotation.as_ref().unwrap().0.clone());
        assert!(cx.read(|cx| view.read(cx).editor.is_none()));
        assert_eq!(store.load(id).unwrap(), saved);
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

        select(
            cx,
            &view,
            Range {
                start: 0,
                end: "parseDate".len(),
            },
        );
        cx.simulate_input("古い範囲の下書き");
        clock.advance_clock(Duration::from_millis(300));
        draw(cx);
        assert!(DraftComment::restore(&store.load(id).unwrap(), 1).is_some());
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-a backspace"
        } else {
            "ctrl-a backspace"
        });
        let new_range = Range {
            start: "parseDate ".len(),
            end: report.len(),
        };
        select(cx, &view, new_range.clone());
        assert!(DraftComment::restore(&store.load(id).unwrap(), 1).is_none());
        cx.read(|cx| {
            assert_eq!(
                view.read(cx).editor.as_ref().unwrap().draft.range,
                new_range
            )
        });
    }

    #[gpui::test]
    fn failed_save_warns_before_leaving_and_does_not_replace_the_list_model(
        cx: &mut TestAppContext,
    ) {
        cx.update(|cx| load_theme(cx, Mode::Paper));
        for action in [LeaveAction::BackToList, LeaveAction::CloseWindow] {
            let temp = tempfile::tempdir().unwrap();
            let dirs = temporary_dirs(temp.path());
            let id = "2026-01-01-0042";
            let mut sample = finding(
                id,
                Status::Draft,
                Source::Chat,
                "example-app",
                "parseDate の説明",
            );
            sample.rounds.clear();
            Findings::new(&dirs).save(&sample).unwrap();
            let findings_path = dirs.findings();
            let (root, cx) = cx.add_window_view(move |window, cx| {
                FindingList::attach(window, cx);
                let view = FindingList {
                    model: Model::new(vec![sample], Default::default()),
                    dirs: Some(dirs),
                    last_loaded: Some("2026-01-01 10:08:00".into()),
                    ..Default::default()
                };
                FindingList::install_close_handler(&cx.entity(), window, cx);
                view
            });
            cx.simulate_resize(window_size());
            draw(cx);
            click(cx, "finding-2026-01-01-0042");
            draw(cx);
            let view = cx.read(|cx| root.read(cx).annotation.as_ref().unwrap().0.clone());
            select(
                cx,
                &view,
                Range {
                    start: 0,
                    end: "parseDate".len(),
                },
            );
            cx.simulate_input("説明を補ってください。");
            fs::rename(&findings_path, temp.path().join("saved-findings")).unwrap();
            fs::write(&findings_path, b"example").unwrap();
            match action {
                LeaveAction::BackToList => click(cx, "annotate-back"),
                LeaveAction::CloseWindow => assert!(!cx.simulate_close()),
            }
            draw(cx);
            cx.read(|cx| {
                assert!(root.read(cx).annotation.is_some());
                assert_eq!(view.read(cx).error, Some(strings::SAVE_FAILED));
                assert!(view.read(cx).unsaved_leave == Some(action));
            });
            match action {
                LeaveAction::BackToList => {
                    click(cx, "annotate-back");
                    draw(cx);
                    cx.read(|cx| {
                        let root = root.read(cx);
                        assert!(root.annotation.is_none());
                        assert!(root.model.finding(id).unwrap().rounds.is_empty());
                    });
                }
                LeaveAction::CloseWindow => assert!(cx.simulate_close()),
            }
        }
    }
}
