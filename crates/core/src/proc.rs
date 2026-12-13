//! hunk-review の `crates/core/src/proc.rs` から移した子プロセスの起動処理。
//!
//! シェルを通さず、掃除した PATH から実行ファイルを絶対パスで探す。
//! ログはコマンド名と終了コードだけを残す。

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::io::{Read, Seek, Write};
use std::os::unix::{fs::PermissionsExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process_group};

use crate::dirs::Dirs;

#[derive(Clone, Debug, Default)]
pub struct Env {
    pub remove: Vec<String>,
}

#[derive(Clone, Debug)]
pub struct Command {
    label: String,
    program: PathBuf,
    args: Vec<OsString>,
    cwd: Option<PathBuf>,
    env: Env,
    stdin: Option<Vec<u8>>,
}

impl Command {
    pub fn new(label: impl Into<String>, program: PathBuf) -> Self {
        Self {
            label: label.into(),
            program,
            args: Vec::new(),
            cwd: None,
            env: Env::default(),
            stdin: None,
        }
    }

    pub fn arg(mut self, arg: impl AsRef<OsStr>) -> Self {
        self.args.push(arg.as_ref().to_os_string());
        self
    }

    pub fn args(mut self, args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Self {
        self.args
            .extend(args.into_iter().map(|arg| arg.as_ref().to_os_string()));
        self
    }

    pub fn cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.cwd = Some(cwd.into());
        self
    }

    pub fn env(mut self, env: Env) -> Self {
        self.env = env;
        self
    }

    pub fn stdin(mut self, bytes: Vec<u8>) -> Self {
        self.stdin = Some(bytes);
        self
    }
}

/// 直し案の依頼 1 件に使う取っ手。取り消した取っ手は再利用しない。
#[derive(Clone, Debug, Default)]
pub struct CancelHandle(Arc<Mutex<CancelState>>);

#[derive(Debug, Default)]
struct CancelState {
    cancelled: bool,
    group: Option<Pid>,
}

impl CancelHandle {
    /// 実行中のグループに SIGTERM を送り、猶予のあと SIGKILL を送る。
    pub fn cancel(&self) {
        let mut state = self.0.lock().unwrap();
        state.cancelled = true;
        if let Some(group) = state.group.take() {
            stop_group(group);
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.lock().unwrap().cancelled
    }

    /// 依頼を持つ側で保持し、破棄したときにも子を止める。
    pub fn guard(&self) -> CancelGuard {
        CancelGuard(self.clone())
    }
}

#[must_use]
pub struct CancelGuard(CancelHandle);

impl Drop for CancelGuard {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

#[derive(Debug)]
pub(crate) enum RunError {
    Cancelled,
    Timeout,
    Spawn(std::io::Error),
    Io(std::io::Error),
}

impl From<std::io::Error> for RunError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

#[derive(Clone, Debug)]
pub struct Runner {
    path: Vec<PathBuf>,
    forbidden: Vec<PathBuf>,
    data: PathBuf,
    log: Option<PathBuf>,
}

impl Runner {
    pub fn new(dirs: &Dirs) -> std::io::Result<Self> {
        std::fs::create_dir_all(&dirs.data)?;
        std::fs::create_dir_all(&dirs.state)?;
        Ok(Self::with(
            std::env::var_os("PATH").as_deref(),
            std::slice::from_ref(&dirs.cache),
            dirs.data.clone(),
            Some(dirs.state.join("ja-readability.log")),
        ))
    }

    pub fn with(
        path: Option<&OsStr>,
        forbidden: &[PathBuf],
        data: PathBuf,
        log: Option<PathBuf>,
    ) -> Self {
        let forbidden: Vec<_> = forbidden.iter().map(|path| canonical(path)).collect();
        Self {
            path: clean_path(path, &forbidden),
            forbidden,
            data,
            log,
        }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data
    }

    pub fn resolve(&self, program: impl AsRef<OsStr>) -> std::io::Result<PathBuf> {
        let program = Path::new(program.as_ref());
        if program.components().count() != 1 || program.file_name() != Some(program.as_os_str()) {
            self.check_program(program)?;
            return Ok(program.to_path_buf());
        }
        self.path
            .iter()
            .map(|dir| dir.join(program))
            .find(|path| self.check_program(path).is_ok())
            .ok_or_else(|| {
                std::io::Error::new(std::io::ErrorKind::NotFound, "実行ファイルが PATH に無い")
            })
    }

    fn check_program(&self, path: &Path) -> std::io::Result<()> {
        use std::io::ErrorKind;

        if !path.is_absolute() {
            return Err(std::io::Error::new(
                ErrorKind::InvalidInput,
                "実行ファイルには絶対パスが必要",
            ));
        }
        if is_forbidden(path, &self.forbidden)
            || path
                .parent()
                .is_some_and(|parent| is_forbidden(parent, &self.forbidden))
        {
            return Err(std::io::Error::new(
                ErrorKind::PermissionDenied,
                "実行ファイルが除外先にある",
            ));
        }
        let metadata = std::fs::metadata(path)?;
        if !metadata.is_file() || metadata.permissions().mode() & 0o111 == 0 {
            return Err(std::io::Error::new(
                ErrorKind::PermissionDenied,
                "実行できるファイルではない",
            ));
        }
        Ok(())
    }

