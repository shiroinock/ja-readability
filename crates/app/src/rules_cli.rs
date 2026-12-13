use std::io::{self, BufRead, BufReader, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Local};
use clap::Subcommand;
use ja_readability_core::dirs::Dirs;
use ja_readability_core::export::{self, Applied, ImportAction, MarkdownAction};
use ja_readability_core::rules::Rules;

#[derive(Subcommand)]
pub enum Command {
    /// 指定したファイルからルールの正本を作る。
    Init {
        #[arg(long, value_name = "FILE")]
        from: PathBuf,
        /// 既存の正本をバックアップして置き換える。
        #[arg(long)]
        force: bool,
    },
    /// ルールの正本と上限を検査する。
    Check,
    /// 差分を確認し、Claude Code の設定フォルダーにルールを書き出す。
    Export {
        #[arg(long, value_name = "DIR")]
        claude_dir: Option<PathBuf>,
        /// 差分を表示し、確認の入力を省く。
        #[arg(long)]
        yes: bool,
    },
}

pub fn run(command: Command, dirs: &Dirs) -> Result<()> {
    let input = io::stdin();
    let error = io::stderr();
    let interactive = input.is_terminal() && error.is_terminal();
    let mut output = io::stdout().lock();
    match command {
        Command::Init { from, force } => init(dirs, &from, force, Local::now(), &mut output),
        Command::Check => check(dirs, &mut output),
        Command::Export { claude_dir, yes } => {
            let default_dir = crate::claude_config_dir();
            let (dir, default_dir) = match claude_dir {
                Some(dir) => (dir, default_dir.ok()),
                None => {
                    let default_dir = default_dir?;
                    (default_dir.clone(), Some(default_dir))
                }
            };
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute());
            export_to(
                dirs,
                &dir,
                home.as_deref(),
                default_dir.as_deref(),
                yes,
                Terminal {
                    input: input.lock(),
                    output: &mut output,
                    error: error.lock(),
                    interactive,
                },
            )?;
            Ok(())
        }
    }
}

fn init(
    dirs: &Dirs,
    from: &Path,
    force: bool,
    now: DateTime<Local>,
    output: &mut impl Write,
) -> Result<()> {
    let backup = Rules::init(dirs, from, force, now)?;
    writeln!(output, "保存: {}", dirs.rules_file().display())?;
    if let Some(path) = backup {
        writeln!(output, "バックアップ: {}", path.display())?;
    }
    Ok(())
}

fn load(dirs: &Dirs) -> Result<Rules> {
    Rules::load(dirs)?
        .context("rules.json がありません。先に jr rules init --from <ファイル> を実行してください")
}

fn check(dirs: &Dirs, output: &mut impl Write) -> Result<()> {
    let rules = load(dirs)?;
    let usage = rules.validate()?;
    writeln!(
        output,
        "ルール {} / {} 件、Markdown {} / {} 文字",
        usage.rules, rules.budget.max_rules, usage.chars, rules.budget.max_chars
    )?;
    Ok(())
}

struct Terminal<R, W, E> {
    input: R,
    output: W,
    error: E,
    interactive: bool,
}

fn export_to(
    dirs: &Dirs,
    claude_dir: &Path,
    home: Option<&Path>,
    default_dir: Option<&Path>,
    yes: bool,
    mut terminal: Terminal<impl Read, impl Write, impl Write>,
) -> Result<Option<Applied>> {
    let rules = load(dirs)?;
    let plan = export::plan_with_default(&rules, claude_dir, dirs, home, default_dir)?;
    let markdown = match plan.markdown_action() {
        MarkdownAction::Create => "新規",
        MarkdownAction::Unchanged => "変わりなし",
        MarkdownAction::Replace => "置き換え",
        MarkdownAction::HandEdited => "手編集または控えなし",
    };
    let claude = match plan.import_action() {
        ImportAction::Ok => "変わりなし",
        ImportAction::Append => "末尾に読み込み行を追加",
        ImportAction::Conflict => "読み込み行の競合",
    };
    writeln!(
        terminal.output,
        "ja-readability.md: {markdown}\nCLAUDE.md: {claude}"
    )?;
    write!(terminal.output, "{}", plan.diff())?;
    terminal.output.flush()?;
    for warning in plan.warnings() {
        writeln!(terminal.error, "jr: 警告: {warning}")?;
    }
    plan.check()?;
    if !plan.has_writes() {
        return Ok(None);
    }
    if plan.markdown_action() == MarkdownAction::Unchanged
        && plan.import_action() == ImportAction::Ok
    {
        writeln!(
            terminal.output,
            "書き出しの控えまたは指摘の反映記録を更新します。"
        )?;
    }
    terminal.output.flush()?;
    if !yes && !approve(terminal.input, &mut terminal.error, terminal.interactive)? {
        writeln!(terminal.output, "書き出しを見送りました")?;
        return Ok(None);
    }
    let applied = export::apply(&plan, Local::now())?;
    for path in &applied.written {
        writeln!(terminal.output, "保存: {}", path.display())?;
    }
    for path in &applied.backups {
        writeln!(terminal.output, "バックアップ: {}", path.display())?;
    }
    for warning in &applied.warnings {
        if !plan.warnings().contains(warning) {
            writeln!(terminal.error, "jr: 警告: {warning}")?;
        }
    }
    Ok(Some(applied))
}

