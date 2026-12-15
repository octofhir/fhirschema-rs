//! Opt-in FHIRPath constraints from a trusted Questionnaire provider.
use super::{ValidationError, error, items};
use octofhir_fhir_model::FhirPathEvaluator;
use serde_json::Value;
use std::{collections::HashMap, sync::Arc};

const TARGET: &str = "http://hl7.org/fhir/StructureDefinition/targetConstraint";
const VARIABLE: &str = "http://hl7.org/fhir/StructureDefinition/variable";

fn extensions(node: &Value) -> impl Iterator<Item = &Value> {
    node["extension"].as_array().into_iter().flatten()
}

fn expression(value: &Value) -> Option<&str> {
    (value["language"] == "text/fhirpath")
        .then(|| value["expression"].as_str())
        .flatten()
}

// Keep variables inside the evaluator so empty collections and typed values
// survive without a lossy round trip through JSON.
fn bindings(form: &Value) -> String {
    let mut chain = String::new();
    for ext in extensions(form).filter(|e| e["url"] == VARIABLE) {
        let value = &ext["valueExpression"];
        if let (Some(name), Some(source)) = (value["name"].as_str(), expression(value))
            && !name.is_empty()
            && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            && !matches!(
                name,
                "resource" | "rootResource" | "questionnaire" | "qitem" | "context"
            )
        {
            chain.push_str(&format!("defineVariable('{name}', ({source}\n))."));
        }
    }
    chain
}

pub(crate) async fn check(
    form: &Arc<Value>,
    response: &Arc<Value>,
    evaluator: &dyn FhirPathEvaluator,
    errors: &mut Vec<ValidationError>,
    warnings: &mut Vec<ValidationError>,
) {
    let mut vars = HashMap::from([("questionnaire".to_owned(), form.clone())]);
    let prefix = bindings(form);
    let mut pending = vec![(
        form.as_ref(),
        response.as_ref(),
        String::from("QuestionnaireResponse"),
    )];
    while let Some((definition, answer, path)) = pending.pop() {
        for target in extensions(definition).filter(|e| e["url"] == TARGET) {
            let part = |key: &str| {
                extensions(target)
                    .find(|e| e["url"] == key)
                    .unwrap_or(&Value::Null)
            };
            let Some(source) = expression(&part("expression")["valueExpression"]) else {
                continue;
            };
            if definition["linkId"].is_string() {
                vars.insert("qitem".to_owned(), Arc::new(definition.clone()));
            }
            let query = if prefix.is_empty() {
                source.to_owned()
            } else {
                format!("{prefix}select(({source}\n))")
            };
            let result = evaluator
                .evaluate_constraint_with_variables(&query, response.clone(), &vars)
                .await;
            if matches!(result, Ok(true)) {
                continue;
            }
            let key = part("key")["valueId"].as_str();
            let human = part("human")["valueString"]
                .as_str()
                .unwrap_or("Questionnaire target constraint failed");
            let mut issue = error(
                &path,
                if result.is_err() {
                    format!(
                        "Could not evaluate target constraint {}",
                        key.unwrap_or("(unnamed)")
                    )
                } else {
                    human.to_owned()
                },
            );
            issue.constraint_key = key.map(str::to_owned);
            issue.constraint_expression = Some(source.to_owned());
            if result.is_err() || part("severity")["valueCode"] != "error" {
                issue.constraint_severity = Some("warning".into());
                warnings.push(issue);
            } else {
                errors.push(issue);
            }
        }
        // Apply item rules only where a corresponding response item exists.
        for (parent, base) in std::iter::once((answer, path.clone())).chain(
            answer["answer"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
                .map(|(i, a)| (a, format!("{path}.answer[{i}]"))),
        ) {
            for (i, child) in items(parent).iter().enumerate() {
                if let Some(id) = child["linkId"].as_str()
                    && let Some(def) = items(definition).iter().find(|d| d["linkId"] == id)
                {
                    pending.push((def, child, format!("{base}.item[{i}]")));
                }
            }
        }
    }
}
