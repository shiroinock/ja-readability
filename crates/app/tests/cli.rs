//! `jr` の実行ファイルを、本物のプロセスとして流す試験。
//!
//! 置き場は XDG の環境変数で一時フォルダに向け、`HOME` も一時フォルダにする(手元の
//! `~/.claude` や `~/.local/share` には触らない)。ネットワークには出ない。会話の写しはすべて作り物。
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::{Value, json};

struct Env {
    root: tempfile::TempDir,
}

impl Env {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
        }
    }

    fn path(&self, rel: &str) -> PathBuf {
        self.root.path().join(rel)
    }

    fn jr(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_jr"));
        c.env_clear()
            .env("HOME", self.path("home"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_CACHE_HOME", self.path("cache"));
        c
    }

    fn run_with_stdin(&self, mut cmd: Command, stdin: &str) -> Output {
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    /// 作り物の会話。応答は 2 つ(古い・新しい)。
    fn write_transcript(&self, session: &str, dir: &Path) -> PathBuf {
        let path = self.path(&format!(
            "home/.claude/projects/-work-example-app/{session}.jsonl"
        ));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let rec = |ty: &str, uuid: &str, content: Value| {
            json!({"type":ty,"uuid":uuid,"sessionId":session,"cwd":dir,"gitBranch":"main","version":"2.0.0",
                   "message":{"role":ty,"model":"claude-example","content":content}})
        };
        let lines = [
            rec("user", "u1", json!("parseDate を直して")),
            rec(
                "assistant",
                "a1",
                json!([{"type":"text","text":"古い応答です。"}]),
            ),
            rec("user", "u2", json!("もう一つ")),
            rec(
                "assistant",
                "a2",
                json!([{"type":"text","text":"それを直したので、上記の問題は解消されました。"}]),
            ),
        ];
        let body: String = lines.iter().map(|l| format!("{l}\n")).collect();
        fs::write(&path, body).unwrap();
        path
    }
}

fn stdout(o: &Output) -> String {
    String::from_utf8(o.stdout.clone()).unwrap()
}

#[test]
fn rules_test_outputs_json_and_exits_only_for_failed_examples() {
    let env = Env::new();
    let path = env.path("example-rules.json");
    let mut rule = json!({
        "id":"R01","title":"日付の形式","instead":"日付の形式を書く。",
        "reason":"読み手が入力例を作れる。","bad":"parseDate を呼ぶ。","good":"日付を入力する。",
        "check":{"kind":"builtin","name":"english-outside-code"}
    });
    for (good, expected) in [("日付を入力する。", 0), ("example".into(), 1)] {
        rule["good"] = json!(good);
        let mut llm = rule.clone();
        llm["id"] = json!("R02");
        llm["check"] = json!({"kind":"llm"});
        llm["good"] = json!("例を示す。");
        let mut unavailable = llm.clone();
        unavailable["id"] = json!("R03");
        unavailable["check"] = json!({"kind":"textlint","rule":"prh"});
        fs::write(&path, json!({"version":1,"budget":{"maxRules":10,"maxChars":2000},"rules":[rule,llm,unavailable]}).to_string()).unwrap();
        assert!(
            env.jr()
                .args(["rules", "init", "--force", "--from"])
                .arg(&path)
                .output()
                .unwrap()
                .status
                .success()
        );
        let output = env
            .jr()
            .args(["rules", "test", "--format", "json"])
            .output()
            .unwrap();
        assert_eq!(output.status.code(), Some(expected), "{output:?}");
        let result: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(result["skippedFindingExamples"], 0);
        assert_eq!(result["rules"][1]["status"], "unavailable");
        assert_eq!(result["rules"][2]["status"], "unavailable");
        assert_eq!(
            result["failures"].as_array().unwrap().len(),
            expected as usize
        );
        if expected == 1 {
            assert_eq!(result["failures"][0]["hits"][0]["end"], 7);
            let text = env.jr().args(["rules", "test"]).output().unwrap();
            assert!(stdout(&text).contains("LLM の判定を流していません"));
            assert!(stdout(&text).contains("検査できず"));
            assert!(stdout(&text).contains("試験から外した指摘の例 0 件"));
            assert!(stdout(&text).contains("0..7 バイト"));
        }
    }
}

#[test]
fn rules_test_resolves_the_dictionary_the_same_way_from_different_directories() {
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new();
    let source = env.path("example-rules.json");
    fs::write(&source, json!({
        "version":1, "budget":{"maxRules":10,"maxChars":2000}, "rules":[{
            "id":"R01","title":"日付の表記","instead":"表記をそろえる。","reason":"日付を読みやすくする。",
            "bad":"日附を入力する。","good":"日付を入力する。",
            "check":{"kind":"textlint","rule":"prh","options":{"rulePaths":["example.yml"]}}
        }]
    }).to_string()).unwrap();
    assert!(
        env.jr()
            .args(["rules", "init", "--from"])
            .arg(source)
            .output()
            .unwrap()
            .status
            .success()
    );
    let dictionary = env.path("data/ja-readability/rules/example.yml");
    fs::write(&dictionary, "例の辞書\n").unwrap();
    let bin = env.path("example-textlint");
    fs::write(&bin, r#"#!/bin/sh
IFS= read -r config < "$4" || test -n "$config" || exit 2
case "$config" in *'"rulePaths":["'"$EXAMPLE_DICTIONARY"'"]'*) ;; *) exit 2 ;; esac
test -f "$EXAMPLE_DICTIONARY" || exit 2
IFS= read -r line || test -n "$line" || exit 2
case "$line" in
    '日附を入力する。')
        printf '%s\n' '[{"messages":[{"ruleId":"prh","line":1,"column":1,"message":"日付と書きます"}]}]'
        exit 1
        ;;
    *) printf '%s\n' '[{"messages":[]}]' ;;
esac
"#).unwrap();
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    let outputs = ["example-first", "example-second"].map(|name| {
        let cwd = env.path(name);
        fs::create_dir(&cwd).unwrap();
        let output = env
            .jr()
            .current_dir(cwd)
            .env("JR_TEXTLINT", &bin)
            .env("EXAMPLE_DICTIONARY", &dictionary)
            .args(["rules", "test", "--format", "json"])
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let report: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(report["rules"][0]["ownBadHit"], true);
        assert_eq!(report["rules"][0]["ownGoodClean"], true);
        report
    });
    assert_eq!(outputs[0], outputs[1]);
}