    pub(crate) fn run_output_timeout(
        &self,
        command: &Command,
        timeout: Duration,
        cancel: &CancelHandle,
    ) -> Result<Output, RunError> {
        self.check_program(&command.program)
            .map_err(RunError::Spawn)?;
        // ファイルで受け取り、パイプの空きを待たずに終了と時間切れを調べる。
        let mut stdout = tempfile::tempfile()?;
        let mut stderr = tempfile::tempfile()?;
        let stdin = if let Some(bytes) = &command.stdin {
            let mut file = tempfile::tempfile()?;
            file.write_all(bytes)?;
            file.rewind()?;
            Stdio::from(file)
        } else {
            Stdio::null()
        };
        let mut process = std::process::Command::new(&command.program);
        process
            .args(&command.args)
            .current_dir(command.cwd.as_deref().unwrap_or(&self.data))
            .env_clear()
            .envs(self.environment_from(std::env::vars_os(), &command.env))
            .process_group(0)
            .stdin(stdin)
            .stdout(stdout.try_clone()?)
            .stderr(stderr.try_clone()?);
        let mut child = ChildGuard::spawn(&mut process, cancel)?;
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if started.elapsed() < timeout => {
                    std::thread::sleep(
                        Duration::from_millis(20).min(timeout.saturating_sub(started.elapsed())),
                    );
                }
                Ok(None) => {
                    self.log(&command.label, None);
                    return Err(RunError::Timeout);
                }
                Err(error) => {
                    self.log(&command.label, None);
                    return Err(error);
                }
            }
        };
        self.log(&command.label, status.code());
        let read = |file: &mut std::fs::File| -> std::io::Result<Vec<u8>> {
            let mut bytes = Vec::new();
            file.rewind()?;
            file.read_to_end(&mut bytes)?;
            Ok(bytes)
        };
        Ok(Output {
            status,
            stdout: read(&mut stdout)?,
            stderr: read(&mut stderr)?,
        })
    }

    fn environment_from(
        &self,
        vars: impl Iterator<Item = (OsString, OsString)>,
        env: &Env,
    ) -> BTreeMap<OsString, OsString> {
        let mut out: BTreeMap<_, _> = vars
            .filter(|(name, _)| !env.remove.iter().any(|remove| name == OsStr::new(remove)))
            .collect();
        // 空の PATH は作業フォルダを指すため、候補が無いときも絶対パスを渡す。
        let path = std::env::join_paths(&self.path).unwrap_or_default();
        let path = if path.is_empty() {
            "/dev/null".into()
        } else {
            path
        };
        out.insert("PATH".into(), path);
        out
    }

    fn log(&self, label: &str, code: Option<i32>) {
        let Some(path) = &self.log else { return };
        let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        else {
            return;
        };
        let code = code.map_or_else(|| "signal".to_string(), |code| code.to_string());
        let _ = writeln!(file, "{} {code}", label.replace(['\r', '\n'], " "));
    }
}

struct ChildGuard<'a> {
    child: Child,
    cancel: &'a CancelHandle,
    reaped: bool,
}

impl<'a> ChildGuard<'a> {
    fn spawn(
        process: &mut std::process::Command,
        cancel: &'a CancelHandle,
    ) -> Result<Self, RunError> {
        let mut state = cancel.0.lock().unwrap();
        if state.cancelled {
            return Err(RunError::Cancelled);
        }
        if state.group.is_some() {
            return Err(std::io::Error::other("同じ取っ手で子プロセスを実行中").into());
        }
        let child = process.spawn().map_err(RunError::Spawn)?;
        state.group = Some(Pid::from_child(&child));
        Ok(Self {
            child,
            cancel,
            reaped: false,
        })
    }

    fn try_wait(&mut self) -> Result<Option<std::process::ExitStatus>, RunError> {
        // 終了の回収とグループ番号の解除を一緒に行い、再利用された番号へ送らない。
        let mut state = self.cancel.0.lock().unwrap();
        if state.cancelled {
            return Err(RunError::Cancelled);
        }
        let status = self.child.try_wait()?;
        if status.is_some() {
            self.reaped = true;
            state.group = None;
        }
        Ok(status)
    }
}

impl Drop for ChildGuard<'_> {
    fn drop(&mut self) {
        if self.reaped {
            return;
        }
        let mut state = self.cancel.0.lock().unwrap();
        if let Some(group) = state.group.take() {
            stop_group(group);
        }
        let _ = self.child.wait();
    }
}

