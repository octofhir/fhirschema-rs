//! Inclusive Questionnaire answer limits and SDC unit comparisons.
//!
//! # Invariants
//! A partial calendar value that overlaps a boundary is indeterminate. Unit
//! labels are not conversion codes. Limit diagnostics never copy answer text.

use super::super::bounds::{quantity_order, temporal_order};
use super::{JsonValue, QItem, ValidationError, error, extensions, options::same_code};
use crate::reference::reference_resource_type;
use regex::{Regex, RegexBuilder};
use std::cmp::Ordering;

const CORE: &str = "http://hl7.org/fhir/StructureDefinition/";
const Q_MIN: &str = "http://hl7.org/fhir/uv/sdc/StructureDefinition/sdc-questionnaire-minQuantity";
const Q_MAX: &str = "http://hl7.org/fhir/uv/sdc/StructureDefinition/sdc-questionnaire-maxQuantity";

fn name(ext: &JsonValue) -> Option<&str> {
    ext["url"].as_str()?.strip_prefix(CORE)
}

pub(super) fn occurrence(obj: &serde_json::Map<String, JsonValue>, key: &str) -> Option<usize> {
    let ext = extensions(obj).find(|ext| name(ext) == Some(key))?;
    usize::try_from(ext["valueInteger"].as_u64()?).ok()
}

pub(super) struct Limits {
    regex: Option<Regex>,
    min_length: Option<u64>,
    max_length: Option<u64>,
    places: Option<u64>,
}

impl Limits {
    pub(super) fn new(item: &QItem<'_>) -> Self {
        let mut limits = Self {
            regex: None,
            min_length: None,
            max_length: item.obj.get("maxLength").and_then(JsonValue::as_u64),
            places: None,
        };
        for ext in extensions(item.obj) {
            match name(ext) {
                Some("minLength") => limits.min_length = ext["valueInteger"].as_u64(),
                Some("maxDecimalPlaces") => limits.places = ext["valueInteger"].as_u64(),
                Some("regex") => {
                    // Compile once per question. An unsupported pattern in the
                    // form cannot establish that any particular answer is invalid.
                    limits.regex = ext["valueString"]
                        .as_str()
                        .filter(|s| s.len() <= 8192)
                        .and_then(|s| {
                            RegexBuilder::new(&format!(r"\A(?:{s})\z"))
                                .size_limit(1024 * 1024)
                                .build()
                                .ok()
                        });
                }
                _ => {}
            }
        }
        limits
    }

