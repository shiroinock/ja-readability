//! 書き込みの小道具。同じフォルダの一時ファイルに書いて、rename で置く。
use std::fs;
use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result};

/// `path` を、途中の状態を見せずに書き換える。
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let dir = path.parent().context("書き先にフォルダが無い")?;
    fs::create_dir_all(dir).with_context(|| format!("{} を作れない", dir.display()))?;
    let mut tmp = tempfile::Builder::new()
        .prefix(".tmp-")
        .tempfile_in(dir)
        .with_context(|| format!("{} に一時ファイルを作れない", dir.display()))?;
    tmp.write_all(bytes)?;
    tmp.as_file().sync_all()?;
    tmp.persist(path)
        .map_err(|e| e.error)
        .with_context(|| format!("{} に置き換えられない", path.display()))?;
    Ok(())
}

/// 別のファイルを、同じ形で写す。
pub(crate) fn copy_atomic(from: &Path, to: &Path) -> Result<()> {
    let bytes = fs::read(from).with_context(|| format!("{} を読めない", from.display()))?;
    write_atomic(to, &bytes)
}