fn stop_group(group: Pid) {
    if kill_process_group(group, Signal::TERM).is_ok() {
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = kill_process_group(group, Signal::KILL);
}

/// `forbidden` の各要素には正規化済みの絶対パスを渡す。
pub fn clean_path(path: Option<&OsStr>, forbidden: &[PathBuf]) -> Vec<PathBuf> {
    let Some(path) = path else { return Vec::new() };
    let mut out = Vec::new();
    for entry in std::env::split_paths(path) {
        if entry.is_absolute() && !is_forbidden(&entry, forbidden) && !out.contains(&entry) {
            out.push(entry);
        }
    }
    out
}

fn is_forbidden(path: &Path, forbidden: &[PathBuf]) -> bool {
    let real = canonical(path);
    forbidden
        .iter()
        .any(|dir| path.starts_with(dir) || real.starts_with(dir))
}

fn canonical(path: &Path) -> PathBuf {
    if let Ok(real) = path.canonicalize() {
        return real;
    }
    let mut rest = Vec::new();
    let mut current = path;
    while let Some(parent) = current.parent() {
        if let Some(name) = current.file_name() {
            rest.push(name);
        }
        if let Ok(mut real) = parent.canonicalize() {
            real.extend(rest.into_iter().rev());
            return real;
        }
        current = parent;
    }
    path.to_path_buf()
}

/// エラーの文に含まれる GitHub と Anthropic のトークンを伏せる。
pub fn redact(text: &str) -> String {
    const PREFIXES: [&str; 7] = [
        "github_pat_",
        "ghp_",
        "gho_",
        "ghu_",
        "ghs_",
        "ghr_",
        "sk-ant-",
    ];
    let word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < bytes.len() {
        let at_start = i == 0 || !word(bytes[i - 1]);
        let prefix = at_start
            .then(|| PREFIXES.iter().find(|p| text[i..].starts_with(**p)))
            .flatten();
        if let Some(prefix) = prefix {
            let start = i + prefix.len();
            let mut end = start;
            while end < bytes.len()
                && (word(bytes[end]) || (*prefix == "sk-ant-" && bytes[end] == b'-'))
            {
                end += 1;
            }
            if end > start {
                out.push_str(prefix);
                out.push('…');
                i = end;
                continue;
            }
        }
        let character = text[i..].chars().next().unwrap();
        out.push(character);
        i += character.len_utf8();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_masked() {
        assert_eq!(
            redact("架空のキー ghp_example123 github_pat_11AA_x sk-ant-api03-example"),
            "架空のキー ghp_… github_pat_… sk-ant-…"
        );
        assert_eq!(redact("ghs_"), "ghs_");
        assert_eq!(
            redact("xghp_example 日本語 gho_Z9"),
            "xghp_example 日本語 gho_…"
        );
    }

    #[test]
    fn path_keeps_only_unique_absolute_entries_outside_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("cache");
        let inside = cache.join("example-app/bin");
        std::fs::create_dir_all(&inside).unwrap();
        let path = std::env::join_paths([
            Path::new("/usr/bin"),
            Path::new("relative/bin"),
            Path::new(""),
            &inside,
            Path::new("/usr/bin"),
            Path::new("/bin"),
        ])
        .unwrap();
        assert_eq!(
            clean_path(Some(&path), &[canonical(&cache)]),
            [PathBuf::from("/usr/bin"), PathBuf::from("/bin")]
        );
    }

    #[test]
    fn programs_are_absolute_and_never_from_cache() {
        let tmp = tempfile::tempdir().unwrap();
        let cache = tmp.path().join("cache");
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::create_dir_all(&bin).unwrap();
        let excluded = cache.join("example-tool");
        let allowed = bin.join("allowed-tool");
        for path in [&excluded, &allowed] {
            std::fs::write(path, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::os::unix::fs::symlink(&excluded, bin.join("example-tool")).unwrap();
        let path = std::env::join_paths([&bin]).unwrap();
        let runner = Runner::with(Some(&path), &[cache], tmp.path().into(), None);
        assert_eq!(runner.resolve("allowed-tool").unwrap(), allowed);
        assert!(runner.resolve("example-tool").is_err());
        assert!(runner.resolve(excluded).is_err());
        assert!(runner.resolve("bin/allowed-tool").is_err());
    }

    #[test]
    fn environment_removes_requested_keys_and_replaces_path() {
        let runner = Runner::with(Some(OsStr::new("/usr/bin")), &[], PathBuf::from("/"), None);
        let vars = [
            ("CLAUDECODE", "1"),
            ("PATH", "."),
            ("EXAMPLE_APP", "parseDate"),
        ]
        .into_iter()
        .map(|(key, value)| (key.into(), value.into()));
        let env = runner.environment_from(
            vars,
            &Env {
                remove: vec!["CLAUDECODE".into()],
            },
        );
        assert!(!env.contains_key(OsStr::new("CLAUDECODE")));
        assert_eq!(env[OsStr::new("PATH")], "/usr/bin");
        assert_eq!(env[OsStr::new("EXAMPLE_APP")], "parseDate");
    }
}
