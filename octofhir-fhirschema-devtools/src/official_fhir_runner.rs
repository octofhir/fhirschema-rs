//! Compare OctoFHIR JSON validation with recorded HL7 Java validator outcomes.
//!
//! # Contents
//! Suite selection, independent base/profile runs, and a per-run JSON report.
//!
//! # Invariants
//! Never substitute one step's verdict for another. Only completed checks with
//! recorded Java outcomes contribute to agreement. Report exclusions separately.

#[path = "official/corpus.rs"]
mod corpus;
#[path = "official/diff.rs"]
mod diff;
#[path = "official/engine.rs"]
mod engine;

use anyhow::{Context, Result, bail, ensure};
use clap::{Parser, ValueEnum};
use corpus::{Profile, TestCase, ensure_test_cases, fixture, load_manifest};
use engine::Engine;
use octofhir_fhirschema::validation::{ResourceJsonError, parse_resource_json};
use octofhir_fhirschema::{FhirValidator, FhirVersion, validation::FhirSchemaErrorCode};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

#[derive(Debug, Parser)]
#[command(name = "official-fhir-runner", args_conflicts_with_subcommands = true)]
#[command(about = "Run OctoFHIR against the official FHIR validator test cases")]
struct Args {
    #[command(subcommand)]
    command: Option<diff::Command>,
    #[arg(
        long,
        default_value = "target/official-fhir-runner/fhir-test-cases",
        help = "Cache directory for the extracted FHIR/fhir-test-cases repository"
    )]
    cache_dir: PathBuf,

    #[arg(
        long,
        default_value = "target/official-fhir-runner",
        help = "Directory for JSON reports"
    )]
    output: PathBuf,

    #[arg(long, default_value_t = corpus::suite_url())]
    download_url: String,

    /// Use an existing ZIP of the pinned revision instead of downloading it.
    #[arg(long)]
    archive: Option<PathBuf>,

    #[arg(long, help = "Refresh the pinned cache")]
    force_download: bool,

    #[arg(long, help = "Limit selected JSON runs for smoke runs")]
    max_tests: Option<usize>,

    #[arg(long, help = "Only run cases from one manifest suite")]
    module: Option<String>,

    #[arg(long, value_enum, default_value_t = OctofhirRunner::Library)]
    runner: OctofhirRunner,

    #[arg(
        long,
        help = "Path to validation-lab when --runner cli is used. Defaults to sibling binary."
    )]
    octofhir_cli: Option<PathBuf>,

    #[arg(long, value_enum, default_value_t = OctofhirProfileMode::ResourceTypeAndMetaProfile)]
    octofhir_profile_mode: OctofhirProfileMode,

    #[arg(long, help = "Print each test result")]
    verbose: bool,

    #[arg(
        long,
        help = "Exit non-zero on any disagreement or skipped selected run"
    )]
    fail_on_mismatch: bool,

    #[arg(
        long,
        help = "Send codes, systems and ValueSet identifiers for required bindings and coded Questionnaire answers to the selected terminology server. Off by default."
    )]
    terminology: bool,

    #[arg(
        long,
        help = "Override the terminology endpoint for all releases. With --terminology, defaults to tx.fhir.org/r4 for R4 and R4B, tx.fhir.org/r5 for R5 and R6."
    )]
    terminology_server: Option<String>,
}

#[derive(Debug, Clone, Copy, ValueEnum, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum OctofhirRunner {
    Library,
    Cli,
}

#[derive(Debug, Clone, Copy, ValueEnum, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum OctofhirProfileMode {
    ResourceType,
    MetaProfile,
    ResourceTypeAndMetaProfile,
}

#[derive(Debug, Serialize, Deserialize, Default, PartialEq)]
struct Totals {
    compared: usize,
    agree: usize,
    same_error_count: usize,
    java_only: usize,
    octofhir_only: usize,
    skipped: usize,
}

