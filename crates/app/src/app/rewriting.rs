use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, ensure};
use gpui::{Context, Entity, Task, Window};
use ja_readability_core::backend::{Backend, BackendError, RewriteRequest, RewriteResult};
use ja_readability_core::claude_cli::ClaudeCli;
use ja_readability_core::config::Config;
use ja_readability_core::dirs::Dirs;
use ja_readability_core::finding::{Finding, Findings, Round, Status};
use ja_readability_core::proc::{CancelGuard, CancelHandle};
use ja_readability_core::rewrite::{RewriteContext, mark_failed, request_rewrite, reset_rewrite};

use super::{AnnotateView, FindingList};
use crate::strings;

const CHANGED_COMMENTS: &str = "changedComments";

pub(super) struct RewriteJob {
    pub(super) started: Instant,
    cancel: CancelHandle,
    _guard: CancelGuard,
    _timer: Task<()>,
}

struct ClaudeBackend(Dirs);

impl Backend for ClaudeBackend {
    fn rewrite(&self, req: &RewriteRequest) -> Result<RewriteResult, BackendError> {
        ClaudeCli::from_dirs(&self.0)?.rewrite(req)
    }
}

impl FindingList {
    fn open_annotation(&self, id: &str, cx: &Context<Self>) -> Option<Entity<AnnotateView>> {
        let annotation = &self.annotation.as_ref()?.0;
        (annotation.read(cx).id() == id).then(|| annotation.clone())
    }

    pub(super) fn start_rewrite(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dirs) = self.dirs.clone() else {
            return;
        };
        if self.rewrites.contains_key(id) {
            return;
        }
        let Some(annotation) = self.open_annotation(id, cx) else {
            return;
        };
        if !annotation.update(cx, |view, cx| {
            view.ready_to_rewrite() && view.flush_editor(cx)
        }) {
            return;
        }

        let store = Findings::new(&dirs);
        let snapshot = (|| -> Result<Option<Finding>> {
            let mut finding = store.load(id)?;
            if !matches!(finding.status, Status::Draft | Status::Failed)
                || finding
                    .rounds
                    .last()
                    .is_none_or(|round| round.comments.is_empty())
            {
                return Ok(None);
            }
            reset_rewrite(&mut finding, Status::Generating);
            store.save(&finding)?;
            Ok(Some(finding))
        })();
        let snapshot = match snapshot {
            Ok(Some(finding)) => finding,
            Ok(None) => return,
            Err(error) => {
                self.rewrite_save_failed(id, &error, cx);
                return;
            }
        };
        let backend = self
            .backend
            .clone()
            .unwrap_or_else(|| Arc::new(ClaudeBackend(dirs.clone())));
        let cancel = CancelHandle::default();
        let request_cancel = cancel.clone();
        let started = Instant::now();
        let (send, recv) = async_channel::bounded(1);
        let input = snapshot.clone();
        let thread = std::thread::Builder::new()
            .name("jr-rewrite".into())
            .spawn(move || {
                let result = (|| {
                    let config = Config::load(&dirs)?;
                    let mut context = RewriteContext::new(&dirs);
                    context.model = config
                        .rewrite
                        .model
                        .or_else(|| input.session.as_ref()?.model.clone());
                    context.cancel = request_cancel;
                    request_rewrite(&input, backend.as_ref(), context)
                })();
                let _ = send.send_blocking(result);
            });
        if let Err(error) = thread {
            self.finish_rewrite(&snapshot, Err(BackendError::Io(error).into()), window, cx);
            return;
        }

