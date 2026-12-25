//! ルールの取り込みの流れ(案づくり・整える段・採る案の決め方・保存)。CLI と画面が同じ処理を使う。
use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use ja_readability_core::claude_cli::ClaudeCli;
use ja_readability_core::dirs::Dirs;
use ja_readability_core::export::{self, Plan};
use ja_readability_core::finding::{Finding, Findings};
use ja_readability_core::import::{self, Op, Proposal, ProposalSet};
use ja_readability_core::judge::{Judge, JudgePlan};
use ja_readability_core::matrix::{self, CheckStatus};
use ja_readability_core::proc::CancelHandle;
use ja_readability_core::refine as r;
use ja_readability_core::rules::Rules;

/// 指摘ごとの案づくりの結果。
pub struct Drafted {
    pub set: ProposalSet,
    /// 案が 1 つも無かった指摘。
    pub empty: Vec<String>,
    /// 当てられない案を捨てた理由(指摘 id, 理由)。
    pub dropped: Vec<(String, String)>,
    /// 案を作れなかった指摘(指摘 id, 理由)。
    pub failed: Vec<(String, String)>,
}

/// 確定した指摘から案を作る(claude を指摘の数だけ呼ぶ)。
pub fn draft(
    dirs: &Dirs,
    rules: &Rules,
    findings: &[Finding],
    cancel: &CancelHandle,
) -> Result<Drafted> {
    let cli = ClaudeCli::from_dirs(dirs).context("claude を起動できません")?;
    let results = import::draft_all(&cli, rules, findings, cancel);
    let mut drafted = Drafted {
        set: ProposalSet {
            version: import::SET_VERSION,
            base_rules_version: rules.version,
            created_at: Local::now().to_rfc3339(),
            proposals: Vec::new(),
            refined: None,
        },
        empty: Vec::new(),
        dropped: Vec::new(),
        failed: Vec::new(),
    };
    for (id, result) in results {
        match result {
            Ok(draft) => {
                for reason in draft.dropped {
                    drafted.dropped.push((id.clone(), reason));
                }
                if draft.proposals.is_empty() {
                    drafted.empty.push(id);
                }
                drafted.set.proposals.extend(draft.proposals);
            }
            Err(error) => drafted.failed.push((id, error.to_string())),
        }
    }
    Ok(drafted)
}

/// 整える段の結果。
pub struct Refined {
    pub set: ProposalSet,
    /// 整える段の案を足す前の、案の数(これより後ろが整える段の案)。
    pub existing: usize,
    /// LLM の判定を流すとき(まだ流していないとき)の呼び出しの数。LLM のルールが無ければ None。
    pub judge_plan: Option<JudgePlan>,
}

