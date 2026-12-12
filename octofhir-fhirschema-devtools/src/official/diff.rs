//! Offline, order-independent comparison of two reports on the same set of
//! checks. A newly skipped check cannot make the regression gate pass.
use super::{CaseReport, Report, Totals};
use anyhow::{Context, Result, ensure};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, clap::Subcommand)]
pub(super) enum Command {
    /// Inspect two existing JSON reports without downloading the suite.
    Compare {
        before: PathBuf,
        after: PathBuf,
        /// Print structured JSON to stdout.
        #[arg(long)]
        json: bool,
        /// Fail if any matching verdict regressed or an executed check was lost.
        #[arg(long)]
        fail_on_regression: bool,
    },
}

#[derive(Debug, Eq, PartialEq, PartialOrd, Ord, Serialize, Clone, Copy)]
struct Key<'a> {
    module: &'a str,
    version: &'a str,
    step: &'a str,
    name: &'a str,
    file: &'a str,
}

#[derive(Default, Serialize)]
struct Changes<'a> {
    compared_in_both: usize,
    skipped_in_both: usize,
    improved: Vec<Key<'a>>,
    regressed: Vec<Key<'a>>,
    newly_skipped: Vec<Key<'a>>,
    newly_compared: Vec<Key<'a>>,
}

impl Changes<'_> {
    fn passed(&self) -> bool {
        self.regressed.is_empty() && self.newly_skipped.is_empty()
    }
}