fn only_finding(env: &Env) -> Value {
    let dir = env.path("data/ja-readability/findings/2026");
    let year = fs::read_dir(env.path("data/ja-readability/findings"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let _ = dir;
    let mut files: Vec<_> = fs::read_dir(year)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    assert_eq!(files.len(), 1, "{files:?}");
    serde_json::from_str(&fs::read_to_string(&files[0]).unwrap()).unwrap()
}

#[test]
fn hook_blocks_the_expansion_and_fills_the_inbox() {
    let env = Env::new();
    let repo = env.path("example-app");
    fs::create_dir_all(repo.join(".git")).unwrap();
    let transcript = env.write_transcript("s-1", &repo);
    let input = json!({
        "session_id": "s-1", "transcript_path": transcript, "cwd": repo,
        "hook_event_name": "UserPromptExpansion", "expansion_type": "slash_command",
        "command_name": "jr", "command_args": "", "prompt": "/jr"
    });
    let mut cmd = env.jr();
    cmd.args(["send", "--hook"]);
    let out = env.run_with_stdin(cmd, &input.to_string());
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let v: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(v["decision"], "block");
    let reason = v["reason"].as_str().unwrap();
    assert!(
        reason.starts_with("ja-readability に送った(2026-"),
        "{reason}"
    );

    let f = only_finding(&env);
    assert_eq!(
        f["original"],
        "それを直したので、上記の問題は解消されました。"
    );
    assert_eq!(f["status"], "draft");
    assert_eq!(f["project"]["name"], "example-app");
    assert_eq!(f["session"]["sessionId"], "s-1");
    assert_eq!(f["source"], "claude-code");
    assert!(
        env.path("data/ja-readability/transcripts/s-1.jsonl")
            .is_file()
    );

    let list = env.jr().arg("inbox").output().unwrap();
    assert!(stdout(&list).starts_with(f["id"].as_str().unwrap()));
}

#[test]
fn hook_with_an_argument_picks_an_earlier_reply() {
    let env = Env::new();
    let transcript = env.write_transcript("s-1", env.root.path());
    let input = json!({"session_id":"s-1","transcript_path":transcript,"cwd":env.root.path(),"command_args":"2"});
    let mut cmd = env.jr();
    cmd.args(["send", "--hook"]);
    let out = env.run_with_stdin(cmd, &input.to_string());
    assert!(out.status.success());
    assert_eq!(only_finding(&env)["original"], "古い応答です。");
}

#[test]
fn hook_failure_still_blocks_with_a_reason_and_leaves_nothing() {
    let env = Env::new();
    for input in ["not json", r#"{"session_id":"s-1"}"#] {
        let mut cmd = env.jr();
        cmd.args(["send", "--hook"]);
        let out = env.run_with_stdin(cmd, input);
        assert!(out.status.success());
        let v: Value = serde_json::from_str(&stdout(&out)).unwrap();
        assert_eq!(v["decision"], "block");
        assert!(
            v["reason"]
                .as_str()
                .unwrap()
                .starts_with("ja-readability に送れなかった")
        );
    }
    assert!(!env.path("data").exists());
}

#[test]
fn hook_still_blocks_when_the_data_dir_cannot_be_decided() {
    let env = Env::new();
    let mut cmd = env.jr();
    cmd.env_remove("HOME")
        .env_remove("XDG_DATA_HOME")
        .env_remove("XDG_CONFIG_HOME")
        .env_remove("XDG_STATE_HOME")
        .env_remove("XDG_CACHE_HOME")
        .args(["send", "--hook"]);
    let out = env.run_with_stdin(cmd, "{}");
    assert!(out.status.success());
    let v: Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(v["decision"], "block");
}

#[test]
fn send_by_session_finds_the_transcript_under_the_claude_config_dir() {
    let env = Env::new();
    env.write_transcript("s-9", env.root.path());
    let out = env
        .jr()
        .args(["send", "--session", "s-9"])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout(&out).starts_with("ja-readability に送った("));
    assert_eq!(only_finding(&env)["session"]["sessionId"], "s-9");
}

#[test]
fn an_empty_session_argument_falls_back_to_the_environment() {
    let env = Env::new();
    env.write_transcript("s-7", env.root.path());
    let out = env
        .jr()
        .env("CLAUDE_CODE_SESSION_ID", "s-7")
        .args(["send", "--session", ""])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(only_finding(&env)["session"]["sessionId"], "s-7");
}

#[test]
fn send_without_a_session_fails_and_orca_sessions_are_marked() {
    let env = Env::new();
    let out = env.jr().args(["send"]).output().unwrap();
    assert!(!out.status.success());

    let transcript = env.write_transcript("s-1", env.root.path());
    let out = env
        .jr()
        .env("ORCA_AGENT_SESSION_ID", "orca_session_id:test")
        .args(["send", "--transcript"])
        .arg(&transcript)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(only_finding(&env)["source"], "orca");
}

/// プラグインの hooks.json が、`jr send --hook` を `UserPromptExpansion` で流す形になっている。
#[test]
fn the_plugin_wires_the_hook_to_jr() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugin");
    let hooks: Value =
        serde_json::from_str(&fs::read_to_string(root.join("hooks/hooks.json")).unwrap()).unwrap();
    let entry = &hooks["hooks"]["UserPromptExpansion"][0];
    assert_eq!(entry["matcher"], "^(.*:)?jr$");
    assert_eq!(entry["hooks"][0]["type"], "command");
    assert_eq!(entry["hooks"][0]["command"], "jr send --hook");
    let manifest: Value =
        serde_json::from_str(&fs::read_to_string(root.join(".claude-plugin/plugin.json")).unwrap())
            .unwrap();
    assert_eq!(manifest["name"], "ja-readability");
    let skill = fs::read_to_string(root.join("skills/jr/SKILL.md")).unwrap();
    assert!(skill.starts_with("---\nname: jr\n"));
    assert!(skill.contains("disable-model-invocation: true"));
}