impl Totals {
    fn record(&mut self, case: &CaseReport) {
        let Some(actual) = case.actual_valid else {
            self.skipped += 1;
            return;
        };
        self.compared += 1;
        if case.expected_errors == case.error_count {
            self.same_error_count += 1;
        }
        if actual == case.expected_valid {
            self.agree += 1;
        } else if actual {
            self.java_only += 1;
        } else {
            self.octofhir_only += 1;
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Report {
    revision: String,
    suite_url: String,
    runner: OctofhirRunner,
    octofhir_profile_mode: OctofhirProfileMode,
    terminology: bool,
    module_filter: Option<String>,
    max_tests: Option<usize>,
    manifest_cases: usize,
    manifest_runs: usize,
    excluded: BTreeMap<String, usize>,
    totals: Totals,
    by_version: BTreeMap<String, Totals>,
    by_step: BTreeMap<String, Totals>,
    by_suite: BTreeMap<String, Totals>,
    elapsed_ms: f64,
    cases: Vec<CaseReport>,
}

struct Run<'a> {
    module: &'a str,
    version: FhirVersion,
    case: &'a TestCase,
    profile: Option<&'a Profile>,
    expected_errors: usize,
}

#[derive(Debug, Serialize, Deserialize)]
struct CaseReport {
    name: String,
    module: String,
    version: String,
    step: String,
    file: String,
    expected_errors: usize,
    expected_valid: bool,
    actual_valid: Option<bool>,
    skip_reason: Option<String>,
    schema_names: Vec<String>,
    error_count: usize,
    errors: Vec<IssueSummary>,
    elapsed_ms: f64,
}

#[derive(Debug, Serialize, Deserialize)]
struct IssueSummary {
    error_type: String,
    message: Option<String>,
    path: Vec<Value>,
}

#[derive(Debug, Deserialize)]
struct OctofhirCliOutput {
    schema_names: Vec<String>,
    valid: bool,
    error_count: usize,
    errors: Vec<IssueSummary>,
}

fn select<'a>(
    manifest: &'a corpus::Manifest,
    args: &Args,
    root: &Path,
    excluded: &mut BTreeMap<&'static str, usize>,
) -> Result<Vec<Run<'a>>> {
    let mut runs = Vec::new();
    for suite in &manifest.suites {
        for group in &suite.suites {
            for case in &group.tests {
                for profile in std::iter::once(None).chain(case.profile.iter().map(Some)) {
                    let version = FhirVersion::parse(&group.version);
                    let exclusion = if !case.use_test || profile.is_some_and(|p| !p.use_test) {
                        Some("disabled")
                    } else if args.module.as_ref().is_some_and(|m| m != &suite.name) {
                        Some("suite_filter")
                    } else if !case.file.ends_with(".json") {
                        Some("non_json")
                    } else if version.is_none() {
                        Some("unsupported_version")
                    } else if matches!(args.runner, OctofhirRunner::Cli)
                        && (version != Some(FhirVersion::R4)
                            || profile.is_some()
                            || !case.supporting.is_empty()
                            || !case.profiles.is_empty())
                    {
                        Some("unsupported_cli_context")
                    } else if args.max_tests.is_some_and(|max| runs.len() >= max) {
                        Some("limit")
                    } else {
                        None
                    };
                    if let Some(reason) = exclusion {
                        *excluded.entry(reason).or_default() += 1;
                        continue;
                    }
                    let outcome = match profile {
                        Some(p) => p.java.as_ref(),
                        None => case.java.as_ref(),
                    };
                    let Some(expected_errors) =
                        outcome.map(|o| o.errors(root)).transpose()?.flatten()
                    else {
                        *excluded.entry("no_java_outcome").or_default() += 1;
                        continue;
                    };
                    runs.push(Run {
                        module: &suite.name,
                        version: version.context("unsupported version")?,
                        case,
                        profile,
                        expected_errors,
                    });
                }
            }
        }
    }
    Ok(runs)
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    if let Some(command) = args.command {
        return command.run();
    }
    fs::create_dir_all(&args.output)?;
    let root = ensure_test_cases(&args).await?;
    let manifest = load_manifest(&root)?;
    let mut excluded = BTreeMap::new();
    let runs = select(&manifest, &args, &root, &mut excluded)?;
    ensure!(!runs.is_empty(), "no comparable JSON runs selected");
    let manifest_cases = manifest
        .suites
        .iter()
        .flat_map(|s| &s.suites)
        .map(|v| v.tests.len())
        .sum();
    let manifest_runs = runs.len() + excluded.values().sum::<usize>();
    let cli = match args.runner {
        OctofhirRunner::Library => None,
        OctofhirRunner::Cli => {
            ensure!(!args.terminology, "CLI mode does not support terminology");
            Some(resolve_octofhir_cli(args.octofhir_cli.as_ref())?)
        }
    };
    let mut engines = HashMap::new();
    let mut by_suite = BTreeMap::<String, Totals>::new();
    let mut by_version = BTreeMap::<String, Totals>::new();
    let mut by_step = BTreeMap::<String, Totals>::new();
    let mut totals = Totals::default();
    let mut cases = Vec::with_capacity(runs.len());
    let start = Instant::now();
    for run in runs {
        if args.verbose {
            println!(
                "{} {} {}",
                run.version.as_str(),
                run.case.name,
                if run.profile.is_some() {
                    "profile"
                } else {
                    "base"
                }
            );
        }
        if cli.is_none() && !engines.contains_key(run.version.as_str()) {
            engines.insert(run.version.as_str(), Engine::new(run.version, &args).await?);
        }
        let case = compare(
            &run,
            &root,
            &args,
            engines.get(run.version.as_str()),
            cli.as_deref(),
        )
        .await;
        totals.record(&case);
        by_version
            .entry(case.version.clone())
            .or_default()
            .record(&case);
        by_step.entry(case.step.clone()).or_default().record(&case);
        by_suite
            .entry(case.module.clone())
            .or_default()
            .record(&case);
        cases.push(case);
    }
    let report = Report {
        revision: corpus::REVISION.into(),
        suite_url: args.download_url,
        runner: args.runner,
        octofhir_profile_mode: args.octofhir_profile_mode,
        terminology: args.terminology,
        module_filter: args.module,
        max_tests: args.max_tests,
        manifest_cases,
        manifest_runs,
        excluded: excluded.into_iter().map(|(k, v)| (k.into(), v)).collect(),
        totals,
        by_version,
        by_step,
        by_suite,
        elapsed_ms: start.elapsed().as_secs_f64() * 1000.,
        cases,
    };
    let path = args.output.join("official-fhir-runner-report.json");
    fs::write(&path, serde_json::to_vec_pretty(&report)?)?;
    let t = &report.totals;
    println!(
        "{} cases, {} runs, excluded {:?}, skipped {}",
        manifest_cases, manifest_runs, report.excluded, t.skipped
    );
    println!("report: {}", path.display());
    ensure!(t.compared > 0, "all selected checks were skipped");
    println!(
        "Java verdict agreement {}/{} ({:.2}%), equal error counts {}, Java-only {}, OctoFHIR-only {}",
        t.agree,
        t.compared,
        t.agree as f64 * 100. / t.compared as f64,
        t.same_error_count,
        t.java_only,
        t.octofhir_only
    );
    if args.fail_on_mismatch && (t.agree != t.compared || t.skipped > 0) {
        bail!("Java outcomes differ or selected checks could not run");
    }
    Ok(())
}

