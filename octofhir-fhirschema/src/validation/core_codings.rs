//! Opt-in Coding checks against compact HL7 core tables.
//! All keys and labels borrow the release's static text.
use super::{FhirSchemaErrorCode as Code, FhirValidator, ValidationError};
use crate::FhirVersion;
use serde_json::Value;
use std::{collections::HashMap, sync::LazyLock};

struct System {
    version: &'static str,
    labels: HashMap<&'static str, &'static str>,
}
type Index = HashMap<&'static str, System>;

fn parse(table: &'static str) -> Index {
    let mut systems = Index::new();
    let mut current = None;
    for line in table.lines() {
        if let Some(row) = line.strip_prefix('\t') {
            let (code, names) = row.split_once('\t').unwrap_or((row, ""));
            let system: &mut System = current.as_deref_mut().expect("missing system header");
            system.labels.insert(code, names);
        } else {
            let (url, version) = line.split_once('\t').expect("missing version");
            current = Some(systems.entry(url).or_insert_with(|| System {
                version,
                labels: HashMap::new(),
            }));
        }
    }
    systems
}

#[derive(Clone, Copy)]
pub(super) struct CoreCodings {
    index: &'static Index,
    displays: bool,
}

impl FhirValidator {
    /// Check Coding.code against complete case-sensitive HL7 core systems.
    /// Set check_displays to require published labels or designations. Leave
    /// it false when accepting translations or local synonyms. Explicit local
    /// systems take precedence and unknown versions are left unchecked.
    pub fn with_core_codings(mut self, release: FhirVersion, check_displays: bool) -> Self {
        macro_rules! table {
            ($name:literal) => {{
                static DATA: LazyLock<Index> = LazyLock::new(|| {
                    parse(include_str!(concat!(
                        "../../precompiled_schemas/",
                        $name,
                        "_codings.tsv"
                    )))
                });
                Some(&*DATA)
            }};
        }
        let index = match release {
            #[cfg(fhirschema_r4)]
            FhirVersion::R4 => table!("r4"),
            #[cfg(fhirschema_r4b)]
            FhirVersion::R4B => table!("r4b"),
            #[cfg(fhirschema_r5)]
            FhirVersion::R5 => table!("r5"),
            #[cfg(fhirschema_r6)]
            FhirVersion::R6 => table!("r6"),
            #[allow(unreachable_patterns)]
            _ => None,
        };
        self.core_codings = index.map(|index| CoreCodings {
            index,
            displays: check_displays,
        });
        self
    }

    pub(super) fn check_core_coding(
        &self,
        url: &str,
        coding: &Value,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        let Some(data) = self.core_codings else {
            return;
        };
        let Some(system) = data.index.get(url) else {
            return;
        };
        if coding.get("version").is_some_and(|v| v != system.version) {
            return;
        }
        let Some(code) = coding["code"].as_str().filter(|c| !c.is_empty()) else {
            return;
        };
        let Some(labels) = system.labels.get(code) else {
            errors.push(self.structural_issue(
                Code::InvalidValue,
                &format!("{path}.code"),
                format!(
                    "Unknown code '{code}' in CodeSystem {url}|{}",
                    system.version
                ),
            ));
            return;
        };
        if data.displays
            && !labels.is_empty()
            && let Some(display) = coding["display"].as_str()
            && !labels
                .split('\t')
                .any(|label| label.split_whitespace().eq(display.split_whitespace()))
        {
            errors.push(self.structural_issue(
                Code::InvalidValue,
                &format!("{path}.display"),
                format!("Display does not match a published label for {url}#{code}"),
            ));
        }
    }
}
