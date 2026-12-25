mod annotate_view;
mod checks_view;
mod confirm_view;
mod import_view;
mod rewriting;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use anyhow::{Context as _, Result};
use gpui::prelude::FluentBuilder;
use gpui::{
    App, AppContext, Bounds, Context, Entity, EventEmitter, InteractiveElement, IntoElement,
    ParentElement, Pixels, Render, SharedString, Size, StatefulInteractiveElement, Styled,
    Subscription, Task, Window, WindowAppearance, WindowBounds, WindowOptions, div, px, size,
};
use ja_readability_core::backend::Backend;
use ja_readability_core::config::Config;
use ja_readability_core::dirs::Dirs;
use ja_readability_core::finding::{Finding, Findings, Status};
use lievre_gpui::core::theme::{Mode, Theme, ThemeSetting};
use lievre_gpui::tokens::SCHEMES;
use lievre_gpui::ui::button::{Badge, Button, Tone};
use lievre_gpui::ui::file_list::{FileList, FileListGroup, FileListItem, FileListRow};
use lievre_gpui::ui::status_bar::{StatusBar, StatusItem};
use lievre_gpui::ui::text::{Heading, HeadingSize, Text, TextSize};
use lievre_gpui::ui::{ActiveTheme, LievreTheme, hsla, sans};

use crate::model::{Filters, Model, Row, STATUSES, absolute_time, project_name};
use crate::{strings, watch};
use annotate_view::{AnnotateView, BackToList, CancelRewrite, LeaveAction, OpenConfirmation};
use checks_view::{CheckRunner, ChecksView};
use confirm_view::{ConfirmEvent, ConfirmView, TagSuggester, claude_suggester};
use import_view::{ImportRunner, ImportView};
use rewriting::RewriteJob;

pub fn window_size() -> Size<Pixels> {
    size(px(1280.), px(820.))
}

fn dark(appearance: WindowAppearance) -> bool {
    matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    )
}

pub fn load_theme(cx: &mut App, mode: Mode) {
    lievre_gpui::ui::load_fonts(cx);
    cx.set_global(LievreTheme(Theme::new(SCHEMES[0].clone(), mode)));
    lievre_gpui::ui::composer::init(cx);
    lievre_gpui::ui::prose_view::init(cx);
}

