use anyhow::Result;
use ja_readability_core::check::{self, Check, TEXTLINT_TIMEOUT};
use ja_readability_core::config::Config;
use ja_readability_core::dirs::Dirs;
use ja_readability_core::finding::Findings;
use ja_readability_core::judge::Judge;
use ja_readability_core::matrix::{self, MatrixReport};
use ja_readability_core::proc::{CancelHandle, Runner};
use ja_readability_core::rules::Rules;

pub(crate) struct Report {
    pub rules: Rules,
    pub matrix: MatrixReport,
}

pub(crate) fn load(dirs: &Dirs, cancel: &CancelHandle) -> Result<Option<Report>> {
    let Some(rules) = Rules::load(dirs)? else {
        return Ok(None);
    };
    let matrix = evaluate(dirs, &rules, Some(cancel), None)?;
    Ok(Some(Report { rules, matrix }))
}

pub(crate) fn evaluate(
    dirs: &Dirs,
    rules: &Rules,
    cancel: Option<&CancelHandle>,
    judge: Option<&mut Judge>,
) -> Result<MatrixReport> {
    rules.validate()?;
    evaluate_unvalidated(dirs, rules, cancel, judge)
}

/// `validate` を通らないルール(案を当てた、上限を超えた状態など)も試験する。
pub(crate) fn evaluate_unvalidated(
    dirs: &Dirs,
    rules: &Rules,
    cancel: Option<&CancelHandle>,
    judge: Option<&mut Judge>,
) -> Result<MatrixReport> {
    let config = Config::load(dirs)?;
    let path = std::env::var_os("PATH");
    let textlint = std::env::var_os("JR_TEXTLINT");
    let runner = Runner::with(
        path.as_deref(),
        std::slice::from_ref(&dirs.cache),
        dirs.data.clone(),
        None,
    );
    let rules_dir = dirs.rules();
    let context = check::Context {
        config: &config.checks,
        runner: &runner,
        rules_dir: &rules_dir,
        textlint: textlint.as_deref(),
        timeout: TEXTLINT_TIMEOUT,
        cancel,
    };
    let findings = Findings::new(dirs);
    let mut judge = judge;
    if let Some(judge) = judge.as_deref_mut() {
        judge.prepare(rules, &matrix::llm_inputs(rules, &findings));
    }
    Ok(matrix::run(rules, &findings, |rule, check, text| {
        match (check, judge.as_deref()) {
            (Check::Llm, Some(judge)) => judge.outcome(rule, text),
            _ => check::run(check, text, &context),
        }
    }))
}