/// 案を当てたルール全体を整える。`log` には経過(標準エラーに出す文)を渡す。
/// 形・ぶつかりの確かめは機械で、`judge` なら LLM のルールも判定し、`use_llm` なら整える案を LLM に出させる。
pub fn refine(
    dirs: &Dirs,
    rules: &Rules,
    set: &ProposalSet,
    judge: bool,
    use_llm: bool,
    cancel: Option<&CancelHandle>,
    log: &mut dyn FnMut(&str),
) -> Result<Refined> {
    let findings = Findings::new(dirs);
    let sim = r::simulate(rules, &set.proposals);
    let mut notes = sim.notes.clone();
    let llm_rules = !matrix::llm_inputs(&sim.after, &findings).is_empty();
    let judge_cli = ClaudeCli::from_dirs(dirs)
        .map_err(anyhow::Error::from)
        .and_then(|cli| Judge::new(cli, Some(dirs.cache.join("judgements.json"))))
        .map(|judge| match cancel {
            Some(cancel) => judge.cancel(cancel.clone()),
            None => judge,
        });
    let mut judge_plan = None;
    let mut judge_state = None;
    match judge_cli {
        Ok(judge_ready) => {
            let plan = judge_ready.plan(&sim.after, &matrix::llm_inputs(&sim.after, &findings));
            if judge {
                log(&format!(
                    "LLM の判定: claude を {} 回呼ぶ(本文 {} 件。控えにある {} 件は聞かない)",
                    plan.calls, plan.pending, plan.cached
                ));
                judge_state = Some(judge_ready);
            } else if llm_rules {
                judge_plan = Some(plan);
            }
        }
        Err(error) if judge => {
            log(&format!(
                "警告: LLM の判定を流せません: {}",
                format!("{error:#}").escape_debug()
            ));
            notes.push(format!("LLM の判定を流せなかった({error:#})"));
        }
        Err(_) => {}
    }
    let report =
        crate::checks::evaluate_unvalidated(dirs, &sim.after, cancel, judge_state.as_mut())?;
    // 判定できなかった LLM のルールがあれば、判定を流したことにしない。
    let unjudged: Vec<String> = report
        .rules
        .iter()
        .filter(|row| row.check.as_deref() == Some("llm") && row.status == CheckStatus::Unavailable)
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
        log(&note.escape_debug().to_string());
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
    let cli = if use_llm {
        match ClaudeCli::from_dirs(dirs) {
            Ok(cli) => Some(cli),
            Err(error) => {
                // 機械の確かめは、claude が無くても結果に残す。
                log(&format!(
                    "整える案を作れなかった: {}",
                    error.to_string().escape_debug()
                ));
                notes.push(format!("整える案を作れなかった({error})"));
                None
            }
        }
    } else {
        None
    };
    if let Some(cli) = cli {
        log("整える案: claude を 1 回呼ぶ");
        let mut request = r::RefineRequest::new(
            &sim.after,
            &sim.changed_by,
            &refinement.conflicts,
            &refinement.warnings,
        );
        request.base = proposals.len();
        if let Some(cancel) = cancel {
            request.cancel = cancel.clone();
        }
        match cli.refine_proposals(&request, &sim.changed_by) {
            Ok(draft) => {
                for reason in &draft.dropped {
                    log(&format!(
                        "当てられない整える案を捨てた({})",
                        reason.escape_debug()
                    ));
                    notes.push(format!("整える案を捨てた({reason})"));
                }
                proposals.extend(draft.proposals);
            }
            Err(error) => {
                log(&format!(
                    "整える案を作れなかった: {}",
                    error.to_string().escape_debug()
                ));
                notes.push(format!("整える案を作れなかった({error})"));
            }
        }
    }
    refinement.notes = notes;
    Ok(Refined {
        set: ProposalSet {
            proposals,
            refined: Some(refinement),
            version: set.version,
            base_rules_version: set.base_rules_version,
            created_at: set.created_at.clone(),
        },
        existing,
        judge_plan,
    })
}

/// 理由を付けない状態で採る案(落とす案と、固定のルールを変える案、それらを前提にする案は外す)と、
/// 外した案。外すと、あとの案の「固定か」も前提も変わるので、動かなくなるまで 1 件ずつ外す。
pub fn default_picks(
    rules: &Rules,
    set: &ProposalSet,
    reasons: &HashMap<usize, String>,
) -> (Vec<usize>, Vec<usize>) {
    let mut held: Vec<usize> = (1..=set.proposals.len())
        .filter(|n| set.proposals[n - 1].op == Op::Remove)
        .collect();
    let mut rest: Vec<usize> = (1..=set.proposals.len())
        .filter(|n| !held.contains(n))
        .collect();
    loop {
        let proposals: Vec<&Proposal> = rest.iter().map(|n| &set.proposals[n - 1]).collect();
        let flags = import::pinned_flags(rules, &proposals);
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
        let Some(&first) = next.first() else {
            break;
        };
        rest.retain(|n| *n != first);
        held.push(first);
    }
    held.sort_unstable();
    (rest, held)
}

/// 固定のルールを変えた理由の記録を付ける案(番号, 案, 理由)。
pub type Logged<'a> = (usize, &'a Proposal, &'a str);

pub struct Committed {
    pub backup: Option<PathBuf>,
    /// rules.json は置き換えたが、固定のルールの理由を書けなかったときの誤り。
    pub log_error: Option<anyhow::Error>,
}

