use anyhow::Result;
use ja_readability_core::check::{self, TEXTLINT_TIMEOUT};
use ja_readability_core::config::Config;
use ja_readability_core::dirs::Dirs;
use ja_readability_core::finding::Findings;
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
    let matrix = evaluate(dirs, &rules, Some(cancel))?;
    Ok(Some(Report { rules, matrix }))
}

pub(crate) fn evaluate(
    dirs: &Dirs,
    rules: &Rules,
    cancel: Option<&CancelHandle>,
) -> Result<MatrixReport> {
    rules.validate()?;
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
    Ok(matrix::run(rules, &Findings::new(dirs), |check, text| {
        check::run(check, text, &context)
    }))
}
