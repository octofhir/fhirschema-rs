//! ValueSet parameter expressions belong to filter.value. Check their syntax
//! through the configured evaluator without executing user-supplied expressions.
use super::{Code, FhirValidator, ValidationError, Value};
use regex::Regex;
use std::{collections::HashSet, sync::LazyLock};

const DECLARATION: &str = "http://hl7.org/fhir/tools/StructureDefinition/valueset-parameter";
const EXPRESSION: &str = "http://hl7.org/fhir/StructureDefinition/cqf-expression";

pub(super) fn parameter_names(resource: &Value) -> HashSet<&str> {
    resource["extension"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|e| e["url"] == DECLARATION)
        .flat_map(|e| e["extension"].as_array().into_iter().flatten())
        .filter(|e| e["url"] == "name")
        .filter_map(|e| e["valueCode"].as_str())
        .collect()
}

// Skip quoted strings, delimited identifiers and comments when finding %names.
// A hyphen can be part of a parameter code, such as %include-retired.
static REFERENCES: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?s)'(?:\\.|[^'\\])*'|`(?:\\.|[^`\\])*`|",
        r"//[^\r\n]*|/\*.*?\*/|",
        r"%(?:`([^`\\]+)`|([A-Za-z_][A-Za-z0-9_-]*))",
    ))
    .unwrap()
});

fn unknown_parameter<'a>(expression: &'a str, names: &HashSet<&str>) -> Option<&'a str> {
    for captures in REFERENCES.captures_iter(expression) {
        let Some(token) = captures.get(1).or_else(|| captures.get(2)) else {
            continue;
        };
        let name = token.as_str();
        if names.contains(name)
            || matches!(
                name,
                "resource"
                    | "rootResource"
                    | "context"
                    | "ucum"
                    | "sct"
                    | "loinc"
                    | "terminologies"
                    | "server"
                    | "factory"
            )
            || name.starts_with("vs-")
            || name.starts_with("ext-")
        {
            continue;
        }
        // %n-1 may instead mean subtraction from a declared variable.
        if captures.get(2).is_some()
            && name
                .split_once('-')
                .is_some_and(|(prefix, _)| names.contains(prefix))
        {
            continue;
        }
        return Some(name);
    }
    None
}

impl FhirValidator {
    pub(super) async fn check_filter_expressions(
        &self,
        filters: &[Value],
        names: &HashSet<&str>,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        for (j, filter) in filters.iter().enumerate() {
            let Some(exts) = filter["_value"]["extension"].as_array() else {
                continue;
            };
            for (k, ext) in exts.iter().enumerate() {
                if ext["url"] != EXPRESSION {
                    continue;
                }
                let value = &ext["valueExpression"];
                let at = format!("{path}.filter[{j}]._value.extension[{k}].valueExpression");
                if let Some(language) = value["language"].as_str()
                    && language != "text/fhirpath"
                {
                    errors.push(self.structural_issue(
                        Code::InvalidValue,
                        &format!("{at}.language"),
                        "A ValueSet filter expression must use text/fhirpath",
                    ));
                    continue;
                }
                let Some(expression) = value["expression"].as_str() else {
                    continue;
                };
                if let Some(engine) = &self.fhirpath_evaluator
                    && let Ok(result) = engine.validate_expression(expression).await
                    && !result.is_valid
                {
                    let reason = result
                        .errors
                        .first()
                        .map_or("Invalid syntax", |e| e.message.as_str());
                    errors.push(self.structural_issue(
                        Code::InvalidValue,
                        &format!("{at}.expression"),
                        format!("Invalid filter FHIRPath: {reason}"),
                    ));
                } else if let Some(name) = unknown_parameter(expression, names) {
                    errors.push(self.structural_issue(
                        Code::InvalidValue,
                        &format!("{at}.expression"),
                        format!("Unknown ValueSet filter parameter '{name}'"),
                    ));
                }
            }
        }
    }
}
