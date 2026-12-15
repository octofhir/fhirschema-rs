//! Conservative checks for SearchParameters in a known core model.
use super::{FhirSchemaErrorCode as Code, FhirValidator, ValidationError, base_type_covers};
use crate::{FhirVersion, get_schemas, types::versioned_targets::outside};
use serde_json::Value;
use std::{collections::HashMap, sync::LazyLock};

type Index = HashMap<&'static str, (&'static str, &'static str)>;

fn parent(release: FhirVersion, url: &str) -> Option<(&'static str, &'static str)> {
    let suffix = url.strip_prefix("http://hl7.org/fhir/SearchParameter/")?;
    let (key, pin) = suffix
        .split_once('|')
        .map_or((suffix, None), |(k, v)| (k, Some(v)));
    if pin.is_some_and(|v| {
        FhirVersion::parse(v) != Some(release)
            || crate::get_schema(release, "SearchParameter").and_then(|s| s.version.as_deref())
                != Some(v)
    }) {
        return None;
    }
    macro_rules! index {
        ($name:literal) => {{
            static INDEX: LazyLock<Index> = LazyLock::new(|| {
                include_str!(concat!("../../precompiled_schemas/", $name, "_search.tsv"))
                    .lines()
                    .map(|row| {
                        let (key, rest) = row.split_once('\t').unwrap();
                        (key, rest.split_once('\t').unwrap())
                    })
                    .collect()
            });
            INDEX.get(key).copied()
        }};
    }
    match release {
        #[cfg(fhirschema_r4)]
        FhirVersion::R4 => index!("r4"),
        #[cfg(fhirschema_r4b)]
        FhirVersion::R4B => index!("r4b"),
        #[cfg(fhirschema_r5)]
        FhirVersion::R5 => index!("r5"),
        #[cfg(fhirschema_r6)]
        FhirVersion::R6 => index!("r6"),
        #[allow(unreachable_patterns)]
        _ => None,
    }
}

impl FhirValidator {
    pub(super) fn check_search_model(
        &self,
        sp: &Value,
        release: FhirVersion,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        let schemas = get_schemas(release);
        if schemas.is_empty() {
            return;
        }
        let inherited = sp["derivedFrom"].as_str().and_then(|u| parent(release, u));
        if let Some((kind, _)) = inherited
            && sp["type"].as_str().is_some_and(|t| t != kind)
        {
            errors.push(self.structural_issue(
                Code::InvalidValue,
                &format!("{path}.type"),
                format!("The parent search parameter requires type '{kind}'"),
            ));
        }
        let mut active = Vec::new();
        for (i, entry) in sp["base"].as_array().into_iter().flatten().enumerate() {
            let Some(base) = entry.as_str() else { continue };
            if outside(&sp["_base"][i], release) {
                continue;
            }
            if !schemas.get(base).is_some_and(|s| s.kind == "resource") {
                errors.push(self.structural_issue(
                    Code::InvalidValue,
                    &format!("{path}.base[{i}]"),
                    format!("Unknown search base '{base}' in {}", release.as_str()),
                ));
                continue;
            }
            active.push(base);
            if let Some((_, allowed)) = inherited
                && !allowed.split(',').any(|name| base_type_covers(name, base))
            {
                errors.push(self.structural_issue(
                    Code::InvalidValue,
                    &format!("{path}.base[{i}]"),
                    format!("Search base '{base}' is outside the parent bases [{allowed}]"),
                ));
            }
        }
        // Avoid interpreting arbitrary FHIRPath. Check only unions consisting
        // entirely of direct, type-qualified fields.
        let Some(expression) = sp["expression"].as_str() else {
            return;
        };
        if active.is_empty() {
            return;
        }
        let mut issue = None;
        for branch in expression.split('|') {
            let Some((root, field)) = branch.trim().split_once('.') else {
                return;
            };
            if field.is_empty() || !field.bytes().all(|b| b.is_ascii_alphanumeric()) {
                return;
            }
            let Some(schema) = schemas.get(root).filter(|s| s.kind == "resource") else {
                return;
            };
            if !active
                .iter()
                .any(|base| base_type_covers(base, root) || base_type_covers(root, base))
            {
                issue = Some(format!(
                    "Expression root '{root}' is outside the declared search bases"
                ));
                continue;
            }
            let mut current = schema;
            loop {
                if current
                    .elements
                    .as_ref()
                    .is_some_and(|fields| fields.contains_key(field))
                {
                    break;
                }
                let Some(url) = current.base.as_deref() else {
                    issue = Some(format!("Unknown search field '{root}.{field}'"));
                    break;
                };
                let Some(next) = schemas.get(url.rsplit('/').next().unwrap_or_default()) else {
                    return;
                };
                current = next;
            }
        }
        if let Some(message) = issue {
            errors.push(self.structural_issue(
                Code::InvalidValue,
                &format!("{path}.expression"),
                message,
            ));
        }
    }
}

impl FhirValidator {
    /// Check both system-wide and resource-specific search declarations.
    pub(super) fn check_capability_search(
        &self,
        statement: &Value,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        let Some(release) = self.core_release else {
            return;
        };
        let mut check = |owner: &Value, base: &str| {
            for (i, param) in owner["searchParam"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                if let Some(url) = param["definition"].as_str()
                    && let Some((kind, _)) = parent(release, url)
                    && param["type"].as_str().is_some_and(|ty| ty != kind)
                {
                    errors.push(self.structural_issue(
                        Code::InvalidValue,
                        &format!("{base}.searchParam[{i}].type"),
                        format!("Search parameter {url} requires type '{kind}'"),
                    ));
                }
            }
        };
        for (i, rest) in statement["rest"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let at = format!("{path}.rest[{i}]");
            check(rest, &at);
            for (j, resource) in rest["resource"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                check(resource, &format!("{at}.resource[{j}]"));
            }
        }
    }
}