/// 採った案を当てた `next` を rules.json に置く。読んだ版(`base_version`)から変わっていれば置かない。
/// 理由の記録を書けることを置き換える前に確かめ、置き換えた直後に書く。
pub fn commit(
    dirs: &Dirs,
    base_version: u32,
    next: &Rules,
    logged: &[Logged<'_>],
    now: DateTime<Local>,
) -> Result<Committed> {
    let log = if logged.is_empty() {
        None
    } else {
        Some(import::open_pinned_log(dirs).context("rules/changes.jsonl を開けません")?)
    };
    let backup = next.replace_expecting(dirs, now, Some(base_version))?;
    let log_error = log.as_ref().and_then(|log| {
        import::write_pinned_log(log, next.version, now, logged)
            .with_context(|| {
                "rules.json は更新しましたが、固定のルールを変えた理由を changes.jsonl に書けませんでした。手で追記してください"
            })
            .err()
    });
    Ok(Committed { backup, log_error })
}

/// 書き出しの計画。書き出し先は、`--claude-dir` を省いた `jr rules export` と同じ。
pub fn export_plan(dirs: &Dirs, rules: &Rules, target: Option<&ExportTarget>) -> Result<Plan> {
    match target {
        Some(target) => export::plan_with_default(
            rules,
            &target.claude_dir,
            dirs,
            target.home.as_deref(),
            Some(&target.claude_dir),
        ),
        None => {
            let claude_dir = crate::claude_config_dir()?;
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .filter(|path| path.is_absolute());
            export::plan_with_default(rules, &claude_dir, dirs, home.as_deref(), Some(&claude_dir))
        }
    }
}

#[derive(Clone, Debug)]
pub struct ExportTarget {
    pub claude_dir: PathBuf,
    pub home: Option<PathBuf>,
}

/// 画面で採る案の選びを、前提の案とつないで動かす。採るなら前提の案も採り、外すならそれを前提にする案も外す。
pub fn toggle(set: &ProposalSet, picked: &mut [bool], n: usize, on: bool) {
    if n == 0 || n > picked.len() {
        return;
    }
    picked[n - 1] = on;
    let count = picked.len();
    let known = |need: &usize| (1..=count).contains(need);
    loop {
        let mut changed = false;
        for index in 0..picked.len() {
            let needs = &set.proposals[index].needs;
            if on && picked[index] {
                for need in needs.iter().filter(|need| known(need)) {
                    if !picked[need - 1] {
                        picked[need - 1] = true;
                        changed = true;
                    }
                }
            }
            if !on && picked[index] && needs.iter().any(|need| known(need) && !picked[need - 1]) {
                picked[index] = false;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_with_needs(needs: &[Vec<usize>]) -> ProposalSet {
        let proposal = |needs: &Vec<usize>| Proposal {
            op: Op::Add,
            targets: Vec::new(),
            rule: None,
            example: None,
            why: "試験".into(),
            from: Vec::new(),
            tags: Vec::new(),
            id: None,
            needs: needs.clone(),
            basis: Vec::new(),
            refine: false,
        };
        ProposalSet {
            version: import::SET_VERSION,
            base_rules_version: 1,
            created_at: String::new(),
            proposals: needs.iter().map(proposal).collect(),
            refined: None,
        }
    }

    #[test]
    fn picking_takes_the_proposals_it_needs_and_dropping_drops_the_ones_that_need_it() {
        // 3 は 2 が、2 は 1 が作ったルールが前提。4 は独立。
        let set = set_with_needs(&[vec![], vec![1], vec![2], vec![]]);
        let mut picked = vec![false; 4];
        toggle(&set, &mut picked, 3, true);
        assert_eq!(picked, [true, true, true, false]);
        toggle(&set, &mut picked, 4, true);
        toggle(&set, &mut picked, 1, false);
        assert_eq!(picked, [false, false, false, true]);
        // 範囲外の番号は何もしない。
        toggle(&set, &mut picked, 0, true);
        toggle(&set, &mut picked, 9, true);
        assert_eq!(picked, [false, false, false, true]);
    }
}
