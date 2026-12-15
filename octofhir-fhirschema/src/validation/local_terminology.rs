//! Offline Coding, literal filter and explicit ValueSet checks against caller-supplied definitions.
//! This index does not implement terminology expansion or change binding policy.
use super::{FhirSchemaErrorCode as Code, FhirValidator, ValidationError};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// A release-local index of CodeSystems and simple ValueSet inclusions.
/// Register trusted definitions before sharing the index across validators.
#[derive(Default)]
pub struct LocalTerminology {
    systems: Versions<System>,
    filter_properties: Versions<HashMap<String, FilterType>>,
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

#[derive(Clone, Copy)]
enum FilterType {
    Coding,
    Boolean,
    Other,
}

enum System {
    Supplement,
    Complete {
        sensitive: bool,
        // Map a normalized code to its inactive flag.
        codes: HashMap<String, bool>,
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
        let mut codes = HashMap::new();
        let mut stack = vec![resource];
        while let Some(node) = stack.pop() {
            if let Some(children) = node["concept"].as_array() {
                for child in children {
                    if let Some(code) = child["code"].as_str() {
                        let inactive =
                            child["property"].as_array().into_iter().flatten().any(|p| {
                                (p["code"] == "inactive" && p["valueBoolean"] == true)
                                    || (p["code"] == "status"
                                        && matches!(
                                            p["valueCode"].as_str(),
                                            Some("retired" | "inactive")
                                        ))
                            });
                        codes.insert(
                            if sensitive {
                                code.to_owned()
                            } else {
                                code.to_lowercase()
                            },
                            inactive,
                        );
                    }
                    stack.push(child);
                }
            }
        }
        Self::Complete { sensitive, codes }
    }
}

struct Clause {
    active_only: bool,
    // An empty set means a whole-system inclusion. Reject explicit empty arrays.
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
            let concepts: &[Value] = match item.get("concept") {
                None => &[],
                Some(Value::Array(items)) if !items.is_empty() => items,
                _ => return None,
            };
            let codes: HashSet<String> = concepts
                .iter()
                .map(|c| c["code"].as_str().map(String::from))
                .collect::<Option<_>>()?;
            Some(Clause {
                active_only: compose["inactive"] == false,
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
                let properties = resource["property"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|property| {
                        let kind = match property["type"].as_str()? {
                            "boolean" => FilterType::Boolean,
                            "Coding" => FilterType::Coding,
                            _ => FilterType::Other,
                        };
                        Some((property["code"].as_str()?.to_owned(), kind))
                    })
                    .collect();
                // Keep empty declarations so two releases cannot share a property by accident.
                self.filter_properties
                    .entry(url.into())
                    .or_default()
                    .insert(version.clone(), properties);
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

    pub(super) fn overrides_core_binding(&self, url: &str, system: &str) -> bool {
        self.scopes.contains_key(url) || self.systems.contains_key(system)
    }

    pub(super) fn has_scopes(&self) -> bool {
        !self.scopes.is_empty()
    }

    pub(super) fn explicit_scope(&self, canonical: &str) -> Option<ExplicitScope<'_>> {
        let (url, pin) = canonical
            .split_once('|')
            .map_or((canonical, None), |(u, v)| (u, Some(v)));
        let clauses = resolve(&self.scopes, url, pin)?.as_deref()?;
        Some(ExplicitScope {
            index: self,
            clauses,
        })
    }

    pub(super) fn check_literal_filters(
        index: Option<&Self>,
        set: &Value,
        filters: &[Value],
        errors: &mut Vec<ValidationError>,
        path: &str,
        validator: &FhirValidator,
    ) {
        let Some(system) = set["system"].as_str() else {
            return;
        };
        let properties = index
            .and_then(|local| resolve(&local.filter_properties, system, set["version"].as_str()));
        for (i, filter) in filters.iter().enumerate() {
            let (Some(property), Some(value)) =
                (filter["property"].as_str(), filter["value"].as_str())
            else {
                continue;
            };
            // A local declaration takes precedence over the standard concept
            // properties. The exists operator always tests presence.
            let kind = match filter["op"].as_str() {
                Some("exists") => FilterType::Boolean,
                Some("=") => properties
                    .and_then(|props| props.get(property))
                    .copied()
                    .unwrap_or(match property {
                        "inactive" | "notSelectable" => FilterType::Boolean,
                        _ => FilterType::Other,
                    }),
                _ => continue,
            };
            let message = match kind {
                FilterType::Other => continue,
                FilterType::Boolean if matches!(value, "true" | "false") => continue,
                FilterType::Boolean => {
                    format!("Expected 'true' or 'false' for filter on '{property}'")
                }
                FilterType::Coding => match parse_filter(value) {
                    None => "Expected a Coding filter value of system#code or system|version#code"
                        .to_string(),
                    Some((url, version, code)) => {
                        match index.and_then(|local| resolve(&local.systems, url, version)) {
                            Some(System::Supplement) => format!("CodeSystem {url} is a supplement"),
                            Some(system) if system.missing(code) => {
                                format!("Unknown code '{code}' in CodeSystem {url}")
                            }
                            _ => continue,
                        }
                    }
                },
            };
            errors.push(validator.structural_issue(
                Code::InvalidValue,
                &format!("{path}.filter[{i}].value"),
                message,
            ));
        }
    }

    fn outside(&self, canonical: &str, system: &str, version: Option<&str>, code: &str) -> bool {
        let Some(scope) = self.explicit_scope(canonical) else {
            return false;
        };
        if !matches!(
            resolve(&self.systems, system, version),
            Some(System::Complete { .. })
        ) {
            return false;
        }
        !scope.permits(Some(system), version, code)
    }
}

fn parse_filter(value: &str) -> Option<(&str, Option<&str>, &str)> {
    // Java also accepts the unversioned search token system|code with a warning.
    let (system, code) = if let Some(pair) = value.split_once('#') {
        pair
    } else {
        let (url, code) = value.split_once('|')?;
        if code.contains('|') {
            return None;
        }
        (url, code)
    };
    let (url, version) = system
        .split_once('|')
        .map_or((system, None), |(url, v)| (url, Some(v)));
    if !super::is_absolute_uri(url)
        || system.contains(char::is_whitespace)
        || version.is_some_and(|v| v.is_empty() || v.contains('|'))
        || code.is_empty()
        || code.trim() != code
        || code.contains("  ")
        || code.chars().any(|c| c.is_whitespace() && c != ' ')
    {
        return None;
    }
    Some((url, version, code))
}

impl System {
    fn activity(&self, code: &str) -> Option<bool> {
        let Self::Complete { sensitive, codes } = self else {
            return None;
        };
        if *sensitive {
            codes.get(code)
        } else {
            codes.get(&code.to_lowercase())
        }
        .map(|inactive| !inactive)
    }