#[test]
fn rules_test_judge_asks_claude_once_and_reuses_the_saved_answers() {
    use std::os::unix::fs::PermissionsExt;

    let env = Env::new();
    let bin = env.path("bin");
    fs::create_dir_all(&bin).unwrap();
    let claude = bin.join("claude");
    let reply = json!({"structured_output": {"results": [
        {"id": 1, "violated": true, "quotes": ["上記"], "reason": "指す先が無い"},
        {"id": 2, "violated": false, "quotes": [], "reason": "名前がある"},
    ]}});
    fs::write(
        &claude,
        format!(
            "#!/bin/sh\nprintf 'run\\n' >> \"${{0%/*}}/calls\"\ncat > /dev/null\nprintf '%s\\n' '{reply}'\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
    let path = env.path("example-rules.json");
    fs::write(
        &path,
        json!({"version":1,"budget":{"maxRules":10,"maxChars":2000},"rules":[{
            "id":"R01","title":"指示語は名前で書く","instead":"指す物の名前を書く。",
            "reason":"指す先を探し直さずに済む。","bad":"上記を直した。","good":"parseDate を直した。",
            "check":{"kind":"llm"}
        }]})
        .to_string(),
    )
    .unwrap();
    assert!(
        env.jr()
            .args(["rules", "init", "--from"])
            .arg(&path)
            .output()
            .unwrap()
            .status
            .success()
    );
    let judge = || {
        let mut command = env.jr();
        command
            .env("PATH", &bin)
            .args(["rules", "test", "--judge", "--format", "json"]);
        command.output().unwrap()
    };
    let first = judge();
    assert_eq!(first.status.code(), Some(0), "{first:?}");
    let stderr = String::from_utf8(first.stderr.clone()).unwrap();
    assert!(
        stderr.contains("claude を 1 回呼ぶ(本文 2 件。控えにある 0 件は聞かない)"),
        "{stderr}"
    );
    let result: Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(result["rules"][0]["status"], "checked");
    assert_eq!(result["rules"][0]["ownBadHit"], true);
    assert_eq!(result["rules"][0]["ownGoodClean"], true);

    let second = judge();
    assert_eq!(second.status.code(), Some(0), "{second:?}");
    assert!(
        String::from_utf8(second.stderr)
            .unwrap()
            .contains("claude を 0 回呼ぶ")
    );
    assert_eq!(
        fs::read_to_string(bin.join("calls"))
            .unwrap()
            .lines()
            .count(),
        1
    );

    // claude が無ければ、判定できないだけで、ほかの検査は流れる。
    let mut missing = env.jr();
    missing
        .env("PATH", env.path("empty"))
        .args(["rules", "test", "--judge", "--format", "json"]);
    let missing = missing.output().unwrap();
    assert_eq!(missing.status.code(), Some(0), "{missing:?}");
    assert!(
        String::from_utf8(missing.stderr.clone())
            .unwrap()
            .contains("警告")
    );
    let result: Value = serde_json::from_slice(&missing.stdout).unwrap();
    assert_eq!(result["rules"][0]["status"], "unavailable");
}

fn confirmed_finding(env: &Env, id: &str) {
    use ja_readability_core::dirs::Dirs;
    use ja_readability_core::finding::{
        Comment, Extra, Finding, Findings, Project, Quote, Range, Source, Status,
    };

    let dirs = Dirs::from_vars(|name| match name {
        "XDG_DATA_HOME" => Some(env.path("data")),
        "XDG_CONFIG_HOME" => Some(env.path("config")),
        "XDG_STATE_HOME" => Some(env.path("state")),
        "XDG_CACHE_HOME" => Some(env.path("cache")),
        "HOME" => Some(env.path("home")),
        _ => None,
    })
    .unwrap();
    let mut finding = Finding::new_draft(
        id.into(),
        Source::ClaudeCode,
        Project {
            name: "example-app".into(),
            cwd: None,
            branch: None,
            extra: Extra::new(),
        },
        None,
        "それを直しました。".into(),
    );
    finding.rounds[0].comments.push(Comment {
        id: "c1".into(),
        range: Range { start: 0, end: 6 },
        quote: Quote {
            exact: "それ".into(),
            prefix: String::new(),
            suffix: String::new(),
        },
        body: "「それ」が何を指すのかわからない".into(),
        created_at: "2026-01-01T00:00:00+00:00".into(),
        extra: Extra::new(),
    });
    let mut next = finding.rounds[0].clone();
    next.n = 2;
    next.text = "parseDate を直しました。".into();
    next.comments.clear();
    finding.rounds.push(next);
    finding.status = Status::Confirmed;
    finding.tags = vec!["指示語".into()];
    Findings::new(&dirs).save(&finding).unwrap();
}

fn fake_claude(env: &Env, structured: &Value) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;

    let bin = env.path("bin");
    fs::create_dir_all(&bin).unwrap();
    let claude = bin.join("claude");
    let reply = json!({ "structured_output": structured });
    fs::write(
        &claude,
        format!(
            "#!/bin/sh\ncat > /dev/null\nprintf 'run\\n' >> \"${{0%/*}}/calls\"\nprintf '%s\\n' '{reply}'\n"
        ),
    )
    .unwrap();
    fs::set_permissions(&claude, fs::Permissions::from_mode(0o755)).unwrap();
    bin
}

#[test]
fn draft_and_adopt_turn_a_finding_into_a_new_rules_version() {
    let env = Env::new();
    let rules_file = env.path("example-rules.json");
    fs::write(
        &rules_file,
        json!({"version":4,"budget":{"maxRules":5,"maxChars":4000},"rules":[
            {"id":"R01","title":"指示語は名前で書く","instead":"指す物の名前を書く。",
             "reason":"指す先を探し直さずに済む。","bad":"上記を直した。","good":"parseDate を直した。",
             "check":{"kind":"llm"}}
        ]})
        .to_string(),
    )
    .unwrap();
    assert!(
        env.jr()
            .args(["rules", "init", "--from"])
            .arg(&rules_file)
            .output()
            .unwrap()
            .status
            .success()
    );
    confirmed_finding(&env, "2026-01-02-0002");
    let bin = fake_claude(
        &env,
        &json!({"proposals": [
            {"op": "addExample", "targets": ["R01"],
             "example": {"bad": "それを直した。", "good": "parseDate を直した。"},
             "why": "指示語の例を足す"},
            {"op": "add", "rule": {
                "title": "見出しは動詞で終える", "instead": "名詞で終えず、動詞で書く。",
                "reason": "名詞だけでは、した事かする事かが分からない。",
                "bad": "- 日付の修正", "good": "- 日付のずれを直した。", "check": "llm"},
             "why": "新しい"}
        ]}),
    );
    let proposals = env.path("proposals.json");
    let draft = env
        .jr()
        .env("PATH", &bin)
        .args(["rules", "draft", "--finding", "2026-01-02-0002", "--out"])
        .arg(&proposals)
        .output()
        .unwrap();
    assert_eq!(draft.status.code(), Some(0), "{draft:?}");
    let text = stdout(&draft);
    assert!(text.contains("1. 例を足す R01"), "{text}");
    assert!(text.contains("2. 足す 「見出しは動詞で終える」"), "{text}");
    assert!(String::from_utf8_lossy(&draft.stderr).contains("claude を 1 回呼ぶ"));
    let saved: Value = serde_json::from_slice(&fs::read(&proposals).unwrap()).unwrap();
    assert_eq!(saved["baseRulesVersion"], 4);
    assert_eq!(saved["proposals"][1]["from"][0], "2026-01-02-0002");
    // rules.json は案を作っただけでは変わらない。
    let rules_path = env.path("data/ja-readability/rules/rules.json");
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&rules_path).unwrap()).unwrap()["version"],
        4
    );

    for pick in [vec!["--pick", "9"], vec!["--pick", "1,1"], vec![]] {
        let output = env
            .jr()
            .args(["rules", "adopt"])
            .arg(&proposals)
            .args(&pick)
            .output()
            .unwrap();
        assert!(!output.status.success(), "{pick:?}");
    }
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&rules_path).unwrap()).unwrap()["version"],
        4
    );

    let adopted = env
        .jr()
        .args(["rules", "adopt"])
        .arg(&proposals)
        .args(["--pick", "1,2"])
        .output()
        .unwrap();
    assert_eq!(adopted.status.code(), Some(0), "{adopted:?}");
    assert!(stdout(&adopted).contains("版 4 → 5"));
    let rules: Value = serde_json::from_slice(&fs::read(&rules_path).unwrap()).unwrap();
    assert_eq!(rules["version"], 5);
    assert_eq!(rules["rules"].as_array().unwrap().len(), 2);
    assert_eq!(
        rules["rules"][0]["testExamples"][0]["bad"],
        "それを直した。"
    );
    assert_eq!(rules["rules"][1]["id"], "R02");
    assert_eq!(rules["rules"][1]["from"][0], "2026-01-02-0002");
    assert_eq!(rules["rules"][1]["tags"][0], "指示語");
    let backups: Vec<_> = fs::read_dir(env.path("data/ja-readability/backups"))
        .unwrap()
        .collect();
    assert_eq!(backups.len(), 1);

    // 採った指摘は、書き出す前でも取り込み済みとして、もう案にしない。
    let again = env
        .jr()
        .env("PATH", &bin)
        .args(["rules", "draft", "--all", "--out"])
        .arg(env.path("again.json"))
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&again.stderr).contains("取り込む指摘がありません"));
    assert!(!env.path("again.json").exists());

    // 案を作ったあとに版が変わったら、採らない。
    let stale = env
        .jr()
        .args(["rules", "adopt"])
        .arg(&proposals)
        .args(["--all"])
        .output()
        .unwrap();
    assert!(!stale.status.success());
    assert!(String::from_utf8_lossy(&stale.stderr).contains("版が変わりました"));
}