async fn compare(
    run: &Run<'_>,
    root: &Path,
    args: &Args,
    engine: Option<&Engine>,
    cli: Option<&Path>,
) -> CaseReport {
    let started = Instant::now();
    let case = run.case;
    let result: Result<OctofhirCliOutput> = async {
        let path = fixture(root, &case.file)?;
        let source = fs::read_to_string(&path).context("unreadable resource")?;
        let resource = match parse_test_resource_json(&source, case, run.version) {
            Ok(resource) => resource,
            Err(ResourceJsonError::Syntax(error)) => return Err(error).context("unparseable JSON"),
            Err(ResourceJsonError::Invalid(issues)) => {
                if let Some(bin) = cli {
                    return validate_cli(bin, &path, args.octofhir_profile_mode);
                }
                return Ok(OctofhirCliOutput {
                    schema_names: Vec::new(),
                    valid: false,
                    error_count: issues.len(),
                    errors: issues
                        .into_iter()
                        .map(|issue| IssueSummary {
                            error_type: FhirSchemaErrorCode::InvalidValue.to_string(),
                            message: Some(issue.to_string()),
                            path: Vec::new(),
                        })
                        .collect(),
                });
            }
        };
        let kind = resource_type(&resource).map_err(anyhow::Error::msg)?;
        if let Some(bin) = cli {
            return validate_cli(bin, &path, args.octofhir_profile_mode);
        }
        let names = case.schema_names(&resource, &kind, args.octofhir_profile_mode);
        engine
            .context("missing validator")?
            .validate(run, root, &resource, names)
            .await
    }
    .await;
    let mut report = CaseReport {
        name: case.name.clone(),
        module: run.module.into(),
        version: run.version.as_str().into(),
        step: if run.profile.is_some() {
            "profile"
        } else {
            "base"
        }
        .into(),
        file: case.file.clone(),
        expected_errors: run.expected_errors,
        expected_valid: run.expected_errors == 0,
        actual_valid: None,
        skip_reason: None,
        schema_names: Vec::new(),
        error_count: 0,
        errors: Vec::new(),
        elapsed_ms: started.elapsed().as_secs_f64() * 1000.,
    };
    match result {
        Ok(out) => {
            report.actual_valid = Some(out.valid);
            report.schema_names = out.schema_names;
            report.error_count = out.error_count;
            report.errors = out.errors;
        }
        Err(error) => report.skip_reason = Some(format!("{error:#}")),
    }
    report
}

