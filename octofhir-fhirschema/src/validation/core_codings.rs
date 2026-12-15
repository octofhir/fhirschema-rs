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
type Systems = HashMap<&'static str, System>;

struct Enumeration {
    version: &'static str,
    system: &'static str,
    codes: &'static str,
}

struct Index {
    systems: Systems,
    enumerations: HashMap<&'static str, Enumeration>,
}

fn parse(table: &'static str, sets: &'static str) -> Index {
    let mut systems = Systems::new();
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
    let enumerations = sets
        .lines()
        .map(|row| {
            let mut fields = row.splitn(4, '\t');
            let url = fields.next().unwrap();
            let version = fields.next().unwrap();
            let system = fields.next().unwrap();
            let codes = fields.next().unwrap();
            (
                url,
                Enumeration {
                    version,
                    system,
                    codes,
                },
            )
        })
        .collect();
    Index {
        systems,
        enumerations,
    }
}

#[derive(Clone, Copy)]
pub(super) struct CoreCodings {
    index: &'static Index,
    displays: bool,
}

impl FhirValidator {
    /// Check Coding.code against complete case-sensitive HL7 core systems.
    /// Also check required primitive codes in explicitly enumerated core ValueSets.
    /// Set check_displays to require published labels or designations. Leave
    /// it false when accepting translations or local synonyms. Explicit local
    /// systems take precedence and unknown versions are left unchecked.
    pub fn with_core_codings(mut self, release: FhirVersion, check_displays: bool) -> Self {
        macro_rules! table {
            ($name:literal) => {{
                static DATA: LazyLock<Index> = LazyLock::new(|| {
                    parse(
                        include_str!(concat!("../../precompiled_schemas/", $name, "_codings.tsv")),
                        include_str!(concat!(
                            "../../precompiled_schemas/",
                            $name,
                            "_enumerations.tsv"
                        )),
                    )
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

    // This runs during the structural walk, including resources within Bundles.
    // Local ValueSets and external terminology retain their existing authority.
    pub(super) fn check_core_code_binding(
        &self,
        element: &super::CompiledElement,
        value: &Value,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        let Some(data) = self.core_codings else {
            return;
        };
        let Some(binding) = element
            .binding
            .as_ref()
            .filter(|b| b.strength == super::BindingStrength::Required)
        else {
            return;
        };
        let Some(code) = value.as_str().filter(|v| !v.is_empty()) else {
            return;
        };
        let canonical = binding.value_set.as_str();
        let (url, version) = canonical
            .split_once('|')
            .map_or((canonical, None), |(u, v)| (u, Some(v)));
        let Some(set) = data.index.enumerations.get(url) else {
            return;
        };
        if version.is_some_and(|v| v != set.version)
            || self
                .local_terminology
                .as_ref()
                .is_some_and(|index| index.overrides_core_binding(url, set.system))
            || set.codes.split('\t').any(|allowed| allowed == code)
        {
            return;
        }
        errors.push(self.structural_issue(
            Code::InvalidValue,
            path,
            format!("Code '{code}' is outside the required ValueSet {canonical}"),
        ));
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
        let Some(system) = data.index.systems.get(url) else {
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
