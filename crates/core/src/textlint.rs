//! 一時フォルダーで textlint の設定と入力を隔離する。
use std::ffi::OsStr;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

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
            return Outcome::Unavailable("textlint が見つかりません".into());
        }
        Err(error) => return Outcome::Unavailable(format!("textlint を実行できません: {error}")),
    };
    let result = (|| -> Result<Outcome> {
        let config = configuration(rule, options, ctx.rules_dir)?;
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
        let fallback = CancelHandle::default();
        let output = match ctx.runner.run_output_timeout(
            &command,
            ctx.timeout,
            ctx.cancel.unwrap_or(&fallback),
        ) {
            Ok(output) => output,
            Err(RunError::Timeout) => bail!("textlint の実行が時間切れになりました"),
            Err(RunError::Cancelled) => bail!("textlint の実行が中止されました"),
            Err(RunError::Spawn(error)) => {
                return Ok(Outcome::Unavailable(format!(
                    "textlint を起動できません: {error}"
                )));
            }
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
            parse_hits(rule, text, &output.stdout).map(Outcome::Hits)
        })();
        if diagnostics.is_empty() {
            result
        } else {
            result.context(diagnostics)
        }
    })();
    match result {
        Ok(outcome) => outcome,
        Err(error) => Outcome::Skipped(format!("textlint が失敗しました: {error:#}")),
    }
}