async fn validate_library(
    validator: &FhirValidator,
    resource: &Value,
    schema_names: &[String],
) -> Result<OctofhirCliOutput> {
    let result = validator.validate(resource, schema_names.to_vec()).await;
    library_output(result, schema_names)
}

fn library_output(
    result: octofhir_fhirschema::ValidationResult,
    schema_names: &[String],
) -> Result<OctofhirCliOutput> {
    let unknown = FhirSchemaErrorCode::UnknownSchema.to_string();
    ensure!(
        !result
            .errors
            .iter()
            .chain(&result.warnings)
            .any(|e| e.error_type == unknown),
        "schema unavailable"
    );
    Ok(OctofhirCliOutput {
        schema_names: schema_names.to_vec(),
        valid: result.valid,
        error_count: result.errors.len(),
        errors: result
            .errors
            .into_iter()
            .map(|error| IssueSummary {
                error_type: error.error_type,
                message: error.message,
                path: error.path,
            })
            .collect(),
    })
}

fn validate_cli(
    bin: &Path,
    input: &Path,
    profile_mode: OctofhirProfileMode,
) -> Result<OctofhirCliOutput> {
    let output = Command::new(bin)
        .arg("--mode")
        .arg("validate-resource")
        .arg("--fixtures")
        .arg(input)
        .arg("--octofhir-profile-mode")
        .arg(profile_mode_arg(profile_mode))
        .output()
        .with_context(|| format!("failed to spawn {}", bin.display()))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    extract_json_value(&stdout)
        .and_then(|value| serde_json::from_value(value).ok())
        .with_context(|| {
            format!(
                "failed to parse OctoFHIR CLI output for {}; status={:?}; stderr={}",
                input.display(),
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
            )
        })
}

fn resolve_octofhir_cli(explicit: Option<&PathBuf>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        if path.exists() {
            return Ok(path.clone());
        }
        bail!("--octofhir-cli does not exist: {}", path.display());
    }

    let current = env::current_exe().context("failed to resolve current executable")?;
    let sibling = current.with_file_name(format!("validation-lab{}", env::consts::EXE_SUFFIX));
    if sibling.exists() {
        Ok(sibling)
    } else {
        bail!(
            "--runner cli requires validation-lab binary; build it or pass --octofhir-cli. Tried {}",
            sibling.display()
        );
    }
}

fn extract_json_value(stdout: &str) -> Option<Value> {
    for (idx, ch) in stdout.char_indices() {
        if ch == '{'
            && let Ok(value) = serde_json::from_str::<Value>(&stdout[idx..])
        {
            return Some(value);
        }
    }
    None
}

fn resource_type(resource: &Value) -> std::result::Result<String, String> {
    resource
        .get("resourceType")
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| "resourceType is missing".to_string())
}

fn parse_test_resource_json(
    source: &str,
    case: &TestCase,
    version: FhirVersion,
) -> std::result::Result<Value, ResourceJsonError> {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    match parse_resource_json(source, version) {
        Err(ResourceJsonError::Syntax(_)) if case.allow_comments => {
            parse_resource_json(&strip_json_line_comments(source), version)
        }
        result => result,
    }
}

fn strip_json_line_comments(source: &str) -> String {
    let mut output = String::with_capacity(source.len());
    let mut chars = source.chars().peekable();
    let mut in_string = false;
    let mut escaped = false;

    while let Some(ch) = chars.next() {
        if in_string {
            output.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }

        if ch == '"' {
            in_string = true;
            output.push(ch);
            continue;
        }

        if ch == '/' && chars.peek() == Some(&'/') {
            chars.next();
            for comment_ch in chars.by_ref() {
                if comment_ch == '\n' {
                    output.push('\n');
                    break;
                }
            }
            continue;
        }

        output.push(ch);
    }

    output
}

impl TestCase {
    fn schema_names(
        &self,
        resource: &Value,
        resource_type: &str,
        mode: OctofhirProfileMode,
    ) -> Vec<String> {
        let mut names = match mode {
            OctofhirProfileMode::ResourceType => vec![resource_type.to_string()],
            OctofhirProfileMode::MetaProfile => meta_profiles(resource),
            OctofhirProfileMode::ResourceTypeAndMetaProfile => {
                let mut names = vec![resource_type.to_string()];
                names.extend(meta_profiles(resource));
                names
            }
        };

        if matches!(mode, OctofhirProfileMode::MetaProfile) && names.is_empty() {
            names.push(resource_type.to_string());
        }
        names
    }
}