    fn missing(&self, code: &str) -> bool {
        matches!(self, Self::Complete { .. }) && self.activity(code).is_none()
    }
}

pub(super) struct ExplicitScope<'a> {
    index: &'a LocalTerminology,
    clauses: &'a [Clause],
}

impl ExplicitScope<'_> {
    // A primitive code carries no system. Check all explicit inclusions.
    // Unknown case policy and unresolved versions must not cause a rejection.
    pub(super) fn permits(&self, system: Option<&str>, version: Option<&str>, code: &str) -> bool {
        self.clauses.iter().any(|clause| {
            if system.is_some_and(|s| s != clause.system) {
                return false;
            }
            if let (Some(pin), Some(actual)) = (clause.version.as_deref(), version)
                && pin != actual
            {
                return true;
            }
            let resolved = resolve(
                &self.index.systems,
                &clause.system,
                version.or(clause.version.as_deref()),
            );
            if clause.codes.is_empty() {
                // Whole-system membership needs a complete, unambiguous release.
                return match resolved {
                    Some(cs @ System::Complete { .. }) => cs
                        .activity(code)
                        .is_some_and(|active| active || !clause.active_only),
                    _ => true,
                };
            }
            if clause.active_only && resolved.and_then(|cs| cs.activity(code)) == Some(false) {
                return false;
            }
            clause.codes.contains(code)
                || (!matches!(
                    resolved,
                    Some(System::Complete {
                        sensitive: true,
                        ..
                    })
                ) && clause.folded.contains(&code.to_lowercase()))
        })
    }
}

impl FhirValidator {
    /// Enable local Coding, filter and ConceptMap scope checks. With no external
    /// terminology service, also check required bindings to explicit lists and whole systems.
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
        if self.local_terminology.is_none() && self.core_codings.is_none() {
            return;
        }
        let Some(url) = value["system"].as_str() else {
            return;
        };
        let Some(index) = self
            .local_terminology
            .as_ref()
            .filter(|idx| idx.systems.contains_key(url))
        else {
            return self.check_core_coding(url, value, errors, path);
        };
        match resolve(&index.systems, url, value["version"].as_str()) {
            Some(System::Supplement) => errors.push(self.structural_issue(
                Code::InvalidValue,
                &format!("{path}.system"),
                format!("CodeSystem {url} is a supplement and cannot be used as Coding.system"),
            )),
            Some(system) => {
                if let Some(code) = value["code"].as_str().filter(|c| !c.is_empty())
                    && system.missing(code)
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
