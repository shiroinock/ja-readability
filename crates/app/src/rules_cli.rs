use std::io::{self, BufRead, BufReader, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use chrono::{DateTime, Local};
use clap::{Subcommand, ValueEnum};
use ja_readability_core::claude_cli::ClaudeCli;
use ja_readability_core::dirs::Dirs;
use ja_readability_core::export::{self, Applied, ImportAction, MarkdownAction};
use ja_readability_core::finding::{Findings, Status};
use ja_readability_core::import::{self, Proposal, ProposalSet};
use ja_readability_core::judge::Judge;
use ja_readability_core::matrix::{self, CheckStatus, MatrixReport};
use ja_readability_core::proc::CancelHandle;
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
    /// ルールと確定した指摘から作った例を検査する。
    Test {
        #[arg(long, value_enum, default_value = "text")]
        format: TestFormat,
        /// LLM のルールも判定する(claude を呼ぶ)。呼び出しの数を先に標準エラーに出す。
        #[arg(long)]
        judge: bool,
    },
    /// 確定した指摘から、ルールの案を作る(claude を呼ぶ)。案は `--out` のファイルに書く。
    Draft {
        /// 取り込む指摘の id(複数可)。
        #[arg(long = "finding", value_name = "ID")]
        findings: Vec<String>,
        /// まだ取り込んでいない確定した指摘をすべて取り込む。
        #[arg(long, conflicts_with = "findings")]
        all: bool,
        #[arg(long, value_name = "FILE")]
        out: PathBuf,
    },
    /// `draft` が書いた案から、採るものを rules.json に当てる(版を 1 つ上げ、元をバックアップする)。
    Adopt {
        proposals: PathBuf,
        /// 採る案の番号(1 から。複数可)。
        #[arg(long, value_name = "N", value_delimiter = ',')]
        pick: Vec<usize>,
        /// すべて採る(落とす案と、理由の無い固定のルールを変える案は採らない)。
        #[arg(long, conflicts_with = "pick")]
        all: bool,
        /// 固定のルールを変える案を採る理由。`番号=理由` の形で、案ごとに指定する。
        #[arg(long = "reason", value_name = "N=理由")]
        reasons: Vec<String>,
    },
    /// `draft` の案を、案を当てたルール全体で整える(形・ぶつかりの確かめと、まとめる・言い換える案)。
    Refine {
        proposals: PathBuf,
        #[arg(long, value_name = "FILE")]
        out: PathBuf,
        /// LLM のルールの判定も流して、ぶつかりを見る(claude を呼ぶ)。
        #[arg(long)]
        judge: bool,
        /// LLM に整える案を出させない(機械の確かめだけ)。
        #[arg(long)]
        no_llm: bool,
    },
    /// 差分を確認し、Claude Code の設定フォルダーにルールを書き出す。
    Export {
        #[arg(long, value_name = "DIR")]
        claude_dir: Option<PathBuf>,
        /// 差分を表示し、確認の入力を省く。
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Clone, Copy, ValueEnum)]
pub enum TestFormat {
    Text,
    Json,
}

