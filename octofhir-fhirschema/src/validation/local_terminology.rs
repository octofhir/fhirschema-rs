//! Optional, offline checks against explicit definitions supplied by the caller.
//! This index does not implement terminology expansion or change binding policy.
use super::{FhirSchemaErrorCode as Code, FhirValidator, ValidationError};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// A release-local index of CodeSystems and simple ConceptMap scopes.
/// Register trusted definitions before sharing the index across validators.
#[derive(Default)]
pub struct LocalTerminology {
    systems: Versions<System>,
    scopes: Versions<Option<Vec<Clause>>>,
}

type Versions<T> = HashMap<String, HashMap<Option<String>, T>>;

fn resolve<'a, T>(index: &'a Versions<T>, url: &str, version: Option<&str>) -> Option<&'a T> {
    let versions = index.get(url)?;
    if let Some(pin) = version {
        return versions
            .iter()
            .find(|(v, _)| v.as_deref() == Some(pin))
            .map(|(_, v)| v);
    }
    // An unversioned reference is ambiguous when multiple versions are installed.
    if versions.len() == 1 {
        versions.values().next()
    } else {
        None
    }
}

enum System {
    Supplement,
    Complete {
        sensitive: bool,
        codes: HashSet<String>,
    },
    Partial,
}

impl System {
    fn read(resource: &Value) -> Self {
        if resource["content"] == "supplement" || resource["supplements"].is_string() {
            return Self::Supplement;
        }
        // A base system may reserve code space for later extensions. Absence
        // from its concept tree alone is then insufficient evidence.
        const RESERVED: &str =
            "http://hl7.org/fhir/StructureDefinition/codesystem-reservedCodeSpace";
        let reserved = resource["extension"]
            .as_array()
            .is_some_and(|ext| ext.iter().any(|e| e["url"] == RESERVED));
        if resource["content"] != "complete" || reserved {
            return Self::Partial;
        }
        // With unspecified case sensitivity, avoid rejecting a case-only difference.
        let sensitive = resource["caseSensitive"] == true;
        let mut codes = HashSet::new();
        let mut stack = vec![resource];
        while let Some(node) = stack.pop() {
            if let Some(children) = node["concept"].as_array() {
                for child in children {
                    if let Some(code) = child["code"].as_str() {
                        codes.insert(if sensitive {
                            code.to_owned()
                        } else {
                            code.to_lowercase()
                        });
                    }
                    stack.push(child);
                }
            }
        }
        Self::Complete { sensitive, codes }
    }
}

struct Clause {
    system: String,
    version: Option<String>,
    codes: HashSet<String>,
    folded: HashSet<String>,
}

fn scope(resource: &Value) -> Option<Vec<Clause>> {
    let compose = &resource["compose"];
    if compose.get("exclude").is_some() || resource.get("expansion").is_some() {
        return None;
    }
    let includes = compose["include"].as_array()?;
    if includes.is_empty() {
        return None;
    }
    includes
        .iter()
        .map(|item| {
            if item.get("filter").is_some() || item.get("valueSet").is_some() {
                return None;
            }
            let concepts = item["concept"].as_array()?;
            if concepts.is_empty() {
                return None;
            }
            let codes: HashSet<String> = concepts
                .iter()
                .map(|c| c["code"].as_str().map(String::from))
                .collect::<Option<_>>()?;
            Some(Clause {
                system: item["system"].as_str()?.into(),
                version: item["version"].as_str().map(String::from),
                folded: codes.iter().map(|code| code.to_lowercase()).collect(),
                codes,
            })
        })
        .collect()
}

impl LocalTerminology {
    /// A new definition replaces the same resource kind, canonical and version.
    /// Partial definitions participate in version resolution but cannot prove absence.
    pub fn register(&mut self, resource: &Value) {
        let Some(url) = resource["url"].as_str() else {
            return;
        };
        let version = resource["version"].as_str().map(String::from);
        match resource["resourceType"].as_str() {
            Some("CodeSystem") => {
                let system = System::read(resource);
                self.systems
                    .entry(url.into())
                    .or_default()
                    .insert(version, system);
            }
            Some("ValueSet") => {
                self.scopes
                    .entry(url.into())
                    .or_default()
                    .insert(version, scope(resource));
            }
            _ => {}
        }
    }

