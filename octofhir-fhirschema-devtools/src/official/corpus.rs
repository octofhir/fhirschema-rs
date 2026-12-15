//! Official validator corpus and Java expectations.
//!
//! # Contents
//! Fetch the pinned archive, extract only validator fixtures and read nested suites.
//!
//! # Invariants
//! An absent reference outcome is never a successful validation. Base and profile
//! runs use independent expectations. Manifest paths must stay inside the corpus.

use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::fs;
use std::io::{Cursor, Read, Seek};
use std::path::{Component, Path, PathBuf};
use zip::ZipArchive;

pub const REVISION: &str = "c5875b72e3fdd4c9a80d6faebf8506849e33bce0";

pub fn suite_url() -> String {
    format!("https://codeload.github.com/FHIR/fhir-test-cases/zip/{REVISION}")
}

pub async fn ensure_test_cases(args: &super::Args) -> Result<PathBuf> {
    let cache = args.cache_dir.join(REVISION);
    let dir = cache.join("validator");
    let marker = cache.join("SOURCE");
    if args.archive.is_none()
        && !args.force_download
        && dir.join("manifest.json").is_file()
        && fs::read_to_string(&marker).is_ok_and(|s| s == args.download_url)
    {
        return Ok(dir);
    }
    if let Some(path) = &args.archive {
        let file =
            fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
        extract(file, &dir, &marker)?;
    } else {
        println!("downloading {}", args.download_url);
        let bytes = reqwest::get(&args.download_url)
            .await?
            .error_for_status()?
            .bytes()
            .await?;
        extract(Cursor::new(bytes), &dir, &marker)?;
    }
    load_manifest(&dir)?;
    fs::write(marker, &args.download_url)?;
    Ok(dir)
}

fn extract(reader: impl Read + Seek, dir: &Path, marker: &Path) -> Result<()> {
    let mut zip = ZipArchive::new(reader)?;
    let prefix = format!("fhir-test-cases-{REVISION}/validator");
    ensure!(
        zip.by_name(&format!("{prefix}/manifest.json")).is_ok(),
        "expected {prefix}/manifest.json"
    );
    fs::create_dir_all(dir)?;
    if marker.exists() {
        fs::remove_file(marker)?;
    }
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index)?;
        let Some(path) = entry.enclosed_name() else {
            continue;
        };
        let Ok(relative) = path.strip_prefix(&prefix) else {
            continue;
        };
        if entry.is_dir() || relative.extension().is_none_or(|e| e != "json") {
            continue;
        }
        ensure!(
            relative
                .components()
                .all(|c| matches!(c, Component::Normal(_))),
            "invalid ZIP entry"
        );
        let dest = dir.join(relative);
        fs::create_dir_all(dest.parent().context("invalid ZIP entry")?)?;
        std::io::copy(&mut entry, &mut fs::File::create(dest)?)?;
    }
    Ok(())
}

pub fn fixture(root: &Path, name: &str) -> Result<PathBuf> {
    ensure!(
        !name.is_empty()
            && Path::new(name)
                .components()
                .all(|c| matches!(c, Component::Normal(_))),
        "invalid fixture path: {name}"
    );
    Ok(root.join(name))
}

pub fn load_manifest(root: &Path) -> Result<Manifest> {
    let path = root.join("manifest.json");
    serde_json::from_slice(&fs::read(&path)?)
        .with_context(|| format!("failed to parse {}", path.display()))
}

#[derive(Deserialize)]
pub struct Manifest {
    pub suites: Vec<Suite>,
}
#[derive(Deserialize)]
pub struct Suite {
    pub name: String,
    pub suites: Vec<VersionSuite>,
}
#[derive(Deserialize)]
pub struct VersionSuite {
    pub version: String,
    pub tests: Vec<TestCase>,
}

#[derive(Deserialize)]
pub struct TestCase {
    pub name: String,
    pub file: String,
    #[serde(default)]
    pub profiles: Vec<String>,
    #[serde(default)]
    pub supporting: Vec<String>,
    pub profile: Option<Profile>,
    #[serde(rename = "allow-comments", default)]
    pub allow_comments: bool,
    #[serde(rename = "security-checks", default)]
    pub security_checks: bool,
    #[serde(
        rename = "for-publication",
        default,
        deserialize_with = "publication_flag"
    )]
    pub for_publication: bool,
    #[serde(default = "enabled")]
    pub examples: bool,
    #[serde(rename = "launch-context", default)]
    pub launch_context: std::collections::HashMap<String, String>,
    #[serde(rename = "noHtmlInMarkdown", default)]
    pub no_html_in_markdown: bool,
    #[serde(rename = "use-test", default = "enabled")]
    pub use_test: bool,
    pub java: Option<Outcome>,
}

// The upstream manifest uses both JSON booleans and their string forms.
fn publication_flag<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<bool, D::Error> {
    match serde_json::Value::deserialize(deserializer)? {
        serde_json::Value::Bool(value) => Ok(value),
        serde_json::Value::String(value) => value.parse().map_err(serde::de::Error::custom),
        _ => Err(serde::de::Error::custom(
            "expected true or false for for-publication",
        )),
    }
}

fn enabled() -> bool {
    true
}

#[derive(Deserialize)]
pub struct Profile {
    pub source: String,
    #[serde(default)]
    pub supporting: Vec<String>,
    #[serde(rename = "use-test", default = "enabled")]
    pub use_test: bool,
    pub java: Option<Outcome>,
}

#[derive(Deserialize)]
#[serde(untagged)]
pub enum Outcome {
    File(String),
    Inline {
        outcome: Option<OperationOutcome>,
        #[serde(rename = "errorCount")]
        errors: Option<usize>,
        #[serde(rename = "fatalCount")]
        fatals: Option<usize>,
    },
}

#[derive(Deserialize)]
pub struct OperationOutcome {
    #[serde(rename = "resourceType")]
    kind: String,
    #[serde(default)]
    issue: Vec<Issue>,
}

#[derive(Deserialize)]
struct Issue {
    severity: String,
}

impl OperationOutcome {
    fn count(&self) -> Result<usize> {
        ensure!(self.kind == "OperationOutcome", "expected OperationOutcome");
        Ok(self
            .issue
            .iter()
            .filter(|i| {
                i.severity.eq_ignore_ascii_case("error") || i.severity.eq_ignore_ascii_case("fatal")
            })
            .count())
    }
}

impl Outcome {
    pub fn errors(&self, root: &Path) -> Result<Option<usize>> {
        match self {
            Self::File(name) => {
                let path = fixture(&root.join("outcomes"), name)?;
                let data = fs::read_to_string(&path)
                    .with_context(|| format!("missing {}", path.display()))?;
                let outcome: OperationOutcome =
                    serde_json::from_str(data.trim_start_matches('\u{feff}'))
                        .with_context(|| format!("bad Java outcome: {name}"))?;
                Ok(Some(outcome.count()?))
            }
            Self::Inline {
                outcome: Some(o), ..
            } => Ok(Some(o.count()?)),
            Self::Inline { errors, fatals, .. } => Ok(errors.map(|n| n + fatals.unwrap_or(0))),
        }
    }
}