#[test]
fn draft_refuses_nothing_to_import_and_a_missing_claude() {
    let env = Env::new();
    let rules_file = env.path("example-rules.json");
    fs::write(
        &rules_file,
        json!({"version":1,"budget":{"maxRules":5,"maxChars":4000},"rules":[]}).to_string(),
    )
    .unwrap();
    assert!(
        env.jr()
            .args(["rules", "init", "--from"])
            .arg(&rules_file)
            .output()
            .unwrap()
            .status
            .success()
    );
    let out = env.path("proposals.json");
    let run = |args: &[&str]| {
        env.jr()
            .env("PATH", env.path("empty"))
            .args(["rules", "draft"])
            .args(args)
            .arg("--out")
            .arg(&out)
            .output()
            .unwrap()
    };
    assert!(String::from_utf8_lossy(&run(&["--all"]).stderr).contains("取り込む指摘がありません"));
    confirmed_finding(&env, "2026-01-02-0002");
    assert!(
        String::from_utf8_lossy(&run(&["--finding", "2026-01-02-0002"]).stderr).contains("claude")
    );
    assert!(!out.exists());
}

#[test]
fn adopt_all_leaves_removals_and_draft_refuses_the_rules_file_as_output() {
    let env = Env::new();
    let rules_file = env.path("example-rules.json");
    fs::write(
        &rules_file,
        json!({"version":1,"budget":{"maxRules":5,"maxChars":4000},"rules":[
            {"id":"R01","title":"指示語は名前で書く","instead":"指す物の名前を書く。",
             "reason":"指す先を探し直さずに済む。","bad":"上記を直した。","good":"parseDate を直した。"},
            {"id":"R02","title":"矢印だけにしない","instead":"関係を動詞で書く。",
             "reason":"矢印は関係を表さない。","bad":"- A → B","good":"- A を B にした。"}
        ]})
        .to_string(),
    )
    .unwrap();
    assert!(
        env.jr()
            .args(["rules", "init", "--from"])
            .arg(&rules_file)
            .output()
            .unwrap()
            .status
            .success()
    );
    confirmed_finding(&env, "2026-01-02-0002");
    let bin = fake_claude(
        &env,
        &json!({"proposals": [
            {"op": "remove", "targets": ["R02"], "why": "不要"},
            {"op": "addExample", "targets": ["R01"],
             "example": {"bad": "それを直した。", "good": "parseDate を直した。"}, "why": "例"}
        ]}),
    );
    let rules_path = env.path("data/ja-readability/rules/rules.json");
    let refused = env
        .jr()
        .env("PATH", &bin)
        .args(["rules", "draft", "--all", "--out"])
        .arg(&rules_path)
        .output()
        .unwrap();
    assert!(!refused.status.success());
    assert!(String::from_utf8_lossy(&refused.stderr).contains("rules.json は指定できません"));
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&rules_path).unwrap()).unwrap()["version"],
        1
    );

    let proposals = env.path("proposals.json");
    assert!(
        env.jr()
            .env("PATH", &bin)
            .args(["rules", "draft", "--all", "--out"])
            .arg(&proposals)
            .output()
            .unwrap()
            .status
            .success()
    );
    let adopted = env
        .jr()
        .args(["rules", "adopt"])
        .arg(&proposals)
        .arg("--all")
        .output()
        .unwrap();
    assert_eq!(adopted.status.code(), Some(0), "{adopted:?}");
    assert!(
        String::from_utf8_lossy(&adopted.stderr)
            .contains("落とす案と、理由の無い固定のルールを変える案を採りません")
    );
    let rules: Value = serde_json::from_slice(&fs::read(&rules_path).unwrap()).unwrap();
    assert_eq!(rules["rules"].as_array().unwrap().len(), 2);
    assert_eq!(
        rules["rules"][0]["testExamples"][0]["bad"],
        "それを直した。"
    );
}