    pub(super) fn check(
        &self,
        item: &QItem<'_>,
        key: &str,
        value: &JsonValue,
        path: &str,
        errors: &mut Vec<ValidationError>,
    ) {
        if matches!(key, "valueString" | "valueUri")
            && let Some(s) = value.as_str()
        {
            if self.min_length.is_some() || self.max_length.is_some() {
                let len = s.chars().count() as u64;
                if let Some(min) = self.min_length
                    && len < min
                {
                    errors.push(error(
                        path,
                        format!("Answer must contain at least {min} characters"),
                    ));
                }
                if let Some(max) = self.max_length
                    && len > max
                {
                    errors.push(error(
                        path,
                        format!("Answer must contain at most {max} characters"),
                    ));
                }
            }
            if self.regex.as_ref().is_some_and(|r| !r.is_match(s)) {
                errors.push(error(
                    path,
                    "Answer does not match the Questionnaire pattern".into(),
                ));
            }
            if key == "valueUri" && s.starts_with("urn:uuid:") && !super::super::RE_UUID.is_match(s)
            {
                errors.push(error(path, "Invalid UUID URN in URL answer".into()));
            }
        }
        if let Some(max) = self.places
            && matches!(key, "valueDecimal" | "valueQuantity")
        {
            let n = if key == "valueQuantity" {
                &value["value"]
            } else {
                value
            };
            if n.is_number() && decimal_places(n) > max {
                errors.push(error(path, format!("Answer exceeds {max} decimal places")));
            }
        }

        if key == "valueReference" {
            let reference = value["reference"].as_str().unwrap_or_default();
            if reference.chars().any(char::is_whitespace) {
                errors.push(error(path, "Reference contains whitespace".into()));
            }
            let mut types = extensions(item.obj)
                .filter(|e| name(e) == Some("questionnaire-referenceResource"))
                .filter_map(|e| e["valueCode"].as_str())
                .peekable();
            if types.peek().is_some()
                && let Some(ty) = reference_resource_type(reference)
                    .or_else(|| value["type"].as_str().map(str::to_owned))
                && !types.any(|allowed| allowed == ty)
            {
                errors.push(error(
                    path,
                    "Reference target type is not allowed by the Questionnaire".into(),
                ));
            }
        }
        if key == "valueQuantity" {
            let mut units = extensions(item.obj)
                .filter(|e| name(e) == Some("questionnaire-unitOption"))
                .filter_map(|e| e.get("valueCoding"))
                .peekable();
            if units.peek().is_some() && !units.any(|unit| same_code(value, unit)) {
                errors.push(error(
                    path,
                    "Quantity unit is not an allowed unit option".into(),
                ));
            }
        }
        for ext in extensions(item.obj) {
            let (bound, violation) = match (name(ext), ext["url"].as_str()) {
                (Some("minValue"), _) | (_, Some(Q_MIN)) => ("minimum", Ordering::Less),
                (Some("maxValue"), _) | (_, Some(Q_MAX)) => ("maximum", Ordering::Greater),
                _ => continue,
            };
            let Some(limit) = ext.get(key) else { continue };
            let order = match key {
                "valueInteger" => value.as_i64().zip(limit.as_i64()).map(|(a, b)| a.cmp(&b)),
                "valueDecimal" => value
                    .as_f64()
                    .zip(limit.as_f64())
                    .and_then(|(a, b)| a.partial_cmp(&b)),
                "valueDate" | "valueDateTime" | "valueTime" => value
                    .as_str()
                    .zip(limit.as_str())
                    .and_then(|(a, b)| temporal_order(a, b)),
                "valueQuantity" => match quantity_order(value, limit) {
                    Ok(order) => order,
                    Err(()) => {
                        errors.push(error(
                            path,
                            format!("Quantity lacks comparable coded units for the {bound}"),
                        ));
                        continue;
                    }
                },
                _ => continue,
            };
            if order == Some(violation) {
                errors.push(error(
                    path,
                    format!("Answer violates the inclusive {bound}"),
                ));
            }
        }
    }
}

/// The JSON value may already have lost lexical trailing zeros. Count the
/// represented decimal places including negative powers of ten.
fn decimal_places(n: &JsonValue) -> u64 {
    let text = n.to_string();
    let (mantissa, exp) = text
        .split_once(['e', 'E'])
        .map_or((text.as_str(), 0), |(m, e)| {
            (m, e.parse::<i64>().unwrap_or(0))
        });
    let digits = mantissa
        .split_once('.')
        .map_or(0, |(_, frac)| frac.trim_end_matches('0').len());
    (digits as i64 - exp).max(0) as u64
}

// Only literal REST resource references carry a reliable type segment.
pub(super) fn unknown_rest_type(reference: &str, release: crate::FhirVersion) -> Option<String> {
    if reference.contains(['?', '#']) || reference.chars().any(char::is_whitespace) {
        return None;
    }
    let base = reference
        .split_once("/_history/")
        .map_or(reference, |(base, _)| base);
    if !(base.starts_with("https://")
        || base.starts_with("http://")
        || base.matches('/').count() == 1)
    {
        return None;
    }
    let ty = reference_resource_type(reference)?;
    if !ty.chars().all(|c| c.is_ascii_alphanumeric()) || base.ends_with('/') {
        return None;
    }
    let schemas = crate::get_schemas(release);
    (!schemas.is_empty() && !schemas.get(&ty).is_some_and(|s| s.kind == "resource")).then_some(ty)
}