fn read(path: &Path) -> Result<Report> {
    let bytes = std::fs::read(path).with_context(|| format!("read {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))
}

fn index(report: &Report) -> Result<BTreeMap<Key<'_>, &CaseReport>> {
    let mut checks = BTreeMap::new();
    let mut totals = Totals::default();
    for c in &report.cases {
        let key = Key {
            module: &c.module,
            version: &c.version,
            step: &c.step,
            name: &c.name,
            file: &c.file,
        };
        ensure!(checks.insert(key, c).is_none(), "duplicate check {key:?}");
        ensure!(
            c.expected_valid == (c.expected_errors == 0),
            "inconsistent Java outcome for {key:?}"
        );
        ensure!(
            c.actual_valid.is_some() != c.skip_reason.is_some()
                && c.actual_valid.is_none_or(|ok| ok == (c.error_count == 0)),
            "inconsistent result for {key:?}"
        );
        totals.record(c);
    }
    ensure!(
        totals.compared > 0 && totals == report.totals,
        "invalid or empty report totals"
    );
    Ok(checks)
}

fn compare<'a>(before: &'a Report, after: &'a Report) -> Result<Changes<'a>> {
    ensure!(before.revision == after.revision, "corpus revisions differ");
    ensure!(
        before.runner == after.runner
            && before.octofhir_profile_mode == after.octofhir_profile_mode
            && before.terminology == after.terminology,
        "runner settings differ"
    );
    ensure!(
        before.module_filter == after.module_filter
            && before.max_tests == after.max_tests
            && before.excluded == after.excluded
            && before.manifest_cases == after.manifest_cases
            && before.manifest_runs == after.manifest_runs,
        "manifest or selection differs"
    );
    let old = index(before)?;
    let new = index(after)?;
    ensure!(old.len() == new.len(), "different check counts");
    let mut delta = Changes::default();
    for (key, previous) in old {
        let current = new
            .get(&key)
            .with_context(|| format!("missing check {key:?}"))?;
        ensure!(
            previous.expected_errors == current.expected_errors,
            "Java outcome changed for {key:?}"
        );
        match (previous.actual_valid, current.actual_valid) {
            (None, None) => delta.skipped_in_both += 1,
            (None, Some(_)) => delta.newly_compared.push(key),
            (Some(_), None) => delta.newly_skipped.push(key),
            (Some(a), Some(b)) => {
                delta.compared_in_both += 1;
                if a != b {
                    if b == current.expected_valid {
                        delta.improved.push(key);
                    } else {
                        delta.regressed.push(key);
                    }
                }
            }
        }
    }
    Ok(delta)
}

impl Command {
    pub(super) fn run(self) -> Result<()> {
        let Self::Compare {
            before,
            after,
            json,
            fail_on_regression,
        } = self;
        let (old, new) = (read(&before)?, read(&after)?);
        let diff = compare(&old, &new)?;
        if json {
            println!("{}", serde_json::to_string_pretty(&diff)?);
        } else {
            println!(
                "{} compared in both, {} skipped in both",
                diff.compared_in_both, diff.skipped_in_both
            );
            for (title, cases) in [
                ("improved", &diff.improved),
                ("regressed", &diff.regressed),
                ("newly skipped", &diff.newly_skipped),
                ("newly compared", &diff.newly_compared),
            ] {
                println!("{} {title}", cases.len());
                for c in cases {
                    println!(
                        "  {} {} {} {} ({})",
                        c.version, c.module, c.step, c.name, c.file
                    );
                }
            }
        }
        ensure!(
            !fail_on_regression || diff.passed(),
            "previously matching verdicts regressed or checks stopped running"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn case(name: &str, actual: Option<bool>) -> CaseReport {
        CaseReport {
            name: name.to_owned(),
            file: format!("{name}.json"),
            module: "example".into(),
            version: "r5".into(),
            step: "base".into(),
            expected_errors: 0,
            expected_valid: true,
            actual_valid: actual,
            skip_reason: actual.is_none().then(|| "unresolved".into()),
            schema_names: vec![],
            error_count: usize::from(actual == Some(false)),
            errors: vec![],
            elapsed_ms: 0.,
        }
    }
    fn sample(cases: Vec<CaseReport>) -> Report {
        let mut totals = Totals::default();
        for c in &cases {
            totals.record(c);
        }
        Report {
            revision: "pinned".into(),
            suite_url: String::new(),
            runner: super::super::OctofhirRunner::Library,
            octofhir_profile_mode: super::super::OctofhirProfileMode::ResourceType,
            terminology: false,
            module_filter: None,
            max_tests: None,
            manifest_cases: cases.len(),
            manifest_runs: cases.len(),
            excluded: BTreeMap::new(),
            totals,
            by_version: BTreeMap::new(),
            by_step: BTreeMap::new(),
            by_suite: BTreeMap::new(),
            elapsed_ms: 0.,
            cases,
        }
    }
    #[test]
    fn stable_total_cannot_hide_regressions_or_lost_checks() {
        let old = sample(vec![
            case("a", Some(true)),
            case("b", Some(false)),
            case("c", None),
            case("d", Some(true)),
        ]);
        let new = sample(vec![
            case("d", None),
            case("a", Some(false)),
            case("b", Some(true)),
            case("c", Some(true)),
        ]);
        assert_eq!(old.totals, new.totals);
        let delta = compare(&old, &new).unwrap();
        assert!(!delta.passed());
        assert_eq!(delta.compared_in_both, 2);
        assert_eq!(delta.improved[0].name, "b");
        assert_eq!(delta.regressed[0].name, "a");
        assert_eq!(delta.newly_compared[0].name, "c");
        assert_eq!(delta.newly_skipped[0].name, "d");
    }
    #[test]
    fn reject_drift_and_duplicate_rows_but_allow_reordering() {
        let original = sample(vec![case("a", Some(true)), case("b", Some(false))]);
        let mut next = sample(vec![case("b", Some(false)), case("a", Some(true))]);
        assert!(compare(&original, &next).unwrap().passed());
        next.revision.push('2');
        assert!(compare(&original, &next).is_err());
        next.revision.pop();
        next.terminology = true;
        assert!(compare(&original, &next).is_err());
        next.terminology = false;
        next.cases[1] = case("b", Some(true));
        assert!(compare(&original, &next).is_err());
        next.cases[1] = case("c", Some(true));
        assert!(compare(&original, &next).is_err());
        next.cases[1] = case("a", Some(true));
        next.cases[1].expected_valid = false;
        next.cases[1].expected_errors = 1;
        next.totals = Totals::default();
        for c in &next.cases {
            next.totals.record(c);
        }
        assert!(compare(&original, &next).is_err());
    }
}