#[test]
fn refine_finds_conflicts_adds_refinements_and_adopt_respects_needs_and_pinned_reasons() {
    let env = Env::new();
    let rules_file = env.path("example-rules.json");
    fs::write(
        &rules_file,
        json!({"version":2,"budget":{"maxRules":6,"maxChars":4000},"rules":[
            {"id":"R01","title":"英単語はコードの印で囲む","instead":"英単語は `` で囲んで書く。",
             "reason":"識別子と地の文を見分けられる。","bad":"parseDate を使う。","good":"シードを決める。",
             "check":{"kind":"builtin","name":"english-outside-code"}},
            {"id":"R02","title":"カタカナ語は訳さない","instead":"定着した語はカタカナで書く。",
             "reason":"訳すと読み手が戸惑う。","bad":"種を決める。","good":"シードを決める。","pinned":true}
        ]})
        .to_string(),
    )
    .unwrap();
    assert!(
        env.jr()
            .args(["rules", "init", "--from"])
            .arg(&rules_file)
            .output()
            .unwrap()
            .status
            .success()
    );
    confirmed_finding(&env, "2026-01-02-0002");
    let new_rule = |title: &str, bad: &str, good: &str| {
        json!({"title": title, "instead": "動詞で書く。", "reason": "名詞だけでは分からない。",
               "bad": bad, "good": good, "check": "english-outside-code"})
    };
    let bin = fake_claude(
        &env,
        &json!({"proposals": [
            {"op": "add", "rule": new_rule("見出しは動詞で終える", "- date の修正", "- 日付を直した。"), "why": "新しい"},
            {"op": "add", "rule": new_rule("別のルール", "- date", "- Seed を決める。"), "why": "別"}
        ]}),
    );
    let proposals = env.path("proposals.json");
    assert!(
        env.jr()
            .env("PATH", &bin)
            .args(["rules", "draft", "--all", "--out"])
            .arg(&proposals)
            .output()
            .unwrap()
            .status
            .success()
    );

    // 整える段: 機械の確かめだけ(LLM なし)。
    let refined = env.path("refined.json");
    let machine = env
        .jr()
        .args(["rules", "refine"])
        .arg(&proposals)
        .arg("--no-llm")
        .arg("--out")
        .arg(&refined)
        .output()
        .unwrap();
    assert_eq!(machine.status.code(), Some(0), "{machine:?}");
    let text = stdout(&machine);
    assert!(text.contains("案を当てたあと: ルール 4 / 6 件"), "{text}");
    assert!(
        text.contains("ぶつかり: R04 の良い例「- Seed を決める。」が R01"),
        "{text}"
    );
    let set: Value = serde_json::from_slice(&fs::read(&refined).unwrap()).unwrap();
    assert_eq!(set["proposals"][0]["id"], "R03");
    assert_eq!(set["proposals"][1]["id"], "R04");
    assert_eq!(set["refined"]["usage"]["rules"], 4);
    assert!(!set["refined"]["judged"].as_bool().unwrap());
    // 入力の案のファイルは、出力に指定できない。
    let overwrite = env
        .jr()
        .args(["rules", "refine"])
        .arg(&proposals)
        .arg("--no-llm")
        .arg("--out")
        .arg(&proposals)
        .output()
        .unwrap();
    assert!(!overwrite.status.success());
    assert!(String::from_utf8_lossy(&overwrite.stderr).contains("元の案が上書きされます"));
    // claude が無くても、機械の確かめは結果に残る。
    let no_claude = env
        .jr()
        .env("PATH", env.path("empty"))
        .args(["rules", "refine"])
        .arg(&proposals)
        .arg("--out")
        .arg(env.path("no-claude.json"))
        .output()
        .unwrap();
    assert_eq!(no_claude.status.code(), Some(0), "{no_claude:?}");
    let kept: Value =
        serde_json::from_slice(&fs::read(env.path("no-claude.json")).unwrap()).unwrap();
    assert!(
        kept["refined"]["notes"][0]
            .as_str()
            .unwrap()
            .contains("整える案を作れなかった")
    );
    // 整えたものを、もう一度は整えない。
    assert!(
        !env.jr()
            .args(["rules", "refine"])
            .arg(&refined)
            .arg("--no-llm")
            .arg("--out")
            .arg(env.path("again.json"))
            .output()
            .unwrap()
            .status
            .success()
    );

    // LLM: R04 を作った案(2)を前提に、R04 を言い換え、固定の R02 も言い換える。
    let bin = fake_claude(
        &env,
        &json!({"proposals": [
            {"op": "rewrite", "targets": ["R04"],
             "rule": {"title": "短くした", "instead": "動詞で書く。", "reason": "名詞だけでは分からない。",
                      "bad": "- date", "good": "- シードを決める。", "check": "llm"},
             "why": "ぶつかりを解く"},
            {"op": "rewrite", "targets": ["R02"],
             "rule": {"title": "カタカナ語は訳さずに書く", "instead": "定着した語はカタカナで書く。",
                      "reason": "訳すと読み手が戸惑う。", "bad": "種を決める。", "good": "シードを決める。",
                      "check": "llm"},
             "why": "言い換える"}
        ]}),
    );
    let with_llm = env
        .jr()
        .env("PATH", &bin)
        .args(["rules", "refine"])
        .arg(&proposals)
        .arg("--out")
        .arg(&refined)
        .output()
        .unwrap();
    assert_eq!(with_llm.status.code(), Some(0), "{with_llm:?}");
    assert!(String::from_utf8_lossy(&with_llm.stderr).contains("claude を 1 回呼ぶ"));
    let set: Value = serde_json::from_slice(&fs::read(&refined).unwrap()).unwrap();
    assert_eq!(set["proposals"].as_array().unwrap().len(), 4);
    assert_eq!(set["proposals"][2]["needs"], json!([2]));
    let rules_path = env.path("data/ja-readability/rules/rules.json");

    // 案 3 は、案 2 が作ったルールが対象。案 2 を採らなければ採れない。
    let missing = env
        .jr()
        .args(["rules", "adopt"])
        .arg(&refined)
        .args(["--pick", "3"])
        .output()
        .unwrap();
    assert!(!missing.status.success());
    assert!(String::from_utf8_lossy(&missing.stderr).contains("案 2 も採ってください"));
    // 固定のルールを変える案 4 は、理由が要る。
    let no_reason = env
        .jr()
        .args(["rules", "adopt"])
        .arg(&refined)
        .args(["--pick", "4"])
        .output()
        .unwrap();
    assert!(!no_reason.status.success());
    assert!(String::from_utf8_lossy(&no_reason.stderr).contains("--reason 4=理由"));
    // --all は、理由の無い固定のルールの案を採らない。
    let all = env
        .jr()
        .args(["rules", "adopt"])
        .arg(&refined)
        .arg("--all")
        .output()
        .unwrap();
    assert_eq!(all.status.code(), Some(0), "{all:?}");
    assert!(String::from_utf8_lossy(&all.stderr).contains("案 [4]"));
    let adopted: Value = serde_json::from_slice(&fs::read(&rules_path).unwrap()).unwrap();
    assert_eq!(adopted["version"], 3);
    assert_eq!(adopted["rules"][3]["title"], "短くした");
    assert_eq!(adopted["rules"][1]["title"], "カタカナ語は訳さない");
    assert!(!env.path("data/ja-readability/rules/changes.jsonl").exists());
}

