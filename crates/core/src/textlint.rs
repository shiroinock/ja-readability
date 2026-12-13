//! 一時フォルダーで textlint の設定と入力を隔離する。
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;

use anyhow::{Context as _, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::check::{Context, Hit, Outcome};
use crate::proc::{CancelHandle, Command, RunError, redact};

// Nix で同梱するプリセットの既定の検査を個別に無効にする。
const TECHNICAL_RULES: &[&str] = &[
    "arabic-kanji-numbers",
    "ja-no-abusage",
    "ja-no-mixed-period",
    "ja-no-redundant-expression",
    "ja-no-successive-word",
    "ja-no-weak-phrase",
    "ja-unnatural-alphabet",
    "max-comma",
    "max-kanji-continuous-len",
    "max-ten",
    "no-double-negative-ja",
    "no-doubled-conjunction",
    "no-doubled-conjunctive-particle-ga",
    "no-doubled-joshi",
    "no-dropping-the-ra",
    "no-exclamation-question-mark",
    "no-hankaku-kana",
    "no-invalid-control-character",
    "no-mix-dearu-desumasu",
    "no-nfd",
    "no-unmatched-pair",
    "no-zero-width-spaces",
    "sentence-length",
];

pub(crate) fn run(
    rule: &str,
    options: &Map<String, Value>,
    text: &str,
    ctx: &Context<'_>,
) -> Outcome {
    let program = ctx.textlint.unwrap_or_else(|| OsStr::new("textlint"));
    let program = match ctx.runner.resolve(program) {
        Ok(program) => program,
        Err(error) if error.kind() == ErrorKind::NotFound => {
            return Outcome::Skipped("textlint が見つかりません".into());
        }
        Err(error) => return Outcome::Skipped(format!("textlint を実行できません: {error}")),
    };
    let result = (|| -> Result<Vec<Hit>> {
        let config = configuration(rule, options)?;
        let temp = tempfile::tempdir()?;
        let path = temp.path().join(".textlintrc.json");
        fs::write(&path, serde_json::to_vec(&config)?)?;
        let command = Command::new("textlint", program)
            .cwd(temp.path())
            .args([
                OsStr::new("--format"),
                OsStr::new("json"),
                OsStr::new("--config"),
                path.as_os_str(),
            ])
            .args(["--stdin", "--stdin-filename", "x.md"])
            .stdin(text.as_bytes().to_vec());
        let output =
            match ctx
                .runner
                .run_output_timeout(&command, ctx.timeout, &CancelHandle::default())
            {
                Ok(output) => output,
                Err(RunError::Timeout) => bail!("textlint の実行が時間切れになりました"),
                Err(RunError::Cancelled) => bail!("textlint の実行が中止されました"),
                Err(RunError::Io(error)) => return Err(error.into()),
            };
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail = stderr.lines().rev().take(3).collect::<Vec<_>>();
        let diagnostics = redact(&tail.into_iter().rev().collect::<Vec<_>>().join("\n"));
        let result = (|| {
            ensure!(
                matches!(output.status.code(), Some(0 | 1)),
                "終了状態 {}",
                output.status
            );
            let hits = parse_hits(rule, text, &output.stdout)?;
            ensure!(
                output.status.success() || !hits.is_empty(),
                "終了状態 {} で検査結果がありません",
                output.status
            );
            Ok(hits)
        })();
        if diagnostics.is_empty() {
            result
        } else {
            result.context(diagnostics)
        }
    })();
    match result {
        Ok(hits) => Outcome::Hits(hits),
        Err(error) => Outcome::Skipped(format!("textlint が失敗しました: {error:#}")),
    }
}

fn configuration(rule: &str, options: &Map<String, Value>) -> Result<Value> {
    if let Some(name) = rule
        .strip_prefix("ja-technical-writing/")
        .or_else(|| rule.strip_prefix("preset-ja-technical-writing/"))
    {
        ensure!(
            TECHNICAL_RULES.contains(&name),
            "プリセットにルール {name} がありません"
        );
        let mut rules: Map<_, _> = TECHNICAL_RULES
            .iter()
            .map(|rule| ((*rule).into(), Value::Bool(false)))
            .collect();
        rules.insert(name.into(), Value::Object(options.clone()));
        return Ok(json!({"rules":{"preset-ja-technical-writing":rules}}));
    }
    let valid_name = |name: &str| {
        !name.is_empty()
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    };
    let valid = if let Some(scoped) = rule.strip_prefix('@') {
        scoped
            .split_once('/')
            .is_some_and(|(scope, name)| valid_name(scope) && valid_name(name))
    } else {
        valid_name(rule)
    };
    ensure!(valid, "textlint のルール名を読めません");
    Ok(json!({"rules":{(rule):options}}))
}

#[derive(Deserialize)]
struct FileResult {
    messages: Vec<Message>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Message {
    line: Option<usize>,
    column: Option<usize>,
    message: String,
    rule_id: Option<String>,
    #[serde(default)]
    fatal: bool,
}

fn parse_hits(rule: &str, text: &str, output: &[u8]) -> Result<Vec<Hit>> {
    let files: Vec<FileResult> =
        serde_json::from_slice(output).context("textlint の JSON を読めません")?;
    ensure!(files.len() == 1, "本文 1 件分の検査結果がありません");
    let mut starts = vec![0];
    starts.extend(text.match_indices('\n').map(|(offset, _)| offset + 1));
    let mut hits = Vec::new();
    for message in files.into_iter().flat_map(|file| file.messages) {
        let id = message
            .rule_id
            .as_deref()
            .filter(|_| !message.fatal)
            .with_context(|| redact(&message.message))?;
        if rule.trim_start_matches("preset-") != id.trim_start_matches("preset-")
            && rule != id.strip_prefix("textlint-rule-").unwrap_or(id)
        {
            continue;
        }
        let line = message
            .line
            .and_then(|line| line.checked_sub(1))
            .context("textlint の行番号が不正です")?;
        let column = message
            .column
            .and_then(|column| column.checked_sub(1))
            .context("textlint の列番号が不正です")?;
        let start = *starts
            .get(line)
            .context("textlint の行が本文の範囲外です")?;
        let end = starts
            .get(line + 1)
            .copied()
            .map_or(text.len(), |end| end - 1);
        let line = text[start..end]
            .strip_suffix('\r')
            .unwrap_or(&text[start..end]);
        let (offset, width) =
            column_span(line, column).context("textlint の列が本文の範囲外です")?;
        hits.push(Hit {
            start: start + offset,
            end: start + offset + width,
            message: message.message,
        });
    }
    Ok(hits)
}

// JavaScript の列番号は UTF-16。Hit には UTF-8 の文字境界を入れる。
fn column_span(line: &str, column: usize) -> Option<(usize, usize)> {
    let mut units = 0;
    for (offset, ch) in line.char_indices() {
        units += ch.len_utf16();
        if column < units {
            return Some((offset, ch.len_utf8()));
        }
    }
    (column == units).then_some((line.len(), 0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Duration;

    use crate::check::TEXTLINT_TIMEOUT;
    use crate::config::ChecksConfig;
    use crate::proc::Runner;

    fn fake(body: &str, text: &str, timeout: Duration) -> Outcome {
        let temp = tempfile::tempdir().unwrap();
        let bin = temp.path().join("example-textlint");
        fs::write(&bin, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        let runner = Runner::with(None, &[], temp.path().to_owned(), None);
        let ctx = Context {
            config: &ChecksConfig::default(),
            runner: &runner,
            textlint: Some(bin.as_os_str()),
            timeout,
        };
        run(
            "ja-technical-writing/sentence-length",
            &Map::from_iter([("max".into(), json!(3))]),
            text,
            &ctx,
        )
    }

    #[test]
    fn uses_only_the_selected_rule_and_maps_the_js_offset_to_bytes() {
        let result = fake(
            r#"
        test "$1 $2 $3" = '--format json --config' || exit 2
        test "$5 $6 $7" = '--stdin --stdin-filename x.md' || exit 2
        IFS= read -r config < "$4" || test -n "$config" || exit 2
        case "$config" in *'"sentence-length":{"max":3}'*) ;; *) exit 2 ;; esac
        case "$config" in *'"no-doubled-joshi":false'*) ;; *) exit 2 ;; esac
        IFS= read -r line
        test "$line" = '日付' || exit 2
        printf '%s\n' '[{"messages":[{"line":2,"column":4,"message":"例の指摘","ruleId":"preset-ja-technical-writing/sentence-length"}]}]'
        exit 1
        "#,
            "日付\n😀値形式\n",
            TEXTLINT_TIMEOUT,
        );
        assert_eq!(
            result,
            Outcome::Hits(vec![Hit {
                start: 14,
                end: 17,
                message: "例の指摘".into()
            }])
        );
    }

    #[test]
    fn reports_failure_stderr_missing_program_and_timeouts_as_skipped() {
        let result = fake(
            "printf '%s\\n' 古い 例1 例2 例3 >&2; exit 2",
            "例",
            TEXTLINT_TIMEOUT,
        );
        let Outcome::Skipped(reason) = result else {
            panic!("失敗ではありません")
        };
        assert!(reason.contains("例1\n例2\n例3"));
        assert!(!reason.contains("古い"));
        assert!(
            matches!(fake("printf '%s' '壊れた JSON'", "例", TEXTLINT_TIMEOUT), Outcome::Skipped(reason) if reason.contains("JSON"))
        );
        assert!(
            matches!(fake("while :; do :; done", "例", Duration::from_millis(30)), Outcome::Skipped(reason) if reason.contains("時間切れ"))
        );
        let temp = tempfile::tempdir().unwrap();
        let runner = Runner::with(None, &[], temp.path().to_owned(), None);
        let ctx = Context {
            config: &ChecksConfig::default(),
            runner: &runner,
            textlint: None,
            timeout: TEXTLINT_TIMEOUT,
        };
        assert_eq!(
            run("prh", &Map::new(), "例", &ctx),
            Outcome::Skipped("textlint が見つかりません".into())
        );
    }

    #[test]
    #[ignore = "JR_TEXTLINT_REAL=1 と実際の textlint が要る"]
    fn real_textlint_checks_a_fictional_example() {
        assert_eq!(std::env::var("JR_TEXTLINT_REAL").as_deref(), Ok("1"));
        let temp = tempfile::tempdir().unwrap();
        let path = std::env::var_os("PATH");
        let program = std::env::var_os("JR_TEXTLINT");
        let runner = Runner::with(path.as_deref(), &[], temp.path().to_owned(), None);
        let ctx = Context {
            config: &ChecksConfig::default(),
            runner: &runner,
            textlint: program.as_deref(),
            timeout: TEXTLINT_TIMEOUT,
        };
        let options = Map::from_iter([("max".into(), json!(10))]);
        let bad = run(
            "ja-technical-writing/sentence-length",
            &options,
            "端末に日付を入力すると予定を表示します。",
            &ctx,
        );
        assert!(
            matches!(bad, Outcome::Hits(ref hits) if !hits.is_empty()),
            "{bad:?}"
        );
        assert_eq!(
            run(
                "ja-technical-writing/sentence-length",
                &options,
                "日付を入れます。",
                &ctx
            ),
            Outcome::Hits(vec![])
        );
    }
}
