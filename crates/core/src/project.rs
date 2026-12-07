//! cwd から、指摘の `project.name` を決める。
//!
//! git のリポジトリ名を使う。Orca や `git worktree` の作業フォルダ(`.git` がファイルのもの)は、
//! 本体のリポジトリのフォルダ名にさかのぼる。git を起こさず、`.git` の中身を読むだけで決める。
use std::fs;
use std::path::{Path, PathBuf};

/// cwd から上へたどって、リポジトリのフォルダ名を返す。git の外なら cwd のフォルダ名。
pub fn name_of(cwd: &Path) -> String {
    repo_root(cwd)
        .or_else(|| Some(cwd.to_path_buf()))
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .map(|n| display_name(&n).to_string())
        .unwrap_or_else(|| "unknown".to_string())
}

fn repo_root(cwd: &Path) -> Option<PathBuf> {
    for dir in cwd.ancestors() {
        let dot_git = dir.join(".git");
        let Ok(meta) = fs::symlink_metadata(&dot_git) else {
            continue;
        };
        if meta.is_dir() {
            return Some(dir.to_path_buf());
        }
        // worktree: `.git` は「gitdir: <本体>/.git/worktrees/<名前>」と書いたファイル。
        let text = fs::read_to_string(&dot_git).ok()?;
        let gitdir = PathBuf::from(text.trim().strip_prefix("gitdir:")?.trim());
        let gitdir = if gitdir.is_absolute() {
            gitdir
        } else {
            dir.join(gitdir)
        };
        let common = match fs::read_to_string(gitdir.join("commondir")) {
            Ok(c) => {
                let c = PathBuf::from(c.trim());
                if c.is_absolute() { c } else { gitdir.join(c) }
            }
            Err(_) => return Some(dir.to_path_buf()),
        };
        // 本体の `.git` の親がリポジトリのフォルダ。ベアなら、そのフォルダ自身(`foo.git` の `.git` は外す)。
        let common = common.canonicalize().unwrap_or(common);
        return if common.file_name().is_some_and(|n| n == ".git") {
            common.parent().map(Path::to_path_buf)
        } else {
            Some(common)
        };
    }
    None
}

/// ベアのリポジトリ名の末尾 `.git` を外す(`name_of` の結果の整え)。
pub fn display_name(name: &str) -> &str {
    name.strip_suffix(".git")
        .filter(|n| !n.is_empty())
        .unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_repo_uses_its_folder_name() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("example-app");
        fs::create_dir_all(repo.join(".git")).unwrap();
        fs::create_dir_all(repo.join("src/deep")).unwrap();
        assert_eq!(name_of(&repo.join("src/deep")), "example-app");
    }

    #[test]
    fn worktree_resolves_to_the_main_repo() {
        let tmp = tempfile::tempdir().unwrap();
        let main = tmp.path().join("example-app");
        let wt_git = main.join(".git/worktrees/feature");
        fs::create_dir_all(&wt_git).unwrap();
        fs::write(wt_git.join("commondir"), "../..\n").unwrap();
        let wt = tmp.path().join("spaces/feature");
        fs::create_dir_all(&wt).unwrap();
        fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display())).unwrap();
        assert_eq!(name_of(&wt), "example-app");
    }

    #[test]
    fn outside_git_uses_the_folder_name() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("scratch");
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(name_of(&dir), "scratch");
    }

    #[test]
    fn display_name_drops_the_bare_suffix() {
        assert_eq!(display_name("example-app.git"), "example-app");
        assert_eq!(display_name("example-app"), "example-app");
        assert_eq!(display_name(".git"), ".git");
    }
}