pub fn run(command: Command, dirs: &Dirs) -> Result<()> {
    let input = io::stdin();
    let error = io::stderr();
    let interactive = input.is_terminal() && error.is_terminal();
    let mut output = io::stdout().lock();
    match command {
        Command::Init { from, force } => init(dirs, &from, force, Local::now(), &mut output),
        Command::Check => check(dirs, &mut output),
        Command::Test { format, judge } => test_examples(dirs, format, judge, &mut output),
        Command::Draft { findings, all, out } => draft(dirs, &findings, all, &out, &mut output),
        Command::Adopt {
            proposals,
            pick,
            all,
            reasons,
        } => adopt(
            dirs,
            &proposals,
            &pick,
            all,
            &reasons,
            Local::now(),
            &mut output,
        ),
        Command::Refine {
            proposals,
            out,
            judge,
            no_llm,
        } => refine(dirs, &proposals, &out, judge, no_llm, &mut output),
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

fn draft(
    dirs: &Dirs,
    ids: &[String],
    all: bool,
    out: &Path,
    output: &mut impl Write,
) -> Result<()> {
    let rules = load(dirs)?;
    let store = Findings::new(dirs);
    let findings = if all {
        import::importable(&store, &rules)?
    } else {
        ensure!(!ids.is_empty(), "--finding か --all を指定してください");
        let mut seen = std::collections::HashSet::new();
        ids.iter()
            .filter(|id| seen.insert(id.as_str()))
            .map(|id| {
                let finding = store.load(id)?;
                ensure!(
                    finding.status == Status::Confirmed,
                    "指摘 {id} は確定していません"
                );
                Ok(finding)
            })
            .collect::<Result<Vec<_>>>()?
    };
    ensure!(!findings.is_empty(), "取り込む指摘がありません");
    ensure!(
        !same_file(out, &dirs.rules_file()),
        "--out に rules.json は指定できません(別のファイルを指定してください)"
    );
    let cli = ClaudeCli::from_dirs(dirs).context("claude を起動できません")?;
    eprintln!("jr: ルールの案: claude を {} 回呼ぶ", findings.len());
    let results = import::draft_all(&cli, &rules, &findings, &CancelHandle::default());
    let mut set = ProposalSet {
        version: import::SET_VERSION,
        base_rules_version: rules.version,
        created_at: Local::now().to_rfc3339(),
        proposals: Vec::new(),
        refined: None,
    };
    let mut failed = 0;
    for (id, result) in results {
        match result {
            Ok(draft) => {
                for reason in &draft.dropped {
                    eprintln!(
                        "jr: 指摘 {id}: 当てられない案を捨てた({})",
                        reason.escape_debug()
                    );
                }
                if draft.proposals.is_empty() {
                    writeln!(output, "指摘 {id}: 案なし")?;
                }
                set.proposals.extend(draft.proposals);
            }
            Err(error) => {
                failed += 1;
                eprintln!(
                    "jr: 指摘 {id}: 案を作れなかった: {}",
                    error.to_string().escape_debug()
                );
            }
        }
    }
    if set.proposals.is_empty() {
        // 前の案のファイルを、空で上書きしない。
        ensure!(failed == 0, "案を作れなかった指摘が {failed} 件あります");
        writeln!(output, "案はありませんでした(ファイルは書いていません)")?;
        return Ok(());
    }
    let mut json = serde_json::to_vec_pretty(&set)?;
    json.push(b'\n');
    import::write_json_atomic(out, &json)
        .with_context(|| format!("{} に書けません", out.display()))?;
    let proposals: Vec<&Proposal> = set.proposals.iter().collect();
    let flags = import::pinned_flags(&rules, &proposals);
    for (index, proposal) in set.proposals.iter().enumerate() {
        write_proposal(output, index + 1, proposal, flags[index])?;
    }
    writeln!(
        output,
        "案 {} 件を {} に書いた。採るには `jr rules adopt {} --pick <番号>`(`--all` で全部)",
        set.proposals.len(),
        out.display(),
        out.display()
    )?;
    ensure!(failed == 0, "案を作れなかった指摘が {failed} 件あります");
    Ok(())
}

/// 同じファイルを指すか(まだ無いファイルは、親の実体と名前で比べる)。
fn same_file(a: &Path, b: &Path) -> bool {
    let resolve = |path: &Path| -> Option<PathBuf> {
        let path = std::path::absolute(path).ok()?;
        match path.canonicalize() {
            Ok(real) => Some(real),
            Err(_) => Some(path.parent()?.canonicalize().ok()?.join(path.file_name()?)),
        }
    };
    matches!((resolve(a), resolve(b)), (Some(a), Some(b)) if a == b)
}

fn write_proposal(
    output: &mut impl Write,
    n: usize,
    proposal: &Proposal,
    pinned: bool,
) -> Result<()> {
    // 案の文字は LLM が作るので、制御文字で画面を書き換えられないよう、すべて escape して出す。
    let show = |text: &str| text.escape_debug().to_string();
    write!(output, "{n}. {}", proposal.op.label())?;
    if !proposal.targets.is_empty() {
        write!(output, " {}", show(&proposal.targets.join("・")))?;
    }
    if let Some(rule) = &proposal.rule {
        if matches!(proposal.op, import::Op::Merge | import::Op::Rewrite) {
            write!(output, " 「{}」(検査は今のまま)", show(&rule.title))?;
        } else {
            write!(output, " 「{}」(検査 {})", show(&rule.title), rule.check)?;
        }
    }
    writeln!(output, "  指摘 {}", show(&proposal.from.join("・")))?;
    if pinned {
        writeln!(
            output,
            "   ※固定のルールを変える案です。採るには `--reason {n}=理由` が要ります"
        )?;
    }
    if !proposal.basis.is_empty() {
        writeln!(
            output,
            "   頼るルール: {}",
            show(&proposal.basis.join("・"))
        )?;
    }
    if !proposal.needs.is_empty() {
        writeln!(output, "   前提の案: {:?}", proposal.needs)?;
    }
    writeln!(output, "   理由: {}", show(&proposal.why))?;
    if let Some(rule) = &proposal.rule {
        writeln!(output, "   代わりに: {}", show(&rule.instead))?;
        writeln!(output, "   理由の一文: {}", show(&rule.reason))?;
        writeln!(output, "   悪い例: {}", show(&rule.bad))?;
        writeln!(output, "   良い例: {}", show(&rule.good))?;
    }
    if let Some(example) = &proposal.example {
        writeln!(output, "   試験の悪い例: {}", show(&example.bad))?;
        writeln!(output, "   試験の良い例: {}", show(&example.good))?;
    }
    Ok(())
}

fn read_set(file: &Path) -> Result<ProposalSet> {
    let bytes = std::fs::read(file).with_context(|| format!("{} を読めません", file.display()))?;
    let set: ProposalSet = serde_json::from_slice(&bytes)
        .with_context(|| format!("{} の案を読めません", file.display()))?;
    ensure!(set.version == import::SET_VERSION, "案の版が合いません");
    Ok(set)
}

fn parse_reasons(
    reasons: &[String],
    count: usize,
) -> Result<std::collections::HashMap<usize, String>> {
    let mut map = std::collections::HashMap::new();
    for item in reasons {
        let (number, reason) = item
            .split_once('=')
            .with_context(|| format!("--reason は `番号=理由` の形で指定してください({item})"))?;
        let number: usize = number
            .trim()
            .parse()
            .with_context(|| format!("--reason の番号を読めません({item})"))?;
        ensure!(
            (1..=count).contains(&number),
            "--reason の案 {number} はありません(1〜{count})"
        );
        ensure!(
            !reason.trim().is_empty(),
            "--reason の案 {number} の理由が空です"
        );
        ensure!(
            map.insert(number, reason.trim().to_owned()).is_none(),
            "--reason の案 {number} が重複しています"
        );
    }
    Ok(map)
}

fn adopt(
    dirs: &Dirs,
    file: &Path,
    pick: &[usize],
    all: bool,
    reasons: &[String],
    now: DateTime<Local>,
    output: &mut impl Write,
) -> Result<()> {
    let set = read_set(file)?;
    let rules = load(dirs)?;
    ensure!(
        set.base_rules_version == rules.version,
        "案を作ったあとに rules.json の版が変わりました(案 {} / いま {})。案を作り直してください",
        set.base_rules_version,
        rules.version
    );
    let reasons = parse_reasons(reasons, set.proposals.len())?;
    let mut numbers: Vec<usize> = if all {
        // 落とす案と、理由の無い固定のルールを変える案は、番号で選んだときだけ採る。
        // 採らない案があると、あとの案の「固定か」も、前提の案も変わるので、動かなくなるまで繰り返す。
        let mut held: Vec<usize> = (1..=set.proposals.len())
            .filter(|n| set.proposals[n - 1].op == import::Op::Remove)
            .collect();
        let mut rest: Vec<usize> = (1..=set.proposals.len())
            .filter(|n| !held.contains(n))
            .collect();
        loop {
            let proposals: Vec<&Proposal> = rest.iter().map(|n| &set.proposals[n - 1]).collect();
            let flags = import::pinned_flags(&rules, &proposals);
            let next: Vec<usize> = rest
                .iter()
                .zip(&flags)
                .filter(|(n, flag)| {
                    (**flag && !reasons.contains_key(*n))
                        || set.proposals[**n - 1]
                            .needs
                            .iter()
                            .any(|need| held.contains(need))
                })
                .map(|(n, _)| *n)
                .collect();
            // 外すと、あとの案の「固定か」が変わるので、いちばん前の 1 件だけを外して、やり直す。
            let Some(&first) = next.first() else {
                break;
            };
            rest.retain(|n| *n != first);
            held.push(first);
        }
        held.sort_unstable();
        if !held.is_empty() {
            eprintln!(
                "jr: --all では、落とす案と、理由の無い固定のルールを変える案を採りません(案 {held:?} は --pick で選びます)"
            );
        }
        ensure!(
            !rest.is_empty(),
            "--all で採れる案がありません(--pick で番号を選んでください)"
        );
        rest
    } else {
        pick.to_vec()
    };
    ensure!(
        !numbers.is_empty(),
        "--pick か --all で採る案を指定してください"
    );
    let mut seen = std::collections::HashSet::new();
    for n in &numbers {
        ensure!(
            (1..=set.proposals.len()).contains(n),
            "案 {n} はありません(1〜{})",
            set.proposals.len()
        );
        ensure!(seen.insert(*n), "案 {n} が重複しています");
    }
    // 整える段の案は、前の案が作ったルールを対象にすることがある。順に当てるので番号順にし、
    // 前の案も採っていることを確かめる。
    numbers.sort_unstable();
    for &n in &numbers {
        for need in &set.proposals[n - 1].needs {
            ensure!(
                seen.contains(need),
                "案 {n} は、案 {need} が作ったルールが対象です(案 {need} も採ってください)"
            );
        }
    }
    let proposals: Vec<&Proposal> = numbers.iter().map(|&n| &set.proposals[n - 1]).collect();
    let flags = import::pinned_flags(&rules, &proposals);
    let pinned_numbers: std::collections::HashSet<usize> = numbers
        .iter()
        .zip(&flags)
        .filter(|(_, flag)| **flag)
        .map(|(n, _)| *n)
        .collect();
    for n in reasons.keys() {
        if all && !seen.contains(n) {
            // `--all` が採らなかった案の理由は、使わない。
            eprintln!("jr: --reason の案 {n} は、--all で採らないので使いません");
            continue;
        }
        ensure!(
            seen.contains(n),
            "--reason の案 {n} は、採る案に入っていません"
        );
        ensure!(
            pinned_numbers.contains(n),
            "--reason の案 {n} は固定のルールを変えないので、理由は要りません"
        );
    }
    let mut picks = Vec::new();
    let mut logged = Vec::new();
    for &n in &numbers {
        let proposal = &set.proposals[n - 1];
        let reason = reasons.get(&n).map(String::as_str);
        if pinned_numbers.contains(&n) {
            let Some(reason) = reason else {
                bail!(
                    "案 {n} は固定のルールを変えます。理由を `--reason {n}=理由` で指定してください"
                );
            };
            logged.push((n, proposal, reason));
        }
        picks.push(import::Pick {
            proposal,
            pinned_reason: reason,
        });
    }
    let next = import::apply_with(&rules, &picks)?;
    // 理由の記録を書けることを、置き換える前に確かめる。
    let log = if logged.is_empty() {
        None
    } else {
        Some(import::open_pinned_log(dirs).context("rules/changes.jsonl を開けません")?)
    };
    let backup = next.replace_expecting(dirs, now, Some(rules.version))?;
    // 画面の出力が途中で閉じても理由が残るよう、置き換えた直後に書く。
    let log_result = log.as_ref().map(|log| {
        import::write_pinned_log(log, next.version, now, &logged).with_context(|| {
            "rules.json は更新しましたが、固定のルールを変えた理由を changes.jsonl に書けませんでした。手で追記してください"
        })
    });
    if let Some(Err(error)) = log_result {
        if let Some(path) = &backup {
            eprintln!("jr: バックアップ: {}", path.display());
        }
        for (n, _, reason) in &logged {
            eprintln!("jr: 追記する理由: 案 {n} = {}", reason.escape_debug());
        }
        return Err(error);
    }
    for &n in &numbers {
        write_proposal(
            output,
            n,
            &set.proposals[n - 1],
            // 採ったあとの要約なので、理由の案内は出さない。
            false,
        )?;
    }
    writeln!(
        output,
        "rules.json を版 {} → {} にした(ルール {} 件)",
        rules.version,
        next.version,
        next.rules.len()
    )?;
    if let Some(path) = backup {
        writeln!(output, "バックアップ: {}", path.display())?;
    }
    if log.is_some() {
        writeln!(
            output,
            "固定のルールを変えた理由を {} に残した",
            dirs.rules().join("changes.jsonl").display()
        )?;
    }
    writeln!(output, "書き出すには `jr rules export`")?;
    Ok(())
}

fn refine(
    dirs: &Dirs,
    file: &Path,
    out: &Path,
    judge: bool,
    no_llm: bool,
    output: &mut impl Write,
) -> Result<()> {
    use ja_readability_core::refine as r;

    let set = read_set(file)?;
    let rules = load(dirs)?;
    ensure!(
        set.base_rules_version == rules.version,
        "案を作ったあとに rules.json の版が変わりました(案 {} / いま {})。案を作り直してください",
        set.base_rules_version,
        rules.version
    );
    ensure!(
        !same_file(out, &dirs.rules_file()),
        "--out に rules.json は指定できません(別のファイルを指定してください)"
    );
    ensure!(
        !same_file(out, file),
        "--out に入力の案のファイルは指定できません(元の案が上書きされます)"
    );
    ensure!(
        set.refined.is_none(),
        "この案はすでに整えてあります(`draft` の案から整えてください)"
    );
    let findings = Findings::new(dirs);
    let sim = r::simulate(&rules, &set.proposals);
    let mut notes = sim.notes.clone();
    let mut judge_state = if judge {
        match ClaudeCli::from_dirs(dirs)
            .map_err(anyhow::Error::from)
            .and_then(|cli| Judge::new(cli, Some(dirs.cache.join("judgements.json"))))
        {
            Ok(judge) => {
                let plan = judge.plan(&sim.after, &matrix::llm_inputs(&sim.after, &findings));
                eprintln!(
                    "jr: LLM の判定: claude を {} 回呼ぶ(本文 {} 件。控えにある {} 件は聞かない)",
                    plan.calls, plan.pending, plan.cached
                );
                Some(judge)
            }
            Err(error) => {
                eprintln!(
                    "jr: 警告: LLM の判定を流せません: {}",
                    format!("{error:#}").escape_debug()
                );
                notes.push(format!("LLM の判定を流せなかった({error:#})"));
                None
            }
        }
    } else {
        None
    };
    let report = crate::checks::evaluate_unvalidated(dirs, &sim.after, None, judge_state.as_mut())?;
    // 判定できなかった LLM のルールがあれば、判定を流したことにしない。
    let unjudged: Vec<String> = report
        .rules
        .iter()
        .filter(|row| {
            row.check.as_deref() == Some("llm")
                && row.status == ja_readability_core::matrix::CheckStatus::Unavailable
        })
        .map(|row| {
            format!(
                "{}({})",
                row.rule_id,
                row.reason.as_deref().unwrap_or("理由不明")
            )
        })
        .collect();
    if !unjudged.is_empty() && judge_state.is_some() {
        let note = format!("LLM のルールを判定できなかった: {}", unjudged.join("、"));
        eprintln!("jr: {}", note.escape_debug());
        notes.push(note);
    }
    let mut refinement = r::refinement(
        &sim.after,
        &report,
        judge_state.is_some() && unjudged.is_empty(),
        Vec::new(),
    );
    let mut proposals = sim.proposals.clone();
    let existing = proposals.len();
    let cli = if no_llm {
        None
    } else {
        match ClaudeCli::from_dirs(dirs) {
            Ok(cli) => Some(cli),
            Err(error) => {
                // 機械の確かめは、claude が無くても結果に残す。
                eprintln!(
                    "jr: 整える案を作れなかった: {}",
                    error.to_string().escape_debug()
                );
                notes.push(format!("整える案を作れなかった({error})"));
                None
            }
        }
    };
    if let Some(cli) = cli {
        eprintln!("jr: 整える案: claude を 1 回呼ぶ");
        let mut request = r::RefineRequest::new(
            &sim.after,
            &sim.changed_by,
            &refinement.conflicts,
            &refinement.warnings,
        );
        request.base = proposals.len();
        match cli.refine_proposals(&request, &sim.changed_by) {
            Ok(draft) => {
                for reason in &draft.dropped {
                    eprintln!(
                        "jr: 当てられない整える案を捨てた({})",
                        reason.escape_debug()
                    );
                    notes.push(format!("整える案を捨てた({reason})"));
                }
                proposals.extend(draft.proposals);
            }
            Err(error) => {
                eprintln!(
                    "jr: 整える案を作れなかった: {}",
                    error.to_string().escape_debug()
                );
                notes.push(format!("整える案を作れなかった({error})"));
            }
        }
    }
    refinement.notes = notes;
    let refined = ProposalSet {
        proposals,
        refined: Some(refinement.clone()),
        ..set
    };
    let mut json = serde_json::to_vec_pretty(&refined)?;
    json.push(b'\n');
    import::write_json_atomic(out, &json)
        .with_context(|| format!("{} に書けません", out.display()))?;

    let usage = &refinement.usage;
    writeln!(
        output,
        "案を当てたあと: ルール {} / {} 件、Markdown {} / {} 字",
        usage.rules, usage.max_rules, usage.chars, usage.max_chars
    )?;
    for warning in &refinement.warnings {
        writeln!(output, "形: {}", warning.escape_debug())?;
    }
    for conflict in &refinement.conflicts {
        writeln!(
            output,
            "ぶつかり: {} の良い例「{}」が {}({})に引っかかる",
            conflict.example_of,
            conflict.text.escape_debug(),
            conflict.rule,
            conflict.check
        )?;
    }
    if !refinement.judged {
        writeln!(
            output,
            "LLM のルールのぶつかりは見ていません(--judge で流します)"
        )?;
    }
    if refinement.other_failures > 0 {
        writeln!(
            output,
            "ぶつかり以外の例の試験の不一致: {} 件(`jr rules test` で確かめます)",
            refinement.other_failures
        )?;
    }
    for note in &refinement.notes {
        writeln!(output, "経過: {}", note.escape_debug())?;
    }
    let proposals: Vec<&Proposal> = refined.proposals.iter().collect();
    let flags = import::pinned_flags(&rules, &proposals);
    for (index, proposal) in refined.proposals.iter().enumerate().skip(existing) {
        write_proposal(output, index + 1, proposal, flags[index])?;
    }
    writeln!(
        output,
        "整える案 {} 件を含めて {} に書いた。採るには `jr rules adopt {} --pick <番号>`",
        refined.proposals.len() - existing,
        out.display(),
        out.display()
    )?;
    Ok(())
}

fn test_examples(
    dirs: &Dirs,
    format: TestFormat,
    judge: bool,
    output: &mut impl Write,
) -> Result<()> {
    let rules = load(dirs)?;
    let llm_inputs = matrix::llm_inputs(&rules, &Findings::new(dirs));
    // LLM のルールが無ければ、claude を探さない。
    let mut judge = if judge && !llm_inputs.is_empty() {
        // claude を起動できなくても、ほかの検査は流す(llm のルールは「検査できず」になる)。
        match ClaudeCli::from_dirs(dirs)
            .map_err(anyhow::Error::from)
            .and_then(|cli| Judge::new(cli, Some(dirs.cache.join("judgements.json"))))
        {
            Ok(judge) => {
                let plan = judge.plan(&rules, &llm_inputs);
                eprintln!(
                    "jr: LLM の判定: claude を {} 回呼ぶ(本文 {} 件。控えにある {} 件は聞かない)",
                    plan.calls, plan.pending, plan.cached
                );
                Some(judge)
            }
            Err(error) => {
                eprintln!(
                    "jr: 警告: LLM の判定を流せません: {}",
                    format!("{error:#}").escape_debug()
                );
                None
            }
        }
    } else {
        None
    };
    let report = crate::checks::evaluate(dirs, &rules, None, judge.as_mut())?;
    match format {
        TestFormat::Text => write_report(output, &report)?,
        TestFormat::Json => {
            serde_json::to_writer_pretty(&mut *output, &report)?;
            writeln!(output)?;
        }
    }
    output.flush()?;
    ensure!(
        report.failures.is_empty(),
        "例の試験で {} 件の不一致がありました",
        report.failures.len()
    );
    Ok(())
}

fn write_report(output: &mut impl Write, report: &MatrixReport) -> Result<()> {
    let verdict = |value| match value {
        Some(true) => "合格",
        Some(false) => "不合格",
        None => "判定なし",
    };
    for row in &report.rules {
        let status = match row.status {
            CheckStatus::Checked => "検査済み",
            CheckStatus::Unchecked | CheckStatus::Unavailable => "検査できず",
            CheckStatus::Unsupported => "未対応",
        };
        write!(
            output,
            "{} {}（{}） 悪い例 {} / 良い例 {} / 指摘の悪い例 {}/{} / 指摘の良い例の誤検出 {} / 精度 {}/{}",
            row.rule_id,
            status,
            row.check.as_deref().unwrap_or("検査なし"),
            verdict(row.own_bad_hit),
            verdict(row.own_good_clean),
            row.finding_bad.hits,
            row.finding_bad.total,
            row.finding_good_false_positives,
            row.accuracy.hits,
            row.accuracy.total
        )?;
        if let Some(reason) = &row.reason {
            write!(
                output,
                "（{}）",
                reason.lines().collect::<Vec<_>>().join(" / ")
            )?;
        }
        writeln!(output)?;
    }
    writeln!(
        output,
        "試験から外した指摘の例 {} 件",
        report.skipped_finding_examples
    )?;
    for failure in &report.failures {
        let example = &report.examples[failure.example];
        let kind = if example.good {
            "良い例"
        } else {
            "悪い例"
        };
        write!(output, "{} の {kind}", example.rule_id)?;
        if let Some(source) = &example.finding {
            write!(
                output,
                "（指摘 {} のコメント {}）",
                source.finding_id, source.comment_id
            )?;
        }
        writeln!(
            output,
            "「{}」/ {}（{}）",
            example.text.escape_debug(),
            failure.rule_id,
            failure.check
        )?;
        if failure.hits.is_empty() {
            writeln!(output, "  悪い例を検出できませんでした")?;
        }
        for hit in &failure.hits {
            writeln!(
                output,
                "  {}..{} バイト {}",
                hit.start, hit.end, hit.message
            )?;
        }
    }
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
