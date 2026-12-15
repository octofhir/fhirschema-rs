//! Optional cross-resource checks against caller-supplied Measure definitions.
use super::{FhirSchemaErrorCode as Code, FhirValidator, ValidationError};
use serde_json::Value;
use std::collections::HashMap;

const SCORING: &str = "http://terminology.hl7.org/CodeSystem/measure-scoring";

#[derive(Default)]
pub(super) struct Measures(HashMap<String, HashMap<Option<String>, Value>>);

impl FhirValidator {
    /// Register a trusted Measure for local summary MeasureReport validation.
    /// An unversioned reference is checked only when one version is available.
    /// Registering the same canonical and version replaces the earlier definition.
    pub fn with_measure(mut self, measure: Value) -> Self {
        if measure["resourceType"] == "Measure"
            && let Some(url) = measure["url"].as_str().filter(|u| !u.is_empty())
        {
            self.measures
                .0
                .entry(url.to_owned())
                .or_default()
                .insert(measure["version"].as_str().map(str::to_owned), measure);
        }
        self
    }

    pub(super) fn check_measure_report(
        &self,
        report: &Value,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        if report["type"] != "summary"
            || !matches!(report["status"].as_str(), Some("complete" | "pending"))
        {
            return;
        }
        let Some(canonical) = report["measure"].as_str() else {
            return;
        };
        let (url, version) = canonical
            .split_once('|')
            .map_or((canonical, None), |(url, v)| (url, Some(v)));
        let Some(versions) = self.measures.0.get(url) else {
            return;
        };
        let measure = match version {
            Some(pin) => versions
                .iter()
                .find(|(v, _)| v.as_deref() == Some(pin))
                .map(|(_, m)| m),
            None if versions.len() == 1 => versions.values().next(),
            _ => None,
        };
        let Some(measure) = measure else { return };
        let Some(groups) = measure["group"].as_array() else {
            return;
        };
        for (i, group) in report["group"].as_array().into_iter().flatten().enumerate() {
            let mut candidates = groups
                .iter()
                .filter(|definition| matches_group(definition, group));
            let Some(definition) = candidates.next() else {
                continue;
            };
            if candidates.next().is_some() {
                continue;
            }
            // R5 allows the group to override the measure-wide scoring method.
            let scoring = definition.get("scoring").unwrap_or(&measure["scoring"]);
            if scoring["coding"].as_array().is_some_and(|codes| {
                codes
                    .iter()
                    .any(|c| c["system"] == SCORING && c["code"] == "cohort")
            }) && !has_score(group)
            {
                errors.push(self.structural_issue(
                    Code::CardinalityViolation,
                    &format!("{path}.group[{i}]"),
                    "A cohort summary requires a measureScore",
                ));
            }
        }
    }
}

fn matches_group(definition: &Value, report: &Value) -> bool {
    if let Some(link) = report["linkId"].as_str()
        && definition["linkId"] != link
    {
        return false;
    }
    let Some(codes) = report["code"]["coding"].as_array() else {
        return true;
    };
    let Some(expected) = definition["code"]["coding"].as_array() else {
        return report["linkId"].is_string() && definition["linkId"] == report["linkId"];
    };
    codes.iter().any(|c| {
        c["code"].is_string()
            && expected
                .iter()
                .any(|e| c["code"] == e["code"] && c["system"] == e["system"])
    })
}

// R4 uses a Quantity. Later releases use a choice, including primitive
// variants whose value may be supplied through an extension.
fn has_score(group: &Value) -> bool {
    [
        "measureScore",
        "measureScoreQuantity",
        "measureScoreDateTime",
        "measureScoreCodeableConcept",
        "measureScorePeriod",
        "measureScoreRange",
        "measureScoreDuration",
        "measureScoreBoolean",
        "measureScoreRatio",
        "_measureScoreDateTime",
        "_measureScoreBoolean",
    ]
    .iter()
    .any(|key| !group[*key].is_null())
}