#[test]
fn adopting_a_pinned_change_with_a_reason_logs_it() {
    let env = Env::new();
    let rules_file = env.path("example-rules.json");
    fs::write(
        &rules_file,
        json!({"version":1,"budget":{"maxRules":6,"maxChars":4000},"rules":[
            {"id":"R01","title":"カタカナ語は訳さない","instead":"定着した語はカタカナで書く。",
             "reason":"訳すと読み手が戸惑う。","bad":"種を決める。","good":"シードを決める。","pinned":true}
        ]})
        .to_string(),
    )
    .unwrap();
    assert!(
        env.jr()
            .args(["rules", "init", "--from"])
            .arg(&rules_file)
            .output()
            .unwrap()
            .status
            .success()
    );
    confirmed_finding(&env, "2026-01-02-0002");
    let bin = fake_claude(
        &env,
        &json!({"proposals": [
            {"op": "rewrite", "targets": ["R01"],
             "rule": {"title": "カタカナ語は訳さずに書く", "instead": "定着した語はカタカナで書く。",
                      "reason": "訳すと読み手が戸惑う。", "bad": "種を決める。", "good": "シードを決める。",
                      "check": "llm"},
             "why": "言い換える"}
        ]}),
    );
    let proposals = env.path("proposals.json");
    let draft = env
        .jr()
        .env("PATH", &bin)
        .args(["rules", "draft", "--all", "--out"])
        .arg(&proposals)
        .output()
        .unwrap();
    assert_eq!(draft.status.code(), Some(0), "{draft:?}");
    assert!(stdout(&draft).contains("固定のルールを変える案です"));
    let adopted = env
        .jr()
        .args(["rules", "adopt"])
        .arg(&proposals)
        .args(["--pick", "1", "--reason", "1=言い回しを揃えるため"])
        .output()
        .unwrap();
    assert_eq!(adopted.status.code(), Some(0), "{adopted:?}");
    let log = fs::read_to_string(env.path("data/ja-readability/rules/changes.jsonl")).unwrap();
    let line: Value = serde_json::from_str(log.lines().next().unwrap()).unwrap();
    assert_eq!(line["reason"], "言い回しを揃えるため");
    assert_eq!(line["version"], 2);
    assert_eq!(line["proposal"], 1);
    assert_eq!(line["change"]["targets"][0], "R01");
    let rules: Value = serde_json::from_slice(
        &fs::read(env.path("data/ja-readability/rules/rules.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(rules["rules"][0]["title"], "カタカナ語は訳さずに書く");
    assert_eq!(rules["rules"][0]["pinned"], true);
}

#[test]
fn refine_writes_through_a_unique_temp_file_reports_unjudged_rules_and_adopt_all_skips_dependents()
{
    let env = Env::new();
    let rules_file = env.path("example-rules.json");
    fs::write(
        &rules_file,
        json!({"version":1,"budget":{"maxRules":6,"maxChars":4000},"rules":[
            {"id":"R01","title":"指示語は名前で書く","instead":"指す物の名前を書く。",
             "reason":"指す先を探し直さずに済む。","bad":"上記を直した。","good":"parseDate を直した。",
             "check":{"kind":"llm"}},
            {"id":"R02","title":"カタカナ語は訳さない","instead":"定着した語はカタカナで書く。",
             "reason":"訳すと読み手が戸惑う。","bad":"種を決める。","good":"シードを決める。","pinned":true}
        ]})
        .to_string(),
    )
    .unwrap();
    assert!(
        env.jr()
            .args(["rules", "init", "--from"])
            .arg(&rules_file)
            .output()
            .unwrap()
            .status
            .success()
    );
    let draft = |title: &str| {
        json!({"title": title, "instead": "動詞で書く。", "reason": "名詞だけでは分からない。",
               "bad": "- 日付の修正", "good": "- 日付を直した。", "check": "llm"})
    };
    let set = json!({"version": 1, "baseRulesVersion": 1, "createdAt": "2026-01-01T00:00:00+09:00",
    "proposals": [
        {"op": "merge", "targets": ["R01", "R02"], "rule": draft("まとめた"), "why": "重なる", "from": [], "tags": []},
        {"op": "add", "rule": draft("独立した追加"), "why": "新しい", "from": ["2026-01-02-0002"], "tags": [], "id": "R03"},
        {"op": "rewrite", "targets": ["R01"], "rule": draft("まとめたものを言い換える"), "why": "短く",
         "from": [], "tags": [], "needs": [1]}
    ]});
    // `draft --out x.json.tmp` で作った案を、`refine x.json.tmp --out x.json` に渡しても、入力は壊れない。
    let input = env.path("p.json.tmp");
    fs::write(&input, set.to_string()).unwrap();
    let out = env.path("p.json");
    let bin = fake_claude(&env, &json!({"proposals": []}));
    let refined = env
        .jr()
        .env("PATH", &bin)
        .args(["rules", "refine"])
        .arg(&input)
        .args(["--judge", "--no-llm", "--out"])
        .arg(&out)
        .output()
        .unwrap();
    assert_eq!(refined.status.code(), Some(0), "{refined:?}");
    assert_eq!(
        serde_json::from_slice::<Value>(&fs::read(&input).unwrap()).unwrap(),
        set
    );
    let saved: Value = serde_json::from_slice(&fs::read(&out).unwrap()).unwrap();
    // 判定できなかった LLM のルールがあるので、判定を流したことにしない。
    assert_eq!(saved["refined"]["judged"], false);
    assert!(
        saved["refined"]["notes"]
            .as_array()
            .unwrap()
            .iter()
            .any(|note| note
                .as_str()
                .unwrap()
                .contains("LLM のルールを判定できなかった"))
    );

    // 理由の無い固定のルールの案(1)と、それを前提にする案(3)は、`--all` で採らない。独立した案(2)は採る。
    let adopted = env
        .jr()
        .args(["rules", "adopt"])
        .arg(&out)
        .arg("--all")
        .output()
        .unwrap();
    assert_eq!(adopted.status.code(), Some(0), "{adopted:?}");
    assert!(String::from_utf8_lossy(&adopted.stderr).contains("案 [1, 3]"));
    let rules: Value = serde_json::from_slice(
        &fs::read(env.path("data/ja-readability/rules/rules.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(rules["rules"].as_array().unwrap().len(), 3);
    assert_eq!(rules["rules"][2]["id"], "R03");
}

#[test]
fn adopt_checks_that_the_reason_log_is_writable_before_replacing_rules() {
    let env = Env::new();
    let rules_file = env.path("example-rules.json");
    fs::write(
        &rules_file,
        json!({"version":1,"budget":{"maxRules":6,"maxChars":4000},"rules":[
            {"id":"R01","title":"カタカナ語は訳さない","instead":"定着した語はカタカナで書く。",
             "reason":"訳すと読み手が戸惑う。","bad":"種を決める。","good":"シードを決める。","pinned":true}
        ]})
        .to_string(),
    )
    .unwrap();
    assert!(
        env.jr()
            .args(["rules", "init", "--from"])
            .arg(&rules_file)
            .output()
            .unwrap()
            .status
            .success()
    );
    let set = env.path("p.json");
    fs::write(
        &set,
        json!({"version": 1, "baseRulesVersion": 1, "createdAt": "2026-01-01T00:00:00+09:00",
            "proposals": [{"op": "rewrite", "targets": ["R01"],
                "rule": {"title": "言い換えた", "instead": "カタカナで書く。", "reason": "戸惑わないため。",
                         "bad": "種を決める。", "good": "シードを決める。", "check": "llm"},
                "why": "言い換える", "from": [], "tags": []}]})
        .to_string(),
    )
    .unwrap();
    // 記録の置き場所をふさぐ。
    fs::create_dir_all(env.path("data/ja-readability/rules/changes.jsonl")).unwrap();
    let output = env
        .jr()
        .args(["rules", "adopt"])
        .arg(&set)
        .args(["--pick", "1", "--reason", "1=理由"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    let rules: Value = serde_json::from_slice(
        &fs::read(env.path("data/ja-readability/rules/rules.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(rules["version"], 1);
    assert_eq!(rules["rules"][0]["title"], "カタカナ語は訳さない");
}

#[test]
fn adopt_all_follows_pinned_status_through_an_earlier_merge() {
    let env = Env::new();
    let rules_file = env.path("example-rules.json");
    fs::write(
        &rules_file,
        json!({"version":1,"budget":{"maxRules":6,"maxChars":4000},"rules":[
            {"id":"R01","title":"指示語は名前で書く","instead":"指す物の名前を書く。",
             "reason":"指す先を探し直さずに済む。","bad":"上記を直した。","good":"parseDate を直した。"},
            {"id":"R02","title":"カタカナ語は訳さない","instead":"定着した語はカタカナで書く。",
             "reason":"訳すと読み手が戸惑う。","bad":"種を決める。","good":"シードを決める。","pinned":true}
        ]})
        .to_string(),
    )
    .unwrap();
    assert!(
        env.jr()
            .args(["rules", "init", "--from"])
            .arg(&rules_file)
            .output()
            .unwrap()
            .status
            .success()
    );
    let draft = |title: &str| {
        json!({"title": title, "instead": "動詞で書く。", "reason": "名詞だけでは分からない。",
               "bad": "- 日付の修正", "good": "- 日付を直した。", "check": "llm"})
    };
    let set = env.path("p.json");
    fs::write(
        &set,
        json!({"version": 1, "baseRulesVersion": 1, "createdAt": "2026-01-01T00:00:00+09:00",
        "proposals": [
            {"op": "merge", "targets": ["R01", "R02"], "rule": draft("まとめた"), "why": "重なる",
             "from": ["2026-01-02-0002"], "tags": []},
            {"op": "rewrite", "targets": ["R01"], "rule": draft("言い換えた"), "why": "短く",
             "from": [], "tags": [], "needs": [1]}
        ]})
        .to_string(),
    )
    .unwrap();
    // 案 1 の理由があっても、まとめて固定になった R01 を変える案 2 は、理由が無いので `--all` で採らない。
    let adopted = env
        .jr()
        .args(["rules", "adopt"])
        .arg(&set)
        .args(["--all", "--reason", "1=重なるため"])
        .output()
        .unwrap();
    assert_eq!(adopted.status.code(), Some(0), "{adopted:?}");
    assert!(String::from_utf8_lossy(&adopted.stderr).contains("案 [2]"));
    let rules: Value = serde_json::from_slice(
        &fs::read(env.path("data/ja-readability/rules/rules.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(rules["rules"].as_array().unwrap().len(), 1);
    assert_eq!(rules["rules"][0]["title"], "まとめた");
    assert_eq!(rules["rules"][0]["pinned"], true);
}

#[test]
fn a_refinement_that_relies_on_a_draft_rule_cannot_be_adopted_without_it() {
    let env = Env::new();
    let rules_file = env.path("example-rules.json");
    fs::write(
        &rules_file,
        json!({"version":1,"budget":{"maxRules":6,"maxChars":4000},"rules":[
            {"id":"R01","title":"指示語は名前で書く","instead":"指す物の名前を書く。",
             "reason":"指す先を探し直さずに済む。","bad":"上記を直した。","good":"parseDate を直した。"}
        ]})
        .to_string(),
    )
    .unwrap();
    assert!(
        env.jr()
            .args(["rules", "init", "--from"])
            .arg(&rules_file)
            .output()
            .unwrap()
            .status
            .success()
    );
    let draft = json!({"title": "指示語は、指す先を名前で書く", "instead": "指す物の名前を書く。",
        "reason": "名前が無いと、読み手は指す先を探し直す。", "bad": "これを直した。",
        "good": "parseDate を直した。", "check": "llm"});
    let proposals = env.path("p.json");
    fs::write(
        &proposals,
        json!({"version": 1, "baseRulesVersion": 1, "createdAt": "2026-01-01T00:00:00+09:00",
        "proposals": [
            {"op": "add", "rule": draft, "why": "新しい", "from": ["2026-01-02-0002"], "tags": []}
        ]})
        .to_string(),
    )
    .unwrap();
    // 整える段が「R01 は、案 1 が作る R04 に含まれる」として落とす案を出す。
    let bin = fake_claude(
        &env,
        &json!({"proposals": [
            {"op": "remove", "targets": ["R01"], "basis": ["R02"], "why": "R02 に含まれる"}
        ]}),
    );
    let refined = env.path("refined.json");
    let output = env
        .jr()
        .env("PATH", &bin)
        .args(["rules", "refine"])
        .arg(&proposals)
        .arg("--out")
        .arg(&refined)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    let set: Value = serde_json::from_slice(&fs::read(&refined).unwrap()).unwrap();
    assert_eq!(set["proposals"][1]["op"], "remove");
    assert_eq!(set["proposals"][1]["basis"], json!(["R02"]));
    assert_eq!(set["proposals"][1]["needs"], json!([1]));
    // 案 2 だけ採ると、R02 が入らないまま R01 が消えるので、採らせない。
    let alone = env
        .jr()
        .args(["rules", "adopt"])
        .arg(&refined)
        .args(["--pick", "2"])
        .output()
        .unwrap();
    assert!(!alone.status.success());
    assert!(String::from_utf8_lossy(&alone.stderr).contains("案 1 も採ってください"));
    let rules: Value = serde_json::from_slice(
        &fs::read(env.path("data/ja-readability/rules/rules.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(rules["rules"].as_array().unwrap().len(), 1);
    // 案 1 と 2 を一緒に採れば、通る。
    let both = env
        .jr()
        .args(["rules", "adopt"])
        .arg(&refined)
        .args(["--pick", "1,2"])
        .output()
        .unwrap();
    assert_eq!(both.status.code(), Some(0), "{both:?}");
    let rules: Value = serde_json::from_slice(
        &fs::read(env.path("data/ja-readability/rules/rules.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(rules["rules"][0]["id"], "R02");
    assert_eq!(rules["rules"].as_array().unwrap().len(), 1);
}

#[test]
fn adopt_all_drops_one_proposal_at_a_time_so_independent_ones_stay() {
    let env = Env::new();
    let rules_file = env.path("example-rules.json");
    fs::write(
        &rules_file,
        json!({"version":1,"budget":{"maxRules":6,"maxChars":4000},"rules":[
            {"id":"R01","title":"指示語は名前で書く","instead":"指す物の名前を書く。",
             "reason":"指す先を探し直さずに済む。","bad":"上記を直した。","good":"parseDate を直した。"},
            {"id":"R02","title":"カタカナ語は訳さない","instead":"定着した語はカタカナで書く。",
             "reason":"訳すと読み手が戸惑う。","bad":"種を決める。","good":"シードを決める。","pinned":true}
        ]})
        .to_string(),
    )
    .unwrap();
    assert!(
        env.jr()
            .args(["rules", "init", "--from"])
            .arg(&rules_file)
            .output()
            .unwrap()
            .status
            .success()
    );
    let draft = |title: &str| {
        json!({"title": title, "instead": "動詞で書く。", "reason": "名詞だけでは分からない。",
               "bad": "- 日付の修正", "good": "- 日付を直した。", "check": "llm"})
    };
    let set = env.path("p.json");
    fs::write(
        &set,
        json!({"version": 1, "baseRulesVersion": 1, "createdAt": "2026-01-01T00:00:00+09:00",
            "proposals": [
                {"op": "merge", "targets": ["R01", "R02"], "rule": draft("まとめた"), "why": "重なる",
                 "from": ["2026-01-02-0001"], "tags": []},
                {"op": "rewrite", "targets": ["R01"], "rule": draft("言い換えた"), "why": "別の指摘から",
                 "from": ["2026-01-02-0002"], "tags": []}
            ]})
        .to_string(),
    )
    .unwrap();
    // 案 1(固定をまとめる。理由なし)を外すと、案 2 の R01 は固定でなくなるので、案 2 は採る。
    let adopted = env
        .jr()
        .args(["rules", "adopt"])
        .arg(&set)
        .arg("--all")
        .output()
        .unwrap();
    assert_eq!(adopted.status.code(), Some(0), "{adopted:?}");
    assert!(String::from_utf8_lossy(&adopted.stderr).contains("案 [1]"));
    let rules: Value = serde_json::from_slice(
        &fs::read(env.path("data/ja-readability/rules/rules.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(rules["rules"][0]["title"], "言い換えた");
    assert_eq!(rules["rules"].as_array().unwrap().len(), 2);
}