    fn outside(&self, canonical: &str, system: &str, version: Option<&str>, code: &str) -> bool {
        let (url, pin) = canonical
            .split_once('|')
            .map_or((canonical, None), |(u, v)| (u, Some(v)));
        let Some(Some(clauses)) = resolve(&self.scopes, url, pin) else {
            return false;
        };
        let Some(System::Complete { sensitive, .. }) = resolve(&self.systems, system, version)
        else {
            return false;
        };
        for clause in clauses.iter().filter(|c| c.system == system) {
            if clause.version.is_some() && clause.version.as_deref() != version {
                return false;
            }
            if clause.codes.contains(code)
                || (!sensitive && clause.folded.contains(&code.to_lowercase()))
            {
                return false;
            }
        }
        true
    }
}

impl FhirValidator {
    /// Enable local Coding and explicit ConceptMap scope checks, independently
    /// of the optional external ValueSet binding service.
    pub fn with_local_terminology(mut self, index: Arc<LocalTerminology>) -> Self {
        self.local_terminology = Some(index);
        self
    }

    pub(super) fn check_local_coding(
        &self,
        value: &Value,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        let Some(index) = &self.local_terminology else {
            return;
        };
        let Some(url) = value["system"].as_str() else {
            return;
        };
        match resolve(&index.systems, url, value["version"].as_str()) {
            Some(System::Supplement) => errors.push(self.structural_issue(
                Code::InvalidValue,
                &format!("{path}.system"),
                format!("CodeSystem {url} is a supplement and cannot be used as Coding.system"),
            )),
            Some(System::Complete { sensitive, codes }) => {
                if let Some(code) = value["code"].as_str().filter(|c| !c.is_empty())
                    && !(if *sensitive {
                        codes.contains(code)
                    } else {
                        codes.contains(&code.to_lowercase())
                    })
                {
                    errors.push(self.structural_issue(
                        Code::InvalidValue,
                        &format!("{path}.code"),
                        format!("Unknown code '{code}' in CodeSystem {url}"),
                    ));
                }
            }
            _ => {}
        }
    }

    pub(super) fn check_local_scopes(
        &self,
        map: &Value,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        let Some(index) = &self.local_terminology else {
            return;
        };
        let Some(groups) = map["group"].as_array() else {
            return;
        };
        for (i, group) in groups.iter().enumerate() {
            let Some(elements) = group["element"].as_array() else {
                continue;
            };
            for (side, field, legacy, version) in [
                (
                    "source",
                    "sourceScopeCanonical",
                    "sourceCanonical",
                    "sourceVersion",
                ),
                (
                    "target",
                    "targetScopeCanonical",
                    "targetCanonical",
                    "targetVersion",
                ),
            ] {
                let Some(scope) = map[field].as_str().or_else(|| map[legacy].as_str()) else {
                    continue;
                };
                let Some(reference) = group[side].as_str() else {
                    continue;
                };
                let (url, pin) = reference
                    .split_once('|')
                    .map_or((reference, group[version].as_str()), |(u, v)| (u, Some(v)));
                let mut check = |entry: &Value, j: usize, k: Option<usize>| {
                    if let Some(code) = entry["code"].as_str()
                        && index.outside(scope, url, pin, code)
                    {
                        let suffix = k.map(|n| format!(".target[{n}]")).unwrap_or_default();
                        errors.push(self.structural_issue(
                            Code::InvalidValue,
                            &format!("{path}.group[{i}].element[{j}]{suffix}.code"),
                            format!("The {side} code '{code}' is outside ValueSet {scope}"),
                        ));
                    }
                };
                for (j, element) in elements.iter().enumerate() {
                    if side == "source" {
                        check(element, j, None)
                    } else if let Some(targets) = element["target"].as_array() {
                        for (k, target) in targets.iter().enumerate() {
                            check(target, j, Some(k))
                        }
                    }
                }
            }
        }
    }
}
