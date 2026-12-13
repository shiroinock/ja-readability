//! 書き込みの小道具。同じフォルダの一時ファイルに書いて、rename で置く。
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// `path` を、途中の状態を見せずに書き換える。
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    persist(path, bytes, true)
}

pub(crate) fn write_new_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    persist(path, bytes, false)
}

fn persist(path: &Path, bytes: &[u8], replace: bool) -> Result<()> {
    let dir = path.parent().context("書き先にフォルダが無い")?;
    fs::create_dir_all(dir).with_context(|| format!("{} を作れない", dir.display()))?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".tmp-")
        .tempfile_in(dir)
        .with_context(|| format!("{} に一時ファイルを作れない", dir.display()))?;
    tmp.write_all(bytes)?;
    if replace {
        match fs::metadata(path) {
            Ok(metadata) => tmp.as_file().set_permissions(metadata.permissions())?,
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("{} の権限を読めない", path.display()));
            }
        }
    }
    tmp.as_file().sync_all()?;
    let saved = if replace {
        tmp.persist(path)
    } else {
        tmp.persist_noclobber(path)
    };
    saved
        .map_err(|e| e.error)
        .with_context(|| format!("{} に置き換えられない", path.display()))?;
    Ok(())
}

pub(crate) fn backup(dir: &Path, name: &str, stamp: &str, bytes: &[u8]) -> Result<PathBuf> {
    for index in 0.. {
        let path = if index == 0 {
            dir.join(format!("{name}.{stamp}"))
        } else {
            dir.join(format!("{name}.{stamp}.{index}"))
        };
        match write_new_atomic(&path, bytes) {
            Ok(()) => return Ok(path),
            Err(error)
                if error
                    .downcast_ref::<std::io::Error>()
                    .is_some_and(|cause| cause.kind() == ErrorKind::AlreadyExists) => {}
            Err(error) => return Err(error),
        }
    }
    unreachable!("バックアップの連番が尽きた")
}

pub(crate) fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("{} を読めない", path.display())),
    }
}

/// 別のファイルを、同じ形で写す。
pub(crate) fn copy_atomic(from: &Path, to: &Path) -> Result<()> {
    let bytes = fs::read(from).with_context(|| format!("{} を読めない", from.display()))?;
    write_atomic(to, &bytes)
}
