//! Answer types, exclusive choices and local ValueSet membership.
//!
//! # Invariants
//! Only a fully enumerated contained ValueSet can prove non-membership offline.
//! A display label does not identify a code. Free text is a separate choice.

use super::{JsonValue, QItem, ValidationError, error, extensions};

#[derive(Clone, Copy, PartialEq)]
enum Constraint {
    Only,
    OrString,
    OrType,
}

fn constraint(item: &QItem<'_>) -> Constraint {
    let native = item.obj.get("answerConstraint").and_then(JsonValue::as_str);
    let cross_version = || {
        extensions(item.obj).find(|e| e["url"] ==
            "http://hl7.org/fhir/5.0/StructureDefinition/extension-Questionnaire.item.answerConstraint")
            .and_then(|e| e["valueCode"].as_str())
    };
    match native.or_else(cross_version) {
        Some("optionsOrType") => Constraint::OrType,
        Some("optionsOrString") => Constraint::OrString,
        None if item.item_type == "open-choice" => Constraint::OrString,
        _ => Constraint::Only,
    }
}

fn allowed_key(item: &QItem<'_>, key: &str) -> bool {
    match item.item_type {
        "boolean" => key == "valueBoolean",
        "decimal" => key == "valueDecimal",
        "integer" => key == "valueInteger",
        "date" => key == "valueDate",
        "dateTime" => key == "valueDateTime",
        "time" => key == "valueTime",
        "string" | "text" => key == "valueString",
        "url" => key == "valueUri",
        "attachment" => key == "valueAttachment",
        "quantity" => key == "valueQuantity",
        "reference" => key == "valueReference",
        "coding" => key == "valueCoding",
        "choice" | "open-choice" => {
            if item.obj.contains_key("answerValueSet") {
                return key == "valueCoding";
            }
            if let Some(options) = item.obj.get("answerOption").and_then(JsonValue::as_array)
                && !options.is_empty()
            {
                return options.iter().any(|opt| opt.get(key).is_some());
            }
            matches!(
                key,
                "valueCoding"
                    | "valueInteger"
                    | "valueDate"
                    | "valueTime"
                    | "valueString"
                    | "valueReference"
            )
        }
        _ => true,
    }
}

pub(super) fn same_code(a: &JsonValue, b: &JsonValue) -> bool {
    a["code"].is_string() && a["code"] == b["code"] && a["system"] == b["system"]
}

pub(super) fn matches_option(option: &JsonValue, key: &str, value: &JsonValue) -> bool {
    option.get(key).is_some_and(|v| match key {
        "valueCoding" => same_code(v, value),
        "valueReference" if v["reference"].is_string() => v["reference"] == value["reference"],
        _ => v == value,
    })
}

/// A filter, imported set or exclusion needs a terminology service. In those
/// cases absence from the literal concepts tells us nothing about membership.
fn outside_contained_set(form: &JsonValue, url: &str, answer: &JsonValue) -> bool {
    let Some(id) = url.strip_prefix('#') else {
        return false;
    };
    let Some(set) = form["contained"].as_array().and_then(|resources| {
        resources
            .iter()
            .find(|v| v["resourceType"] == "ValueSet" && v["id"] == id)
    }) else {
        return false;
    };
    let compose = &set["compose"];
    let Some(includes) = compose["include"].as_array() else {
        return false;
    };
    if includes.is_empty() || compose.get("exclude").is_some() || !answer["code"].is_string() {
        return false;
    }
    for include in includes {
        let Some(concepts) = include["concept"].as_array() else {
            return false;
        };
        if concepts.is_empty()
            || !include["system"].is_string()
            || include.get("filter").is_some()
            || include.get("valueSet").is_some()
            || concepts.iter().any(|c| !c["code"].is_string())
        {
            return false;
        }
        if (answer.get("system").is_none() || include["system"] == answer["system"])
            && concepts.iter().any(|c| c["code"] == answer["code"])
        {
            return false;
        }
    }
    true
}

pub(super) fn validate(
    item: &QItem<'_>,
    key: &str,
    value: &JsonValue,
    multiple: bool,
    path: &str,
    errors: &mut Vec<ValidationError>,
) -> bool {
    let mode = constraint(item);
    let free_text = mode == Constraint::OrString && key == "valueString";
    if !free_text && !allowed_key(item, key) {
        errors.push(error(
            path,
            format!(
                "Answer type '{key}' is invalid for item type '{}'",
                item.item_type
            ),
        ));
        return false;
    }

    if let Some(opts) = item.obj.get("answerOption").and_then(JsonValue::as_array) {
        let selected = opts.iter().find(|opt| matches_option(opt, key, value));
        if let Some(opt) = selected {
            if multiple
                && opt["extension"].as_array().is_some_and(|exts| {
                    exts.iter().any(|e| {
                    e["url"]
                        == "http://hl7.org/fhir/StructureDefinition/questionnaire-optionExclusive"
                        && e["valueBoolean"] == true
                })
                })
            {
                errors.push(error(
                    path,
                    "An exclusive answer option must be selected alone".into(),
                ));
            }
        } else if !free_text && mode != Constraint::OrType {
            errors.push(error(
                path,
                "Answer is not among the allowed answerOption values".into(),
            ));
        }
    } else if mode != Constraint::OrType
        && key == "valueCoding"
        && let Some(url) = item.obj.get("answerValueSet").and_then(JsonValue::as_str)
        && outside_contained_set(item.form, url, value)
    {
        errors.push(error(
            path,
            "Answer code is outside the contained answerValueSet".into(),
        ));
    }
    true
}

pub(super) fn external_check(
    item: &QItem<'_>,
    coding: &JsonValue,
    path: &str,
) -> Option<super::AnswerCheck> {
    if constraint(item) == Constraint::OrType
        || item.obj.contains_key("answerOption")
        || coding.get("version").is_some()
    {
        return None;
    }
    let url = item.obj.get("answerValueSet")?.as_str()?;
    let code = coding["code"].as_str()?;
    if code.is_empty() || url.starts_with('#') || url.is_empty() {
        return None;
    }
    Some(super::AnswerCheck {
        key: (
            url.to_owned(),
            code.to_owned(),
            coding["system"].as_str().map(str::to_owned),
        ),
        path: format!("{path}.valueCoding.code"),
    })
}