fn approve(input: impl Read, output: &mut impl Write, interactive: bool) -> Result<bool> {
    ensure!(
        interactive,
        "標準入力または標準エラーが端末ではありません。承認する場合は --yes を指定してください"
    );
    write!(output, "書き出しますか？ [y/N] ")?;
    output.flush()?;
    let mut answer = String::new();
    BufReader::new(input).read_line(&mut answer)?;
    Ok(answer.trim().eq_ignore_ascii_case("y") || answer.trim().eq_ignore_ascii_case("yes"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    fn source(directory: &Path) -> PathBuf {
        let path = directory.join("example-rules.json");
        std::fs::write(
            &path,
            br#"{
            "version": 1,
            "budget": {"maxRules": 10, "maxChars": 1000},
            "rules": [{
                "id": "R01", "title": "parseDate", "instead": "Name the expected date format.",
                "reason": "A caller can construct a valid input.",
                "bad": "Pass a date.", "good": "Pass a YYYY-MM-DD date.",
                "from": ["2026-01-01-0099"]
            }]
        }"#,
        )
        .unwrap();
        path
    }

    #[test]
    fn parses_the_rules_subcommands() {
        let parsed = crate::Cli::try_parse_from([
            "jr",
            "rules",
            "init",
            "--from",
            "example-rules.json",
            "--force",
        ])
        .unwrap();
        assert!(
            matches!(parsed.command, Some(crate::Command::Rules(Command::Init { from, force: true })) if from == Path::new("example-rules.json"))
        );
        let parsed = crate::Cli::try_parse_from(["jr", "rules", "check"]).unwrap();
        assert!(matches!(
            parsed.command,
            Some(crate::Command::Rules(Command::Check))
        ));
        let parsed = crate::Cli::try_parse_from([
            "jr",
            "rules",
            "export",
            "--claude-dir",
            "example-claude",
            "--yes",
        ])
        .unwrap();
        assert!(
            matches!(parsed.command, Some(crate::Command::Rules(Command::Export { claude_dir: Some(path), yes: true })) if path == Path::new("example-claude"))
        );
    }

    #[test]
    fn prompts_only_on_a_terminal_and_defaults_to_no() {
        for (answer, accepted) in [
            (&b"Y\n"[..], true),
            (&b"yes\n"[..], true),
            (&b"\n"[..], false),
            (&b""[..], false),
            (&b"n\n"[..], false),
        ] {
            let mut output = Vec::new();
            assert_eq!(approve(answer, &mut output, true).unwrap(), accepted);
            assert!(String::from_utf8(output).unwrap().contains("[y/N]"));
        }
        assert!(approve(&b"y\n"[..], &mut Vec::new(), false).is_err());
    }

    #[test]
    fn init_check_and_export_use_only_the_provided_folders() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = crate::examples::temporary_dirs(temp.path());
        let target = temp.path().join("example-claude");
        let mut output = Vec::new();
        let path = source(temp.path());
        init(&dirs, &path, false, Local::now(), &mut output).unwrap();
        assert!(init(&dirs, &path, false, Local::now(), &mut output).is_err());
        init(&dirs, &path, true, Local::now(), &mut output).unwrap();
        assert_eq!(std::fs::read_dir(dirs.backups()).unwrap().count(), 1);
        output.clear();
        check(&dirs, &mut output).unwrap();
        let stats = String::from_utf8(output.clone()).unwrap();
        assert_eq!(stats.lines().count(), 1);
        assert!(stats.contains("ルール 1 / 10 件、Markdown"));
        assert!(stats.contains("/ 1000 文字"));

        let run_export = |input, interactive, yes, output: &mut Vec<u8>, error: &mut Vec<u8>| {
            export_to(
                &dirs,
                &target,
                Some(temp.path()),
                Some(&target),
                yes,
                Terminal {
                    input,
                    output,
                    error,
                    interactive,
                },
            )
        };
        let mut stderr = Vec::new();
        output.clear();
        assert!(run_export(&b"y\n"[..], false, false, &mut output, &mut stderr).is_err());
        assert!(String::from_utf8_lossy(&output).contains("+# 日本語の書き方"));
        assert!(!target.exists());
        assert!(
            run_export(&b"n\n"[..], true, false, &mut output, &mut stderr)
                .unwrap()
                .is_none()
        );
        assert!(!target.exists());
        assert!(String::from_utf8_lossy(&stderr).contains("[y/N]"));
        assert!(!String::from_utf8_lossy(&output).contains("[y/N]"));
        output.clear();
        stderr.clear();
        assert!(
            run_export(&b""[..], false, true, &mut output, &mut stderr)
                .unwrap()
                .is_some()
        );
        assert!(target.join("ja-readability.md").is_file());
        assert!(!String::from_utf8_lossy(&stderr).contains("[y/N]"));
        assert_eq!(
            String::from_utf8_lossy(&stderr)
                .matches("2026-01-01-0099 に反映")
                .count(),
            1
        );
        output.clear();
        stderr.clear();
        assert!(
            run_export(&b""[..], false, false, &mut output, &mut stderr)
                .unwrap()
                .is_none()
        );
        assert!(String::from_utf8_lossy(&output).contains("変わりなし"));
        assert!(String::from_utf8_lossy(&stderr).contains("2026-01-01-0099 に反映"));
        assert!(!String::from_utf8_lossy(&stderr).contains("[y/N]"));

        std::fs::write(target.join("ja-readability.md"), "手で編集した例\n").unwrap();
        output.clear();
        let error = run_export(&b""[..], false, true, &mut output, &mut stderr)
            .unwrap_err()
            .to_string();
        assert!(error.contains("別の名前に移す"));
        assert!(String::from_utf8_lossy(&output).contains("-手で編集した例"));
        assert_eq!(
            std::fs::read_to_string(target.join("ja-readability.md")).unwrap(),
            "手で編集した例\n"
        );
    }
}