pub fn run(dirs: Dirs) -> Result<()> {
    // app.lock で窓を一つにするのは次の段。
    let updates = watch::start(dirs.clone())?;
    gpui_platform::application().run(move |cx: &mut App| {
        let theme = ThemeSetting::System;
        load_theme(cx, theme.resolve(dark(cx.window_appearance())));
        let bounds = Bounds::centered(None, window_size(), cx);
        let result = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(gpui::TitlebarOptions {
                        title: Some(strings::TITLE.into()),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                move |window, cx| {
                    window
                        .observe_window_appearance(move |window, cx| {
                            cx.global_mut::<LievreTheme>().0.mode =
                                theme.resolve(dark(window.appearance()));
                            cx.refresh_windows();
                        })
                        .detach();
                    let view = cx.new(|cx| FindingList::watch(dirs, updates, window, cx));
                    FindingList::install_close_handler(&view, window, cx);
                    view
                },
            )
            .context(strings::OPEN_WINDOW);
        if let Err(error) = result {
            eprintln!("jr: {error:#}");
            std::process::exit(1);
        }
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
    Ok(())
}

pub struct OpenFinding(pub String);
pub struct RequestRewrite(pub String);

#[derive(Default)]
pub struct FindingList {
    model: Model,
    filters: Filters,
    last_loaded: Option<String>,
    inbox_state: &'static str,
    message: Option<String>,
    inbox_failed: bool,
    findings_failed: bool,
    dirs: Option<Dirs>,
    annotation: Option<(Entity<AnnotateView>, Subscription, Subscription)>,
    confirmation: Option<(Entity<ConfirmView>, Subscription)>,
    checks_page: Option<(Entity<ChecksView>, Subscription)>,
    check_runner: Option<CheckRunner>,
    import_page: Option<(Entity<ImportView>, Subscription)>,
    import_runner: Option<ImportRunner>,
    import_target: Option<crate::import_flow::ExportTarget>,
    /// None ならタグの案を頼まない(見本と試験)。
    tag_suggester: Option<TagSuggester>,
    backend: Option<Arc<dyn Backend>>,
    rewrites: HashMap<String, RewriteJob>,
    locally_saved: HashSet<String>,
    _updates: Option<Task<()>>,
}

impl EventEmitter<OpenFinding> for FindingList {}
impl EventEmitter<RequestRewrite> for FindingList {}

impl FindingList {
    fn install_close_handler(view: &Entity<Self>, window: &Window, cx: &App) {
        let weak = view.downgrade();
        // macOS の終了操作は窓の should_close を通らないので、書きかけの末尾をここで保存する。
        let quitting = weak.clone();
        cx.on_app_quit(move |cx| {
            quitting
                .update(cx, |view, cx| {
                    if let Some((annotation, _, _)) = &view.annotation {
                        annotation.update(cx, |view, cx| {
                            view.flush_editor(cx);
                        });
                    }
                    view.stop_all_rewrites(cx);
                    view.stop_suggestion(cx);
                    view.close_checks(cx);
                    view.close_import(cx);
                })
                .ok();
            async {}
        })
        .detach();
        window.on_window_should_close(cx, move |_, cx| {
            weak.update(cx, |view, cx| {
                let may_close = view.annotation.as_ref().is_none_or(|(annotation, _, _)| {
                    annotation.update(cx, |view, cx| view.try_leave(LeaveAction::CloseWindow, cx))
                });
                if may_close {
                    view.stop_all_rewrites(cx);
                    view.stop_suggestion(cx);
                    view.close_checks(cx);
                    view.close_import(cx);
                }
                may_close
            })
            .unwrap_or(true)
        });
    }

    fn attach(window: &Window, cx: &mut Context<Self>) {
        let this = cx.entity();
        cx.subscribe_in(&this, window, |view, _, OpenFinding(id), window, cx| {
            view.open(id, window, cx);
        })
        .detach();
    }

    fn open(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.dirs.as_ref().map(Findings::new);
        let finding = match &store {
            Some(store) => store.load(id).ok(),
            None => self.model.finding(id).cloned(),
        };
        let Some(finding) = finding else {
            self.message = Some(strings::OPEN_FINDING_FAILED.into());
            cx.notify();
            return;
        };
        self.confirmation = None;
        if finding.status == Status::Confirmed {
            self.annotation = None;
            self.show_confirmation(finding, window, cx);
            return;
        }
        let saved_at = self.dirs.as_ref().and_then(|dirs| {
            let path = dirs
                .findings()
                .join(id.get(..4)?)
                .join(format!("{id}.json"));
            let modified = path.metadata().ok()?.modified().ok()?;
            Some(absolute_time(modified.into()))
        });
        let annotation = cx.new(|cx| AnnotateView::new(finding, store, saved_at, window, cx));
        if let Some(job) = self.rewrites.get(id) {
            annotation.update(cx, |view, cx| view.show_rewrite(job.started, cx));
        }
        let back = cx.subscribe(&annotation, |view, annotation, _: &BackToList, cx| {
            if let Some(finding) = annotation.read(cx).saved_finding() {
                view.model.replace(finding.clone());
            }
            view.annotation = None;
            cx.notify();
        });
        let rewrite = cx.subscribe_in(
            &annotation,
            window,
            |view, _, RequestRewrite(id), window, cx| view.start_rewrite(id, window, cx),
        );
        cx.subscribe_in(
            &annotation,
            window,
            |view, _, request: &CancelRewrite, window, cx| {
                view.cancel_rewrite(&request.id, request.confirmed_owner, window, cx);
            },
        )
        .detach();
        cx.subscribe_in(
            &annotation,
            window,
            |view, _, OpenConfirmation(id), window, cx| view.open_confirmation(id, window, cx),
        )
        .detach();
        self.annotation = Some((annotation, back, rewrite));
        self.message = None;
        cx.notify();
    }

    fn open_confirmation(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.confirmation.is_some() || self.rewrites.contains_key(id) {
            return;
        }
        let Some((annotation, _, _)) = &self.annotation else {
            return;
        };
        if annotation.read(cx).id() != id {
            return;
        }
        let finding = match &self.dirs {
            Some(dirs) => Findings::new(dirs).load(id).ok(),
            None => self.model.finding(id).cloned(),
        };
        match finding {
            Some(finding) if crate::confirm::can_discard(&finding) => {
                self.show_confirmation(finding, window, cx);
            }
            _ => annotation.update(cx, AnnotateView::show_confirmation_unavailable),
        }
    }

    fn show_confirmation(&mut self, finding: Finding, window: &mut Window, cx: &mut Context<Self>) {
        let store = self.dirs.as_ref().map(Findings::new);
        let extra = match &self.dirs {
            Some(dirs) if crate::confirm::can_confirm(&finding) => {
                Config::load(dirs).map(|config| config.tags.extra)
            }
            _ => Ok(Vec::new()),
        };
        let suggester = self.tag_suggester.clone();
        let page = cx.new(|cx| ConfirmView::new(finding, store, extra, suggester, window, cx));
        let events = cx.subscribe_in(
            &page,
            window,
            |view, page, event: &ConfirmEvent, window, cx| {
                if matches!(
                    event,
                    ConfirmEvent::Saved | ConfirmEvent::CommentDraftDiscarded
                ) {
                    let finding = page.read(cx).finding().clone();
                    view.locally_saved.insert(finding.id.clone());
                    view.model.replace(finding.clone());
                    if matches!(event, ConfirmEvent::CommentDraftDiscarded) {
                        if let Some((annotation, _, _)) = &view.annotation {
                            annotation.update(cx, |view, cx| {
                                view.comment_draft_discarded(finding, window, cx)
                            });
                        }
                        cx.notify();
                        return;
                    }
                    view.annotation = None;
                }
                view.confirmation = None;
                cx.notify();
            },
        );
        self.confirmation = Some((page, events));
        self.message = None;
        cx.notify();
    }

    fn stop_suggestion(&mut self, cx: &mut Context<Self>) {
        if let Some((page, _)) = &self.confirmation {
            page.update(cx, |view, _| view.stop_suggestion());
        }
    }

    fn open_checks(&mut self, cx: &mut Context<Self>) {
        if self.checks_page.is_some() {
            return;
        }
        let runner = self.check_runner.clone().unwrap_or_else(|| {
            let dirs = self.dirs.clone();
            Arc::new(move |cancel| match &dirs {
                Some(dirs) => crate::checks::load(dirs, cancel),
                None => Ok(None),
            })
        });
        let page = cx.new(|cx| ChecksView::new(runner, cx));
        self.show_checks(page, cx);
    }

    fn show_checks(&mut self, page: Entity<ChecksView>, cx: &mut Context<Self>) {
        let back = cx.subscribe(&page, |view, _, _: &checks_view::BackToList, cx| {
            view.close_checks(cx);
        });
        self.checks_page = Some((page, back));
        cx.notify();
    }

    fn close_checks(&mut self, cx: &mut Context<Self>) {
        if let Some((page, _)) = self.checks_page.take() {
            page.update(cx, ChecksView::stop);
            cx.notify();
        }
    }

    fn open_import(&mut self, cx: &mut Context<Self>) {
        if self.import_page.is_some() {
            return;
        }
        let runner = self
            .import_runner
            .clone()
            .unwrap_or_else(|| match &self.dirs {
                Some(dirs) => import_view::claude_runner(dirs.clone()),
                None => Arc::new(|_, _| Err(anyhow::anyhow!(strings::IMPORT_NO_RULES))),
            });
        let page =
            cx.new(|_| ImportView::new(self.dirs.clone(), runner, self.import_target.clone()));
        self.show_import(page, cx);
    }

    fn show_import(&mut self, page: Entity<ImportView>, cx: &mut Context<Self>) {
        let back = cx.subscribe(&page, |view, _, _: &import_view::BackToList, cx| {
            view.close_import(cx);
        });
        self.import_page = Some((page, back));
        cx.notify();
    }

    fn close_import(&mut self, cx: &mut Context<Self>) {
        if let Some((page, _)) = self.import_page.take() {
            page.update(cx, ImportView::stop);
            cx.notify();
        }
    }

    fn watch(
        dirs: Dirs,
        updates: async_channel::Receiver<watch::Update>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::attach(window, cx);
        let task = cx.spawn(async move |view, cx| {
            while let Ok(update) = updates.recv().await {
                if view
                    .update(cx, |view, cx| {
                        view.inbox_state = if update.polling {
                            strings::POLLING
                        } else {
                            strings::WATCHING
                        };
                        view.inbox_failed = update.inbox_failed;
                        view.findings_failed = update.model.is_err();
                        if let Ok(mut model) = update.model {
                            // 監視スレッドが保存前に読んだ一覧で、画面の状態を巻き戻さない。
                            if let Some(dirs) = &view.dirs {
                                let store = Findings::new(dirs);
                                for id in &view.locally_saved {
                                    if let Ok(finding) = store.load(id) {
                                        model.replace(finding);
                                    }
                                }
                            }
                            view.model = model;
                            view.last_loaded = Some(update.loaded_at);
                        }
                        if update.received {
                            view.message = Some(strings::RECEIVED.into());
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        Self {
            tag_suggester: Some(claude_suggester(dirs.clone())),
            dirs: Some(dirs),
            inbox_state: strings::LOADING,
            _updates: Some(task),
            ..Self::default()
        }
    }

    #[cfg(any(feature = "capture", test))]
    pub fn example(window: &Window, cx: &mut Context<Self>) -> Self {
        Self::attach(window, cx);
        let findings = crate::examples::findings();
        let sent_times = findings
            .iter()
            .enumerate()
            .map(|(index, finding)| {
                (
                    finding.id.clone(),
                    format!("2026-01-01T10:{index:02}:00+09:00"),
                )
            })
            .collect();
        Self {
            model: Model::new(findings, sent_times),
            last_loaded: Some("2026-01-01 10:08:00".into()),
            #[cfg(feature = "capture")]
            inbox_state: strings::SAMPLE,
            ..Self::default()
        }
    }

    #[cfg(feature = "capture")]
    pub fn example_annotation(window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self::example_detail(crate::examples::annotation(), true, window, cx)
    }

    #[cfg(feature = "capture")]
    pub fn example_rewrite(failed: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let view = Self::example_detail(crate::examples::rewrite(failed), false, window, cx);
        if !failed && let Some((annotation, _, _)) = &view.annotation {
            annotation.update(cx, |view, cx| view.show_sample_elapsed(12, cx));
        }
        view
    }

    #[cfg(feature = "capture")]
    pub fn example_confirm(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let finding = crate::examples::confirmation();
        let id = finding.id.clone();
        let mut view = Self::example_detail(finding, false, window, cx);
        view.open_confirmation(&id, window, cx);
        if let Some((page, _)) = &view.confirmation {
            page.update(cx, |page, cx| {
                page.show_sample_suggestion(vec!["指示語".into(), "主語省略".into()], cx)
            });
        }
        view
    }

    #[cfg(feature = "capture")]
    pub fn example_checks(window: &Window, cx: &mut Context<Self>) -> Self {
        let mut view = Self::example(window, cx);
        let page = cx.new(|cx| ChecksView::example(crate::examples::checks(), cx));
        view.show_checks(page, cx);
        view
    }

    #[cfg(feature = "capture")]
    pub fn example_import(scrolled: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut view = Self::example(window, cx);
        let page = cx.new(|cx| ImportView::example(scrolled, window, cx));
        view.show_import(page, cx);
        view
    }

    #[cfg(feature = "capture")]
    fn example_detail(
        finding: ja_readability_core::finding::Finding,
        first_round: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::attach(window, cx);
        let id = finding.id.clone();
        let mut view = Self {
            model: Model::new(vec![finding], Default::default()),
            last_loaded: Some("2026-01-01 10:08:00".into()),
            inbox_state: strings::SAMPLE,
            ..Self::default()
        };
        view.open(&id, window, cx);
        if first_round && let Some((annotation, _, _)) = &view.annotation {
            // 見本は範囲の印と、次の版で返った答えが並ぶ版を開く。
            annotation.update(cx, |view, cx| view.switch_round(0, window, cx));
        }
        view
    }

    fn sidebar(&self, cx: &Context<Self>) -> impl IntoElement {
        let counts = self.model.counts();
        let palette = *cx.palette();
        div()
            .id("facets")
            .w(px(236.))
            .h_full()
            .flex_none()
            .overflow_y_scroll()
            .bg(hsla(palette.surface))
            .border_r_1()
            .border_color(hsla(palette.border))
            .py_2()
            .child(facet(
                strings::STATUS,
                counts.total,
                self.filters.status.as_ref(),
                STATUSES
                    .into_iter()
                    .zip(counts.statuses)
                    .map(|(status, count)| (status, strings::status(status).into(), count)),
                |filters, value| filters.status = value,
                cx,
            ))
            .child(facet(
                strings::PROJECT,
                counts.total,
                self.filters.project.as_ref(),
                counts
                    .projects
                    .into_iter()
                    .map(|(name, count)| (name.to_owned(), project_name(name).into(), count)),
                |filters, value| filters.project = value,
                cx,
            ))
            .child(facet(
                strings::TAGS,
                counts.total,
                self.filters.tag.as_ref(),
                counts
                    .tags
                    .into_iter()
                    .map(|(tag, count)| (tag.to_owned(), tag.to_owned(), count)),
                |filters, value| filters.tag = value,
                cx,
            ))
    }
}

fn facet<T: Clone + PartialEq + 'static>(
    heading: &'static str,
    total: usize,
    selected: Option<&T>,
    entries: impl Iterator<Item = (T, String, usize)>,
    select: fn(&mut Filters, Option<T>),
    cx: &Context<FindingList>,
) -> impl IntoElement {
    // 汎用の List に広げるかは lievre の側。
    let mut rows: Vec<FileListRow> = vec![
        FileListGroup::new(heading).into(),
        FileListItem::new(strings::ALL)
            .progress(total.to_string())
            .into(),
    ];
    let mut values = vec![None];
    for (value, label, count) in entries {
        values.push(Some(value));
        rows.push(FileListItem::new(label).progress(count.to_string()).into());
    }
    let index = values.iter().position(|value| value.as_ref() == selected);
    let height = rows.len() as f32 * cx.theme().density.control_height;
    let view = cx.weak_entity();
    div()
        .flex_none()
        .h(px(height))
        .child(
            FileList::new(heading, rows, index).on_select(move |index, _, cx| {
                let _ = view.update(cx, |view, cx| {
                    select(&mut view.filters, values[index].clone());
                    cx.notify();
                });
            }),
        )
}

fn finding_row(row: Row<'_>, cx: &Context<FindingList>) -> impl IntoElement {
    let id = row.id.to_owned();
    let selector = format!("finding-{id}");
    let palette = *cx.palette();
    let tone = match row.status {
        Status::Draft | Status::Discarded => Tone::Neutral,
        Status::Generating => Tone::Info,
        Status::Failed => Tone::Danger,
        Status::Confirmed => Tone::Success,
    };
    div()
        .id(SharedString::from(selector.clone()))
        .debug_selector(|| selector)
        .role(gpui::Role::Button)
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(2.))
        .px_4()
        .py_1()
        .border_b_1()
        .border_color(hsla(palette.border))
        .bg(hsla(palette.surface_raised))
        .hover(move |style| style.bg(hsla(palette.surface)))
        .cursor_pointer()
        .on_click(cx.listener(move |_, _, _, cx| cx.emit(OpenFinding(id.clone()))))
        .child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(Badge::new(row.source))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(13.))
                        .child(row.project.to_owned()),
                )
                .child(Text::new(row.date).size(TextSize::Small).muted())
                .child(
                    div()
                        .w(px(110.))
                        .flex_none()
                        .child(Badge::new(strings::status(row.status)).tone(tone)),
                ),
        )
        .child(
            div()
                .text_size(px(14.))
                .line_height(px(20.))
                .line_clamp(2)
                .child(row.excerpt),
        )
        .child(
            div()
                .flex()
                .gap_3()
                .child(Text::new(row.comments).size(TextSize::Small).muted())
                .child(Text::new(row.rounds).size(TextSize::Small).muted()),
        )
}

impl Render for FindingList {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some((import, _)) = &self.import_page {
            return import.clone().into_any_element();
        }
        if let Some((checks, _)) = &self.checks_page {
            return checks.clone().into_any_element();
        }
        if let Some((confirmation, _)) = &self.confirmation {
            return confirmation.clone().into_any_element();
        }
        if let Some((annotation, _, _)) = &self.annotation {
            return annotation.clone().into_any_element();
        }
        let palette = *cx.palette();
        let rows: Vec<_> = self
            .model
            .rows(&self.filters)
            .map(|row| finding_row(row, cx))
            .collect();
        let mut status = StatusBar::new("status")
            .start(StatusItem::text(strings::count(
                rows.len(),
                self.model.len(),
            )))
            .start(StatusItem::text(self.inbox_state))
            .end(StatusItem::text(self.last_loaded.as_deref().map_or_else(
                || strings::NO_RELOAD.into(),
                strings::reloaded,
            )));
        if self.model.unreadable > 0 {
            status = status.start(StatusItem::badge(
                strings::unreadable(self.model.unreadable),
                Tone::Danger,
            ));
        }
        if self.inbox_failed {
            status = status.start(StatusItem::badge(strings::INBOX_FAILED, Tone::Danger));
        }
        if self.findings_failed {
            status = status.start(StatusItem::badge(strings::FINDINGS_FAILED, Tone::Danger));
        }
        if let Some(message) = &self.message {
            status = status.start(StatusItem::text(message.clone()));
        }
        let empty = match (self.last_loaded.is_some(), self.findings_failed) {
            (_, true) => strings::FINDINGS_FAILED,
            (false, false) => strings::LOADING,
            (true, false) => self.model.empty_message(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .font(sans(400))
            .text_color(hsla(palette.text))
            .bg(hsla(palette.bg))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(self.sidebar(cx))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_w_0()
                            .min_h_0()
                            .child(
                                div()
                                    .flex()
                                    .flex_none()
                                    .justify_between()
                                    .items_center()
                                    .h(px(62.))
                                    .px_6()
                                    .child(
                                        Heading::new(strings::TITLE)
                                            .level(1)
                                            .size(HeadingSize::Title),
                                    )
                                    .child(div().flex().items_center().gap_2()
                                        .when(self.filters.active(), |actions| {
                                            actions.child(Button::new("reset", strings::RESET).on_click(
                                                cx.listener(|view, _, _, cx| {
                                                    view.filters = Filters::default();
                                                    cx.notify();
                                                }),
                                            ))
                                        })
                                        .child(div().id("open-import").debug_selector(|| "open-import".into())
                                            .child(Button::new("import", strings::OPEN_IMPORT)
                                                .variant(lievre_gpui::ui::button::Variant::Secondary)
                                                .on_click(cx.listener(|view, _, _, cx| view.open_import(cx)))))
                                        .child(div().id("open-checks").debug_selector(|| "open-checks".into())
                                            .child(Button::new("checks", strings::OPEN_CHECKS)
                                                .variant(lievre_gpui::ui::button::Variant::Secondary)
                                                .on_click(cx.listener(|view, _, _, cx| view.open_checks(cx)))))),
                            )
                            .child(
                                div()
                                    .id("findings")
                                    .flex()
                                    .flex_col()
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .px_6()
                                    .pb_4()
                                    .when(rows.is_empty(), |list| {
                                        list.child(div().py_5().child(Text::new(empty).muted()))
                                    })
                                    .when(!rows.is_empty(), |list| {
                                        list.child(
                                            div()
                                                .id("finding-rows")
                                                .debug_selector(|| "finding-rows".into())
                                                .flex()
                                                .flex_col()
                                                .flex_none()
                                                .border_1()
                                                .border_color(hsla(palette.border))
                                                .rounded_md()
                                                .overflow_hidden()
                                                .children(rows),
                                        )
                                    }),
                            ),
                    ),
            )
            .child(status)
            .into_any_element()
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;

    #[gpui::test]
    fn list_draws_eight_finding_rows(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| cx.set_global(LievreTheme(Theme::new(SCHEMES[0].clone(), Mode::Paper))));
        let (view, cx) = cx.add_window_view(|window, cx| FindingList::example(window, cx));
        cx.simulate_resize(window_size());
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let selectors = [
            "finding-2026-01-01-0008",
            "finding-2026-01-01-0007",
            "finding-2026-01-01-0006",
            "finding-2026-01-01-0005",
            "finding-2026-01-01-0004",
            "finding-2026-01-01-0003",
            "finding-2026-01-01-0002",
            "finding-2026-01-01-0001",
        ];
        let rows: Vec<_> = selectors
            .into_iter()
            .map(|selector| cx.debug_bounds(selector).unwrap())
            .collect();
        let container = cx.debug_bounds("finding-rows").unwrap();
        assert!(
            rows.windows(2)
                .all(|pair| pair[0].bottom() == pair[1].top())
        );
        assert_eq!(container.top() + px(1.), rows[0].top());
        assert_eq!(container.bottom() - px(1.), rows[7].bottom());
        cx.simulate_click(rows[0].center(), gpui::Modifiers::none());
        cx.read(|cx| {
            let (confirmation, _) = view.read(cx).confirmation.as_ref().unwrap();
            assert_eq!(confirmation.read(cx).finding().id, "2026-01-01-0008");
        });
    }
}