fn meta_profiles(resource: &Value) -> Vec<String> {
    resource
        .get("meta")
        .and_then(|meta| meta.get("profile"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_string)
        .collect()
}

fn profile_mode_arg(mode: OctofhirProfileMode) -> &'static str {
    match mode {
        OctofhirProfileMode::ResourceType => "resource-type",
        OctofhirProfileMode::MetaProfile => "meta-profile",
        OctofhirProfileMode::ResourceTypeAndMetaProfile => "resource-type-and-meta-profile",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn manifest(tests: Value) -> corpus::Manifest {
        serde_json::from_value(
            json!({"suites":[{"name":"examples","suites":[{"version":"5.0","tests":tests}]}]}),
        )
        .unwrap()
    }

    #[test]
    fn separate_base_and_profile_outcomes() {
        let data = manifest(json!([
            {"name":"both","file":"a.json","java":{"errorCount":0},
             "profile":{"source":"p.json","java":{"outcome":{"resourceType":"OperationOutcome","issue":[{"severity":"warning"},{"severity":"fatal"},{"severity":"error"}]}}}},
            {"name":"only-profile","file":"b.json","profile":{"source":"p.json","java":{"errorCount":1}}},
            {"name":"disabled","file":"c.json","use-test":false,"java":{"errorCount":1}},
            {"name":"xml","file":"d.xml","java":{"errorCount":1}},
            {"name":"unknown","file":"e.json","java":{}}
        ]));
        let mut excluded = BTreeMap::new();
        let runs = select(
            &data,
            &Args::parse_from(["runner"]),
            Path::new("."),
            &mut excluded,
        )
        .unwrap();
        assert_eq!(runs.len(), 3);
        assert_eq!(runs[0].version, FhirVersion::R5);
        assert!(runs[0].profile.is_none());
        assert_eq!(runs[0].expected_errors, 0);
        assert_eq!(runs[1].expected_errors, 2);
        assert_eq!(runs[2].case.name, "only-profile");
        assert!(runs[2].profile.is_some());
        assert_eq!(
            excluded,
            BTreeMap::from([("disabled", 1), ("non_json", 1), ("no_java_outcome", 2)])
        );
    }

    #[tokio::test]
    async fn missing_input_is_not_agreement_even_when_java_rejects() {
        let data =
            manifest(json!([{"name":"absent","file":"missing-file.json","java":{"errorCount":1}}]));
        let args = Args::parse_from(["runner"]);
        let root = Path::new("missing-fixture");
        let runs = select(&data, &args, root, &mut BTreeMap::new()).unwrap();
        let mut report = compare(&runs[0], root, &args, None, None).await;
        assert!(
            report
                .skip_reason
                .as_deref()
                .unwrap()
                .contains("unreadable resource")
        );
        let mut totals = Totals::default();
        totals.record(&report);
        assert_eq!((totals.compared, totals.agree, totals.skipped), (0, 0, 1));
        report.actual_valid = Some(true);
        totals.record(&report);
        report.expected_errors = 0;
        report.expected_valid = true;
        report.actual_valid = Some(false);
        report.error_count = 1;
        totals.record(&report);
        assert_eq!(
            (totals.compared, totals.java_only, totals.octofhir_only),
            (2, 1, 1)
        );
    }

    #[tokio::test]
    async fn profile_is_applied_only_to_its_own_step() {
        let data = manifest(json!([{
            "name":"patient", "file":"patient.json", "java":{"errorCount":0},
            "profile":{"source":"required-name.json","java":{"errorCount":1}}
        }, {
            "name":"next", "file":"patient.json", "java":{"errorCount":0},
            "profile":{"source":"https://example.org/RequiredName","java":{"errorCount":1}}
        }]));
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/official");
        let args = Args::parse_from(["runner"]);
        let runs = select(&data, &args, &root, &mut BTreeMap::new()).unwrap();
        let engine = Engine::new(FhirVersion::R5, &args).await.unwrap();
        assert_eq!(runs.len(), 4);
        for (run, expected) in runs.iter().zip([Some(true), Some(false), Some(true), None]) {
            let report = compare(run, &root, &args, Some(&engine), None).await;
            assert_eq!(
                report.actual_valid,
                expected,
                "{}",
                serde_json::to_string(&report).unwrap()
            );
            if expected == Some(false) {
                assert!(
                    report
                        .errors
                        .iter()
                        .any(|e| e.message.as_deref().is_some_and(|m| m.contains("name")))
                );
            }
        }
    }

    #[test]
    fn fixture_paths_do_not_escape() {
        assert!(fixture(Path::new("data"), "../unexpected").is_err());
        assert!(fixture(Path::new("data"), "/absolute").is_err());
        assert!(fixture(Path::new("data"), "nested/patient.json").is_ok());
    }
}
