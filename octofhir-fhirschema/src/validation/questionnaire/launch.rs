//! Per-validation SDC launch variables. Never cache patient data on a validator.
use super::{ValidationError, error, items};
use octofhir_fhir_model::FhirPathEvaluator;
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

const LAUNCH: &str =
    "http://hl7.org/fhir/uv/sdc/StructureDefinition/sdc-questionnaire-launchContext";
const ENABLE: &str =
    "http://hl7.org/fhir/uv/sdc/StructureDefinition/sdc-questionnaire-enableWhenExpression";

pub(crate) async fn disabled_items(
    form: &Arc<Value>,
    response: Option<&Arc<Value>>,
    evaluator: Option<&dyn FhirPathEvaluator>,
    supplied: &HashMap<String, Arc<Value>>,
    errors: &mut Vec<ValidationError>,
) -> HashSet<String> {
    let mut disabled = HashSet::new();
    let mut vars = HashMap::new();
    for declaration in form["extension"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["url"] == LAUNCH)
    {
        let Some(parts) = declaration["extension"].as_array() else {
            continue;
        };
        let Some(name) = parts.iter().find(|e| e["url"] == "name").and_then(|e| {
            e["valueCoding"]["code"]
                .as_str()
                .or_else(|| e["valueId"].as_str())
        }) else {
            continue;
        };
        if matches!(
            name,
            "resource" | "rootResource" | "context" | "questionnaire" | "qitem"
        ) {
            continue;
        }
        let Some(value) = supplied.get(name) else {
            continue;
        };
        let kind = value["resourceType"].as_str();
        if !kind.is_some_and(|kind| {
            !kind.is_empty()
                && parts.iter().any(|p| {
                    p["url"] == "type"
                        && p["valueCode"]
                            .as_str()
                            .is_some_and(|ty| ty == kind || ty == "Resource")
                })
        }) {
            errors.push(error(
                "QuestionnaireResponse.questionnaire",
                format!("Launch context '{name}' requires a resource of a declared type"),
            ));
            continue;
        }
        vars.insert(name.to_owned(), value.clone());
    }
    if vars.is_empty() {
        return disabled;
    }
    let (Some(evaluator), Some(response)) = (evaluator, response) else {
        return disabled;
    };
    vars.insert("questionnaire".to_owned(), form.clone());
    let mut pending = vec![items(form)];
    while let Some(level) = pending.pop() {
        for item in level {
            if !items(item).is_empty() {
                pending.push(items(item));
            }
            let Some(id) = item["linkId"].as_str() else {
                continue;
            };
            for ext in item["extension"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|e| e["url"] == ENABLE)
            {
                let expression = &ext["valueExpression"];
                if expression["language"] != "text/fhirpath" {
                    continue;
                }
                let Some(source) = expression["expression"].as_str() else {
                    continue;
                };
                // Only an explicit false disables an item. Missing variables,
                // evaluation failures and empty results are inconclusive.
                if matches!(
                    evaluator
                        .evaluate_constraint_with_variables(source, response.clone(), &vars)
                        .await,
                    Ok(false)
                ) {
                    disabled.insert(id.to_owned());
                }
            }
        }
    }
    disabled
}