        let timer_id = id.to_owned();
        let timer = cx.spawn(async move |weak, cx| {
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                if weak
                    .update(cx, |view, cx| {
                        if let Some(annotation) = view.open_annotation(&timer_id, cx) {
                            annotation.update(cx, |_, cx| cx.notify());
                        }
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
        self.rewrites.insert(
            id.to_owned(),
            RewriteJob {
                started,
                cancel: cancel.clone(),
                _guard: cancel.guard(),
                _timer: timer,
            },
        );
        self.publish_rewrite(snapshot.clone(), false, window, cx);
        annotation.update(cx, |view, cx| view.show_rewrite(started, cx));
        cx.spawn_in(window, async move |weak, cx| {
            let result = recv
                .recv()
                .await
                .unwrap_or_else(|_| Err(anyhow::anyhow!(strings::REWRITE_FAILED)));
            if cancel.is_cancelled() {
                return;
            }
            let _ = cx.update(|window, cx| {
                let _ = weak.update(cx, |view, cx| {
                    view.rewrites.remove(&snapshot.id);
                    view.finish_rewrite(&snapshot, result, window, cx);
                });
            });
        })
        .detach();
    }

    fn finish_rewrite(
        &mut self,
        snapshot: &Finding,
        mut result: Result<Finding>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = &snapshot.id;
        if let Some(annotation) = self.open_annotation(id, cx)
            && !annotation.update(cx, |view, cx| view.flush_editor(cx))
            && result.is_ok()
        {
            result = Err(anyhow::anyhow!(strings::SAVE_FAILED));
        }
        let saved = self.update_rewrite(id, |finding| {
            let result = result.and_then(|generated| append_round(finding, snapshot, generated));
            if let Err(error) = result {
                *finding = mark_failed(finding, &error);
            }
        });
        match saved {
            Ok(finding) => {
                let select_latest = finding.status == Status::Draft;
                self.publish_rewrite(finding, select_latest, window, cx);
            }
            Err(error) => self.rewrite_save_failed(id, &error, cx),
        }
    }

    pub(super) fn cancel_rewrite(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(annotation) = self.open_annotation(id, cx) {
            annotation.update(cx, |view, cx| view.flush_editor(cx));
        }
        let Some(result) = self.stop_rewrite(id) else {
            return;
        };
        match result {
            Ok(finding) => self.publish_rewrite(finding, false, window, cx),
            Err(error) => self.rewrite_save_failed(id, &error, cx),
        }
    }

    pub(super) fn stop_all_rewrites(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<_> = self.rewrites.keys().cloned().collect();
        for id in ids {
            if let Some(Err(error)) = self.stop_rewrite(&id) {
                self.rewrite_save_failed(&id, &error, cx);
            }
        }
    }

    fn stop_rewrite(&mut self, id: &str) -> Option<Result<Finding>> {
        self.rewrites.get(id)?.cancel.cancel();
        // 窓を閉じる操作もユーザーによる中止なので、失敗ではなく下書きに戻す。
        let saved = self.update_rewrite(id, |finding| reset_rewrite(finding, Status::Draft));
        if saved.is_ok() {
            self.rewrites.remove(id);
        }
        Some(saved)
    }

    fn update_rewrite(&self, id: &str, change: impl FnOnce(&mut Finding)) -> Result<Finding> {
        let store = Findings::new(self.dirs.as_ref().context(strings::REWRITE_SAVE_FAILED)?);
        let mut finding = store.load(id)?;
        // 別の操作が状態を変えていた場合は、新しい状態を保つ。
        ensure!(
            finding.status == Status::Generating,
            "{}",
            strings::REWRITE_SOURCE_CHANGED
        );
        change(&mut finding);
        store.save(&finding)?;
        Ok(finding)
    }

    fn publish_rewrite(
        &mut self,
        finding: Finding,
        select_latest: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.rewritten.insert(finding.id.clone());
        if let Some(annotation) = self.open_annotation(&finding.id, cx) {
            annotation.update(cx, |view, cx| {
                view.apply_rewrite(finding.clone(), select_latest, window, cx)
            });
        }
        self.model.replace(finding);
        cx.notify();
    }

    fn rewrite_save_failed(&mut self, id: &str, error: &anyhow::Error, cx: &mut Context<Self>) {
        eprintln!("jr: {error:#}");
        if let Some(annotation) = self.open_annotation(id, cx) {
            let running = self.rewrites.contains_key(id);
            annotation.update(cx, |view, cx| view.rewrite_save_failed(running, cx));
        }
        self.message = Some(strings::REWRITE_SAVE_FAILED.into());
        cx.notify();
    }
}

fn append_round(finding: &mut Finding, snapshot: &Finding, mut generated: Finding) -> Result<()> {
    let requested = snapshot
        .rounds
        .last()
        .context(strings::REWRITE_SOURCE_CHANGED)?;
    let current = finding
        .rounds
        .last()
        .context(strings::REWRITE_SOURCE_CHANGED)?;
    ensure!(
        current.n == requested.n && current.text == requested.text,
        "{}",
        strings::REWRITE_SOURCE_CHANGED
    );
    let mut round = generated
        .rounds
        .pop()
        .context(strings::REWRITE_SOURCE_CHANGED)?;
    let mut changed = Vec::new();
    for comment in &current.comments {
        if !requested.comments.contains(comment) {
            changed.push(comment.id.as_str());
        }
    }
    for comment in &requested.comments {
        if !current.comments.iter().any(|saved| saved.id == comment.id) {
            changed.push(comment.id.as_str());
        }
    }
    if !changed.is_empty() {
        round
            .extra
            .insert(CHANGED_COMMENTS.into(), serde_json::json!(changed));
    }
    finding.rounds.push(round);
    reset_rewrite(finding, Status::Draft);
    Ok(())
}

pub(super) fn changed_comments(round: &Round) -> impl Iterator<Item = &str> {
    round
        .extra
        .get(CHANGED_COMMENTS)
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(serde_json::Value::as_str)
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

    use gpui::{Modifiers, TestAppContext, VisualTestContext};
    use ja_readability_core::rewrite::rewrite_error;
    use lievre_gpui::core::theme::Mode;

    use super::*;
    use crate::annotate::DraftComment;
    use crate::app::{RequestRewrite, load_theme, window_size};
    use crate::examples::{annotation, temporary_dirs};
    use crate::model::Model;

    const ID: &str = "2026-01-01-0042";
    const WAIT: Duration = Duration::from_secs(5);

    struct FakeBackend(Sender<Received>);

    struct Received {
        request: RewriteRequest,
        reply: Sender<Result<RewriteResult, BackendError>>,
        stopped: Receiver<()>,
    }

    impl Backend for FakeBackend {
        fn rewrite(&self, req: &RewriteRequest) -> Result<RewriteResult, BackendError> {
            let (reply, result) = mpsc::channel();
            let (stopped, exit) = mpsc::channel();
            self.0
                .send(Received {
                    request: req.clone(),
                    reply,
                    stopped: exit,
                })
                .unwrap();
            while !req.cancel.is_cancelled() {
                match result.recv_timeout(Duration::from_millis(5)) {
                    Ok(result) => return result,
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => {
                        return Err(BackendError::Cancelled);
                    }
                }
            }
            let _ = stopped.send(());
            Err(BackendError::Cancelled)
        }
    }

    struct Fixture {
        _temp: tempfile::TempDir,
        store: Findings,
        root: Entity<FindingList>,
        requests: Receiver<Received>,
    }

    impl Fixture {
        fn open(cx: &mut TestAppContext) -> (Self, &mut VisualTestContext) {
            cx.background_executor.allow_parking();
            let temp = tempfile::tempdir().unwrap();
            let dirs = temporary_dirs(temp.path());
            std::fs::create_dir_all(&dirs.config).unwrap();
            std::fs::write(dirs.config_file(), "[rewrite]\nmodel = 'example-model'\n").unwrap();
            let store = Findings::new(&dirs);
            let mut finding = annotation();
            finding.rounds.truncate(1);
            store.save(&finding).unwrap();
            let (send, requests) = mpsc::channel();
            cx.update(|cx| load_theme(cx, Mode::Paper));
            let (root, cx) = cx.add_window_view(move |window, cx| {
                FindingList::attach(window, cx);
                FindingList::install_close_handler(&cx.entity(), window, cx);
                FindingList {
                    model: Model::new(vec![finding], Default::default()),
                    dirs: Some(dirs),
                    backend: Some(Arc::new(FakeBackend(send))),
                    ..Default::default()
                }
            });
            cx.simulate_resize(window_size());
            click(cx, "finding-2026-01-01-0042");
            (
                Self {
                    _temp: temp,
                    store,
                    root,
                    requests,
                },
                cx,
            )
        }

        fn finding(&self) -> Finding {
            self.store.load(ID).unwrap()
        }

        fn request(&self, cx: &mut VisualTestContext) -> Received {
            click(cx, "annotate-rewrite");
            let received = self.requests.recv_timeout(WAIT).unwrap();
            assert_eq!(self.finding().status, Status::Generating);
            assert_eq!(received.request.model.as_deref(), Some("example-model"));
            received
        }

        fn wait_for_status(&self, cx: &mut VisualTestContext, status: Status) -> Finding {
            let deadline = Instant::now() + WAIT;
            loop {
                draw(cx);
                let finding = self.finding();
                if finding.status == status {
                    return finding;
                }
                assert!(
                    Instant::now() < deadline,
                    "状態が {:?} のまま",
                    finding.status
                );
                std::thread::sleep(Duration::from_millis(5));
            }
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

    fn reply_success(request: Received) {
        request
            .reply
            .send(Ok(RewriteResult {
                text: "parseDate は空の入力を EmptyInput エラーとして返します。".into(),
                ..Default::default()
            }))
            .unwrap();
    }

    #[gpui::test]
    fn makes_one_rewrite_and_keeps_comments_and_metadata_saved_during_generation(
        cx: &mut TestAppContext,
    ) {
        let (fixture, cx) = Fixture::open(cx);
        let mut current = fixture.finding();
        current.tags.push("構成".into());
        fixture.store.save(&current).unwrap();

        let request = fixture.request(cx);
        let annotation = cx.read(|cx| fixture.root.read(cx).annotation.as_ref().unwrap().0.clone());
        click(cx, "annotate-rewrite");
        cx.update(|_, cx| annotation.update(cx, |_, cx| cx.emit(RequestRewrite(ID.into()))));
        assert_eq!(fixture.finding().tags, ["構成"]);
        assert_eq!(request.request.comments, current.rounds[0].comments);
        assert!(matches!(
            fixture.requests.try_recv(),
            Err(TryRecvError::Empty)
        ));

        click(cx, "annotate-back");
        cx.read(|cx| {
            assert_eq!(
                fixture.root.read(cx).model.finding(ID).unwrap().status,
                Status::Generating
            );
        });
        click(cx, "finding-2026-01-01-0042");
        assert!(cx.debug_bounds("annotate-stop").is_some());
        click(cx, "delete-c3");
        click(cx, "confirm-delete-c3");
        current = fixture.finding();
        current.rounds[0].comments[0].body = "EmptyInput の例を書いてください。".into();
        let mut added = current.rounds[0].comments[1].clone();
        added.id = "c4".into();
        current.rounds[0].comments.push(added);
        current.tags.push("用語".into());
        fixture.store.save(&current).unwrap();
        reply_success(request);

        let saved = fixture.wait_for_status(cx, Status::Draft);
        assert_eq!(saved.tags, current.tags);
        assert_eq!(saved.rounds[0].comments, current.rounds[0].comments);
        assert_eq!(saved.rounds.len(), 2);
        assert_eq!(saved.rounds[1].n, 2);
        assert_eq!(
            changed_comments(&saved.rounds[1]).collect::<Vec<_>>(),
            ["c1", "c4", "c3"]
        );
        assert_eq!(saved.rounds[1].generated.as_ref().unwrap().answers.len(), 3);
        cx.read(|cx| {
            let root = fixture.root.read(cx);
            assert_eq!(root.annotation.as_ref().unwrap().0.read(cx).round().n, 2);
        });
        assert!(matches!(
            fixture.requests.try_recv(),
            Err(TryRecvError::Empty)
        ));
    }

    #[gpui::test]
    fn failed_rewrite_keeps_comments_editable_and_can_be_retried(cx: &mut TestAppContext) {
        let (fixture, cx) = Fixture::open(cx);
        let request = fixture.request(cx);
        request.reply.send(Err(BackendError::Timeout)).unwrap();
        let failed = fixture.wait_for_status(cx, Status::Failed);
        assert_eq!(
            rewrite_error(&failed),
            Some(BackendError::Timeout.to_string().as_str())
        );
        assert_eq!(failed.rounds[0].comments, request.request.comments);
        assert_eq!(failed.rounds.len(), 1);
        assert!(cx.debug_bounds("rewrite-error").is_some());
        click(cx, "delete-c3");
        click(cx, "confirm-delete-c3");
        let retry = fixture.request(cx);
        assert_eq!(retry.request.comments.len(), 2);
        reply_success(retry);
        let saved = fixture.wait_for_status(cx, Status::Draft);
        assert_eq!(saved.rounds.len(), 2);
        assert!(rewrite_error(&saved).is_none());
    }

    #[gpui::test]
    fn stopping_and_closing_cancel_the_backend_and_restore_draft(cx: &mut TestAppContext) {
        let (fixture, cx) = Fixture::open(cx);
        let first = fixture.request(cx);
        click(cx, "annotate-stop");
        first.stopped.recv_timeout(WAIT).unwrap();
        let saved = fixture.wait_for_status(cx, Status::Draft);
        assert_eq!(saved.rounds.len(), 1);
        assert!(rewrite_error(&saved).is_none());

        let second = fixture.request(cx);
        assert!(cx.simulate_close());
        second.stopped.recv_timeout(WAIT).unwrap();
        let saved = fixture.finding();
        assert_eq!(saved.status, Status::Draft);
        assert_eq!(saved.rounds[0].comments, second.request.comments);
        assert_eq!(saved.rounds.len(), 1);
    }

    #[gpui::test]
    fn quitting_the_app_cancels_rewrites_while_the_list_is_open(cx: &mut TestAppContext) {
        let (fixture, window) = Fixture::open(cx);
        let request = fixture.request(window);
        click(window, "annotate-back");
        cx.update(gpui::App::shutdown);
        request.stopped.recv_timeout(WAIT).unwrap();
        assert_eq!(fixture.finding().status, Status::Draft);
    }

    #[gpui::test]
    fn an_unsubmitted_comment_survives_the_automatic_round_switch(cx: &mut TestAppContext) {
        let (fixture, cx) = Fixture::open(cx);
        let request = fixture.request(cx);
        let original = request.request.comments[0].clone();
        click(cx, "edit-c1");
        cx.simulate_input("入力の例も書いてください。");
        reply_success(request);
        let saved = fixture.wait_for_status(cx, Status::Draft);
        let draft = DraftComment::restore(&saved, 0).unwrap();
        assert!(draft.body.contains("入力の例も書いてください。"));
        assert_eq!(saved.rounds[0].comments[0], original);
        let annotation = cx.read(|cx| fixture.root.read(cx).annotation.as_ref().unwrap().0.clone());
        cx.update(|window, cx| {
            annotation.update(cx, |view, cx| {
                assert_eq!(view.round().n, 2);
                view.switch_round(0, window, cx);
            });
        });
        cx.simulate_keystrokes(if cfg!(target_os = "macos") {
            "cmd-enter"
        } else {
            "ctrl-enter"
        });
        draw(cx);
        let saved = fixture.finding();
        assert_eq!(saved.rounds[0].comments[0].body, draft.body);
        assert!(DraftComment::stored(&saved).is_none());
    }

    #[test]
    fn startup_recovers_a_saved_generating_finding_before_showing_it() {
        let temp = tempfile::tempdir().unwrap();
        let dirs: Dirs = temporary_dirs(temp.path());
        let store = Findings::new(&dirs);
        let mut finding = annotation();
        finding.status = Status::Generating;
        store.save(&finding).unwrap();
        let updates = crate::watch::start(dirs).unwrap();
        let deadline = Instant::now() + WAIT;
        let update = loop {
            if let Ok(update) = updates.try_recv() {
                break update;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(5));
        };
        assert_eq!(
            update.model.unwrap().finding(ID).unwrap().status,
            Status::Failed
        );
        let recovered = store.load(ID).unwrap();
        assert_eq!(recovered.status, Status::Failed);
        assert_eq!(recovered.rounds, finding.rounds);
        assert_eq!(
            rewrite_error(&recovered),
            Some(strings::REWRITE_INTERRUPTED)
        );
    }
}
