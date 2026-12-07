//! 受け箱(設計書 3.4)。
//!
//! `jr send` は `inbox/<指摘の id>.json` を一時ファイルから rename で置く。画面のアプリはこの
//! フォルダを見て、置かれた物を開く。アプリが起きていなくても送れて、送った物は消えない。
//! 受け箱のファイルは「どの指摘を開くか」の知らせだけを持ち、指摘の中身は `findings/` にある。
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::dirs::Dirs;
use crate::fsutil::write_atomic;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Item {
    pub version: u32,
    pub finding_id: String,
    pub sent_at: String,
}

impl Item {
    pub fn new(finding_id: String, sent_at: String) -> Self {
        Self {
            version: 1,
            finding_id,
            sent_at,
        }
    }
}

pub struct Inbox {
    dir: PathBuf,
}

impl Inbox {
    pub fn new(dirs: &Dirs) -> Self {
        Self { dir: dirs.inbox() }
    }

    fn path_of(&self, finding_id: &str) -> Result<PathBuf> {
        ensure!(
            finding_id.bytes().all(|c| c.is_ascii_digit() || c == b'-') && !finding_id.is_empty(),
            "指摘の id の形が違う: {finding_id}"
        );
        Ok(self.dir.join(format!("{finding_id}.json")))
    }

    pub fn put(&self, item: &Item) -> Result<()> {
        let path = self.path_of(&item.finding_id)?;
        let mut bytes = serde_json::to_vec_pretty(item)?;
        bytes.push(b'\n');
        write_atomic(&path, &bytes)
    }

    /// 置かれた順(id の昇順)。
    pub fn list(&self) -> Result<Vec<Item>> {
        let entries = match fs::read_dir(&self.dir) {
            Ok(e) => e,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e).with_context(|| format!("{} を読めない", self.dir.display())),
        };
        let mut items = Vec::new();
        for entry in entries {
            let path = entry?.path();
            let is_item = path
                .file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(".json") && !n.starts_with('.'));
            if !is_item {
                continue;
            }
            // 壊れた 1 件で全体を止めない。警告にして飛ばす。
            match fs::read_to_string(&path)
                .map_err(anyhow::Error::from)
                .and_then(|t| Ok(serde_json::from_str::<Item>(&t)?))
            {
                Ok(item) => items.push(item),
                Err(e) => eprintln!("jr: 警告: {} を読めないので飛ばす: {e:#}", path.display()),
            }
        }
        items.sort_by(|a, b| a.finding_id.cmp(&b.finding_id));
        Ok(items)
    }

    /// アプリが開いたあとに、受け箱から外す。無ければ何もしない。
    pub fn remove(&self, finding_id: &str) -> Result<()> {
        match fs::remove_file(self.path_of(finding_id)?) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e).context("受け箱から外せない"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inbox(root: &std::path::Path) -> Inbox {
        Inbox {
            dir: root.join("inbox"),
        }
    }

    #[test]
    fn put_list_remove() {
        let tmp = tempfile::tempdir().unwrap();
        let inbox = inbox(tmp.path());
        assert!(inbox.list().unwrap().is_empty());
        inbox
            .put(&Item::new("2026-12-07-0002".into(), "t2".into()))
            .unwrap();
        inbox
            .put(&Item::new("2026-12-07-0001".into(), "t1".into()))
            .unwrap();
        let ids: Vec<_> = inbox
            .list()
            .unwrap()
            .into_iter()
            .map(|i| i.finding_id)
            .collect();
        assert_eq!(ids, ["2026-12-07-0001", "2026-12-07-0002"]);
        inbox.remove("2026-12-07-0001").unwrap();
        inbox.remove("2026-12-07-0001").unwrap();
        assert_eq!(inbox.list().unwrap().len(), 1);
    }

    #[test]
    fn temp_files_in_flight_are_not_listed() {
        let tmp = tempfile::tempdir().unwrap();
        let inbox = inbox(tmp.path());
        fs::create_dir_all(&inbox.dir).unwrap();
        fs::write(inbox.dir.join(".tmp-abc"), "{").unwrap();
        fs::write(inbox.dir.join(".tmp-abc.json"), "{").unwrap();
        assert!(inbox.list().unwrap().is_empty());
    }

    #[test]
    fn a_broken_item_is_skipped() {
        let tmp = tempfile::tempdir().unwrap();
        let inbox = inbox(tmp.path());
        inbox
            .put(&Item::new("2026-12-07-0001".into(), "t".into()))
            .unwrap();
        fs::write(inbox.dir.join("2026-12-07-0002.json"), "{").unwrap();
        assert_eq!(inbox.list().unwrap().len(), 1);
    }

    #[test]
    fn odd_ids_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let inbox = inbox(tmp.path());
        assert!(inbox.put(&Item::new("../x".into(), "t".into())).is_err());
        assert!(inbox.remove("a/b").is_err());
    }
}