fn configuration(rule: &str, options: &Map<String, Value>, rules_dir: &Path) -> Result<Value> {
    let mut options = Value::Object(options.clone());
    resolve_option_paths(&mut options, rules_dir);
    let normalized = normalize_rule_id(rule);
    if let Some(name) = normalized
        .strip_prefix("ja-technical-writing/")
        .or_else(|| normalized.strip_prefix("preset-ja-technical-writing/"))
    {
        ensure!(
            TECHNICAL_RULES.contains(&name),
            "プリセットにルール {name} がありません"
        );
        let mut rules: Map<_, _> = TECHNICAL_RULES
            .iter()
            .map(|rule| ((*rule).into(), Value::Bool(false)))
            .collect();
        rules.insert(name.into(), options);
        return Ok(json!({"rules":{"preset-ja-technical-writing":rules}}));
    }
    if matches!(
        normalized.as_str(),
        "ja-technical-writing" | "preset-ja-technical-writing"
    ) {
        return Ok(json!({"rules":{"preset-ja-technical-writing":options}}));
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

fn resolve_option_paths(value: &mut Value, rules_dir: &Path) {
    fn resolve(value: &mut Value, rules_dir: &Path) {
        if let Value::String(path) = value
            && !path.is_empty()
            && !path.contains("://")
            && !path.contains(['*', '?', '[', '{', '!'])
            && Path::new(path).is_relative()
        {
            *path = rules_dir.join(path.as_str()).to_string_lossy().into_owned();
        }
    }
    match value {
        Value::Object(fields) => {
            for (key, value) in fields {
                if matches!(key.as_str(), "path" | "paths")
                    || key.ends_with("Path")
                    || key.ends_with("Paths")
                    || key.ends_with("_path")
                    || key.ends_with("_paths")
                {
                    if let Value::Array(paths) = value {
                        if paths.iter().all(Value::is_string) {
                            for path in paths {
                                resolve(path, rules_dir);
                            }
                        }
                    } else {
                        resolve(value, rules_dir);
                    }
                }
                resolve_option_paths(value, rules_dir);
            }
        }
        Value::Array(values) => {
            for value in values {
                resolve_option_paths(value, rules_dir);
            }
        }
        _ => {}
    }
}

fn normalize_rule_id(id: &str) -> String {
    id.split('/')
        .filter(|part| !part.starts_with('@'))
        .map(|part| part.strip_prefix("textlint-rule-").unwrap_or(part))
        .collect::<Vec<_>>()
        .join("/")
}

fn matches_rule(rule: &str, id: &str) -> bool {
    if rule == id {
        return true;
    }
    if rule.contains('/') {
        let rule = rule.strip_prefix("preset-").unwrap_or(rule);
        let id = id.strip_prefix("preset-").unwrap_or(id);
        return rule == id;
    }
    if rule.starts_with("preset-") || rule == "ja-technical-writing" {
        let rule = rule.strip_prefix("preset-").unwrap_or(rule);
        return id
            .split_once('/')
            .is_some_and(|(preset, _)| preset.strip_prefix("preset-").unwrap_or(preset) == rule);
    }
    false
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
    let rule = normalize_rule_id(rule);
    for message in files.into_iter().flat_map(|file| file.messages) {
        let id = message
            .rule_id
            .as_deref()
            .filter(|_| !message.fatal)
            .with_context(|| redact(&message.message))?;
        if !matches_rule(&rule, &normalize_rule_id(id)) {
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
            rules_dir: temp.path(),
            cancel: None,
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
            rules_dir: temp.path(),
            cancel: None,
            textlint: None,
            timeout: TEXTLINT_TIMEOUT,
        };
        assert_eq!(
            run("prh", &Map::new(), "例", &ctx),
            Outcome::Unavailable("textlint が見つかりません".into())
        );
        let bin = temp.path().join("broken-textlint");
        fs::write(&bin, "#!/example-missing-interpreter\n").unwrap();
        fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
        let ctx = Context {
            textlint: Some(bin.as_os_str()),
            ..ctx
        };
        assert!(
            matches!(run("prh", &Map::new(), "例", &ctx), Outcome::Unavailable(reason) if reason.contains("起動"))
        );
    }

    #[test]
    fn matches_scoped_packages_and_preset_members_and_keeps_other_rules_out() {
        let output = json!([{"messages":[
            {"ruleId":"@example/textlint-rule-sample","line":1,"column":1,"message":"単独"},
            {"ruleId":"@example/textlint-rule-preset-sample/textlint-rule-part","line":1,"column":1,"message":"内訳"},
            {"ruleId":"preset-sample-other/part","line":1,"column":1,"message":"別"}
        ]}]);
        let output = serde_json::to_vec(&output).unwrap();
        for (selector, expected) in [
            ("sample", "単独"),
            ("@example/textlint-rule-sample", "単独"),
            ("@example/textlint-rule-preset-sample", "内訳"),
            ("preset-sample/part", "内訳"),
        ] {
            let hits = parse_hits(selector, "例", &output).unwrap();
            assert_eq!(hits.len(), 1, "{selector}");
            assert_eq!(hits[0].message, expected);
        }
        assert_eq!(
            fake(
                r#"printf '%s' '[{"messages":[{"ruleId":"preset-ja-technical-writing/max-ten","message":"別の検査"}]}]'; exit 1"#,
                "例",
                TEXTLINT_TIMEOUT
            ),
            Outcome::Hits(vec![])
        );
    }

    #[test]
    fn resolves_paths_against_the_rules_directory_and_preserves_globs() {
        let temp = tempfile::tempdir().unwrap();
        let rules_dir = temp.path().join("rules");
        let absolute = temp.path().join("shared.yml");
        let options = Map::from_iter([
            (
                "rulePaths".into(),
                json!([
                    "example.yml",
                    absolute,
                    "*.yml",
                    "file?.yml",
                    "[ab].yml",
                    "{a,b}.yml",
                    "!hidden.yml"
                ]),
            ),
            ("mixedPaths".into(), json!(["other.yml", false])),
            ("singlePath".into(), json!("single.yml")),
            ("example".into(), json!("そのまま")),
        ]);
        let config = configuration("prh", &options, &rules_dir).unwrap();
        assert_eq!(
            config["rules"]["prh"]["rulePaths"],
            json!([
                rules_dir.join("example.yml"),
                absolute,
                "*.yml",
                "file?.yml",
                "[ab].yml",
                "{a,b}.yml",
                "!hidden.yml"
            ])
        );
        assert_eq!(config["rules"]["prh"]["example"], "そのまま");
        assert_eq!(
            config["rules"]["prh"]["mixedPaths"],
            json!(["other.yml", false])
        );
        assert_eq!(
            config["rules"]["prh"]["singlePath"],
            json!(rules_dir.join("single.yml"))
        );
    }

    #[test]
    fn configures_a_normalized_preset_member() {
        let temp = tempfile::tempdir().unwrap();
        let options = Map::from_iter([("max".into(), json!(2))]);
        let config = configuration(
            "textlint-rule-preset-ja-technical-writing/max-ten",
            &options,
            temp.path(),
        )
        .unwrap();
        let preset = &config["rules"]["preset-ja-technical-writing"];
        assert_eq!(preset["max-ten"], json!({"max":2}));
        assert_eq!(preset["sentence-length"], false);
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
            rules_dir: temp.path(),
            cancel: None,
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
