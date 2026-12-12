use std::fs;
use std::path::Path;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use anyhow::Result;
use async_channel::{Receiver, Sender};
use chrono::Local;
use ja_readability_core::dirs::Dirs;
use ja_readability_core::inbox::Inbox;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::model::{Model, SentTimes, absolute_time};

const POLL_INTERVAL: Duration = Duration::from_secs(2);
const SETTLE_DELAY: Duration = Duration::from_millis(100);

pub struct Update {
    pub model: Result<Model>,
    pub loaded_at: String,
    pub received: bool,
    pub polling: bool,
    pub inbox_failed: bool,
}

pub fn start(dirs: Dirs) -> std::io::Result<Receiver<Update>> {
    let (tx, rx) = async_channel::bounded(1);
    std::thread::Builder::new()
        .name("jr-inbox".into())
        .spawn(move || watch(dirs, tx))?;
    Ok(rx)
}

fn watch(dirs: Dirs, updates: Sender<Update>) {
    if let Err(error) = Model::recover_interrupted_rewrites(&dirs) {
        eprintln!("jr: {error:#}");
    }
    let path = dirs.inbox();
    let (events, incoming) = mpsc::channel();
    let mut watcher = subscribe(&path, events).ok();
    let inbox = Inbox::new(&dirs);
    let mut previous = None;
    while !updates.is_closed() {
        let (sent_times, inbox_failed) = match inbox.list() {
            Ok(items) => (
                Some(
                    items
                        .into_iter()
                        .map(|item| (item.finding_id, item.sent_at))
                        .collect::<SentTimes>(),
                ),
                false,
            ),
            Err(_) => (None, true),
        };
        let changed = sent_times
            .as_ref()
            .is_some_and(|times| previous.as_ref() != Some(times));
        let received = match (&sent_times, &previous) {
            (Some(times), Some(before)) => {
                times.iter().any(|(id, time)| before.get(id) != Some(time))
            }
            _ => false,
        };
        if changed || inbox_failed || watcher.is_none() || previous.is_none() {
            let model = Model::load(
                &dirs,
                sent_times
                    .as_ref()
                    .or(previous.as_ref())
                    .cloned()
                    .unwrap_or_default(),
            );
            if updates
                .send_blocking(Update {
                    model,
                    loaded_at: absolute_time(Local::now()),
                    received,
                    polling: watcher.is_none(),
                    inbox_failed,
                })
                .is_err()
            {
                break;
            }
        }
        if sent_times.is_some() {
            previous = sent_times;
        }
        while !updates.is_closed() {
            if watcher.is_none() {
                std::thread::sleep(POLL_INTERVAL);
                break;
            }
            match incoming.recv_timeout(POLL_INTERVAL) {
                Ok(true) => {
                    std::thread::sleep(SETTLE_DELAY);
                    if incoming.try_iter().any(|healthy| !healthy) || !path.is_dir() {
                        watcher = None;
                    }
                    break;
                }
                Err(RecvTimeoutError::Timeout) if path.is_dir() => {}
                _ => {
                    watcher = None;
                    break;
                }
            }
        }
    }
}

fn subscribe(path: &Path, events: mpsc::Sender<bool>) -> Result<RecommendedWatcher> {
    fs::create_dir_all(path)?;
    let mut watcher =
        notify::recommended_watcher(move |result: notify::Result<Event>| match result {
            Ok(event) if event.need_rescan() => {
                let _ = events.send(false);
            }
            Ok(event) if !matches!(event.kind, EventKind::Access(_)) => {
                let _ = events.send(true);
            }
            Err(_) => {
                let _ = events.send(false);
            }
            _ => {}
        })?;
    watcher.watch(path, RecursiveMode::NonRecursive)?;
    Ok(watcher)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::examples::{finding, temporary_dirs};
    use crate::model::Filters;
    use ja_readability_core::finding::{Findings, Source, Status};
    use ja_readability_core::inbox::Item;

    #[test]
    fn publishing_an_item_reloads_the_findings_once() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = temporary_dirs(temp.path());
        let rx = start(dirs.clone()).unwrap();
        let initial = next_update(&rx, Duration::from_secs(5)).unwrap();
        assert!(!initial.polling);
        assert_eq!(initial.model.unwrap().counts().total, 0);
        let id = "2026-01-01-0001";
        Findings::new(&dirs)
            .save(&finding(
                id,
                Status::Draft,
                Source::ClaudeCode,
                "example-app",
                "parseDate を追加しました。",
            ))
            .unwrap();
        Inbox::new(&dirs)
            .put(&Item::new(id.into(), "2026-01-01T10:00:00+09:00".into()))
            .unwrap();
        let update = next_update(&rx, Duration::from_secs(5)).unwrap();
        assert!(update.received);
        assert_eq!(
            update
                .model
                .unwrap()
                .rows(&Filters::default())
                .next()
                .unwrap()
                .id,
            id
        );
        assert!(next_update(&rx, Duration::from_millis(500)).is_none());
    }

    #[test]
    fn unavailable_watch_falls_back_to_polling() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = temporary_dirs(temp.path());
        fs::create_dir_all(&dirs.data).unwrap();
        fs::write(dirs.inbox(), b"example").unwrap();
        let rx = start(dirs).unwrap();
        let update = next_update(&rx, Duration::from_secs(5)).unwrap();
        assert!(update.polling);
        assert!(update.inbox_failed);
    }

    fn next_update(rx: &Receiver<Update>, timeout: Duration) -> Option<Update> {
        let deadline = std::time::Instant::now() + timeout;
        loop {
            match rx.try_recv() {
                Ok(update) => return Some(update),
                Err(async_channel::TryRecvError::Empty) if std::time::Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => return None,
            }
        }
    }
}
