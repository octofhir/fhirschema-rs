//! Check locally resolvable structuredefinition-compliesWithProfile claims.
//! Missing dependencies do not establish a contradiction. Only explicitly enumerated
//! contained ValueSets are compared. No general FHIRPath implication is attempted.
use super::{Code, FhirValidator, ValidationError, elements};
use crate::types::{FhirSchemaElement as Element, FhirSchemaSliceMatch, FhirSchemaSlicing};
use crate::validation::compiler::MAX_EXPANSION_DEPTH;
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc};

const CLAIM: &str =
    "http://hl7.org/fhir/StructureDefinition/structuredefinition-compliesWithProfile";

impl FhirValidator {
    pub(super) async fn check_compliance(&self, sd: &Value, errors: &mut Vec<ValidationError>) {
        let claims: Vec<_> = sd["extension"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
            .filter(|(_, ext)| ext["url"] == CLAIM)
            .filter_map(|(index, ext)| Some((index, ext["valueCanonical"].as_str()?)))
            .collect();
        if claims.is_empty()
            || !sd["baseDefinition"].is_string()
            || sd["derivation"] != "constraint"
            || !sd["differential"]["element"].is_array()
        {
            return;
        }
        // A single path string can describe a much deeper tree than the
        // input JSON. Apply the compiler's depth limit before translation.
        if elements(sd, "differential").iter().any(|row| {
            ["id", "path"]
                .iter()
                .filter_map(|key| row[*key].as_str())
                .any(|s| s.split('.').nth(MAX_EXPANSION_DEPTH + 1).is_some())
        }) {
            return;
        }
        let Ok(definition) = serde_json::from_value(sd.clone()) else {
            return;
        };
        let Ok(profile) = crate::translate(definition, None) else {
            return;
        };
        let profile = Arc::new(profile);
        let Some(actual) = self.compiler.profile_rules(&profile).await else {
            return;
        };
        for (index, canonical) in claims {
            let (url, version) = canonical
                .split_once('|')
                .map_or((canonical, None), |(url, version)| (url, Some(version)));
            let Some(claimed) = self.compiler.schema_provider().get_schema_by_url(url).await else {
                continue;
            };
            if claimed.url != url
                || version.is_some_and(|v| claimed.version.as_deref() != Some(v))
                || profile.type_name != claimed.type_name
            {
                continue;
            }
            if let Some(target) = self.compiler.profile_rules(&claimed).await
                && let Err(reason) = compare(&profile.type_name, &actual, &target).and_then(|()| {
                    if let Some(bindings) = self.structure_interfaces.bindings.get(url) {
                        bindings.check(sd, claimed.version.as_deref(), &actual)?;
                    }
                    Ok(())
                })
            {
                errors.push(self.structural_issue(
                    Code::InvalidValue,
                    &format!("StructureDefinition.extension[{index}].valueCanonical"),
                    format!("Profile does not comply with {canonical}: {reason}"),
                ));
            }
        }
    }
}

fn strength(element: &Element) -> Option<u8> {
    Some(match element.binding.as_ref()?.strength.as_str() {
        "required" => 3,
        "extensible" => 2,
        "preferred" => 1,
        "example" => 0,
        _ => return None,
    })
}

fn compare(path: &str, actual: &Element, target: &Element) -> Result<(), String> {
    if let Some(key) = target
        .constraint
        .iter()
        .flatten()
        .filter(|(_, rule)| rule.severity == "error" && !rule.expression.is_empty())
        .filter(|(_, rule)| {
            !actual.constraint.iter().flatten().any(|(_, local)| {
                local.severity == "error" && local.expression.trim() == rule.expression.trim()
            })
        })
        .map(|(key, _)| key)
        .min()
    {
        return Err(format!("{path} lacks required invariant {key}"));
    }
    if let Some((local, required)) = strength(actual).zip(strength(target))
        && local < required
    {
        return Err(format!("{path} has a weaker binding strength"));
    }
    if let Some(expected) = &target.pattern {
        let satisfies = actual.pattern.as_ref().is_some_and(|local| {
            local.type_name == expected.type_name
                && if target.pattern_exact == Some(true) {
                    actual.pattern_exact == Some(true) && local.value == expected.value
                } else {
                    FhirValidator::deep_partial_match(&local.value, &expected.value)
                }
        });
        if !satisfies {
            return Err(format!(
                "{path} does not preserve the fixed value or pattern"
            ));
        }
    }

    // A deterministic first diagnostic per claim, even with several conflicts.
    let mut children = target.elements.iter().flatten().collect::<Vec<_>>();
    children.sort_unstable_by_key(|(name, _)| *name);
    for (name, expected) in children {
        let Some(local) = actual.elements.as_ref().and_then(|m| m.get(name)) else {
            // Nested fields of an unexpanded datatype can have inherited rules.
            continue;
        };
        let child = format!("{path}.{name}");
        let bounds = |parent: &Element, field: &Element| {
            let required = parent
                .required
                .as_ref()
                .is_some_and(|names| names.contains(name));
            let excluded = parent
                .excluded
                .as_ref()
                .is_some_and(|names| names.contains(name));
            let min = field.min.unwrap_or(0).max(i32::from(required));
            let max = if excluded { Some(0) } else { field.max };
            (min, max)
        };
        let (min, max) = bounds(actual, local);
        let (low, high) = bounds(target, expected);
        if max != Some(0)
            && let (Some(slices), Some(claimed)) = (&local.slicing, &expected.slicing)
        {
            compare_slices(&child, max, slices, claimed)?;
        }
        if min < low || max.is_some_and(|m| m < low) {
            return Err(format!("{child} does not enforce minimum {low}"));
        }
        if let Some(limit) = high
            && (max.is_some_and(|m| m > limit)
                || max.is_none() && (local.array == Some(true) || limit == 0))
        {
            return Err(format!(
                "{child} permits more than the claimed maximum {limit}"
            ));
        }
        // A prohibited optional field cannot violate its content constraints.
        if max != Some(0) {
            compare(&child, local, expected)?;
        }
    }
    Ok(())
}

type SliceValues<'a> = BTreeMap<Vec<&'a str>, (&'a str, &'a FhirSchemaSliceMatch)>;

// Only index fully discriminated, unique string values. The slice name is
// local to a profile. Complex, partial and overlapping keys are inconclusive.
fn value_slices(slicing: &FhirSchemaSlicing) -> Option<(Vec<&str>, SliceValues<'_>)> {
    let discs = slicing.discriminator.as_deref()?;
    if discs.is_empty()
        || discs
            .iter()
            .any(|d| !matches!(d.type_name.as_str(), "value" | "pattern"))
    {
        return None;
    }
    let mut paths: Vec<_> = discs.iter().map(|d| d.path.as_str()).collect();
    paths.sort_unstable();
    if paths.windows(2).any(|pair| pair[0] == pair[1]) {
        return None;
    }
    let mut values = BTreeMap::new();
    for (name, slice) in slicing.slices.as_ref()? {
        let matches = slice.match_value.as_ref()?;
        let value = paths
            .iter()
            .map(|path| matches.get(*path)?.as_str())
            .collect::<Option<Vec<_>>>()?;
        if values.insert(value, (name.as_str(), slice)).is_some() {
            return None;
        }
    }
    Some((paths, values))
}

fn compare_slices(
    path: &str,
    parent_max: Option<i32>,
    actual: &FhirSchemaSlicing,
    target: &FhirSchemaSlicing,
) -> Result<(), String> {
    let closed = target.rules.as_deref() == Some("closed");
    if closed && matches!(actual.rules.as_deref(), Some("open" | "openAtEnd")) {
        return Err(format!("{path} must preserve closed slicing"));
    }
    let (Some((a, ours)), Some((b, theirs))) = (value_slices(actual), value_slices(target)) else {
        return Ok(());
    };
    if a != b {
        return Ok(());
    }
    for (value, (name, required)) in &theirs {
        let local = ours.get(value).map(|(_, slice)| *slice);
        let min = local.and_then(|s| s.min).unwrap_or(0);
        if min < required.min.unwrap_or(0) {
            return Err(format!(
                "{path}:{name} does not enforce the required slice minimum"
            ));
        }
        if let Some(local) = local
            && let Some(limit) = required.max
            && parent_max.is_none_or(|m| m > limit)
            && local.max.is_none_or(|m| m > limit)
        {
            return Err(format!(
                "{path}:{name} exceeds the claimed slice maximum {limit}"
            ));
        }
    }
    if closed {
        for (value, (name, slice)) in ours {
            if !theirs.contains_key(&value) && slice.max != Some(0) {
                return Err(format!(
                    "{path}:{name} is outside the claimed closed slicing"
                ));
            }
        }
    }
    Ok(())
}
