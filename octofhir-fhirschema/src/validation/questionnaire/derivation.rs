//! The direction of the response compatibility promise is defined by
//! http://hl7.org/fhir/questionnaire-derivationType. An extension must accept
//! the parent's answers. A constraint must produce answers the parent accepts.
use super::{JsonValue as Value, ValidationError, answer_value_key, error, items, options};
use crate::validation::FhirValidator;
use std::collections::HashMap;

const DERIVATION: &str = "http://hl7.org/fhir/StructureDefinition/questionnaire-derivationType";
const SYSTEM: &str = "http://hl7.org/fhir/questionnaire-derivationType";

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Complies,
    Extends,
}

fn mode(metadata: &Value) -> Option<Mode> {
    metadata["extension"].as_array()?.iter().find_map(|ext| {
        let coding = &ext["valueCoding"];
        if ext["url"] != DERIVATION || coding["system"] != SYSTEM {
            return None;
        }
        match coding["code"].as_str()? {
            "compliesWith" => Some(Mode::Complies),
            "extends" => Some(Mode::Extends),
            _ => None,
        }
    })
}

impl FhirValidator {
    pub(in crate::validation) async fn check_derivations(
        &self,
        form: &Value,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        let (Some(urls), Some(metadata)) = (
            form["derivedFrom"].as_array(),
            form["_derivedFrom"].as_array(),
        ) else {
            return;
        };
        for (url, meta) in urls.iter().zip(metadata) {
            let (Some(url), Some(mode)) = (url.as_str(), mode(meta)) else {
                continue;
            };
            let Some(base) = self.resolve_questionnaire(form, url).await else {
                continue;
            };
            if base["resourceType"] == "Questionnaire" {
                compare_items(&base, form, mode, path, errors);
            }
        }
    }
}

fn required(item: &Value) -> bool {
    // Omission cannot be diagnosed without evaluating the condition.
    item["required"] == true && item.get("enableWhen").is_none()
}

fn compare_items(
    base: &Value,
    derived: &Value,
    mode: Mode,
    path: &str,
    errors: &mut Vec<ValidationError>,
) {
    let mut inherited: HashMap<_, _> = items(base)
        .iter()
        .enumerate()
        .filter_map(|(index, item)| Some((item["linkId"].as_str()?, (index, item))))
        .collect();
    let mut previous = None;
    for (index, item) in items(derived).iter().enumerate() {
        let Some(id) = item["linkId"].as_str() else {
            continue;
        };
        let at = format!("{path}.item[{index}]");
        let Some((position, parent)) = inherited.remove(id) else {
            if mode == Mode::Complies || required(item) {
                errors.push(error(
                    &at,
                    format!("Unexpected item '{id}' for this derivation"),
                ));
            }
            continue;
        };
        if mode == Mode::Complies && previous.is_some_and(|last| position < last) {
            errors.push(error(
                &at,
                format!("Item '{id}' is out of order relative to its parent Questionnaire"),
            ));
        }
        previous = Some(position);
        if let Some(ty) = parent["type"].as_str()
            && item["type"].is_string()
            && item["type"] != ty
        {
            errors.push(error(
                &format!("{at}.type"),
                format!("Item '{id}' must preserve type '{ty}'"),
            ));
        }
        let (source, target) = match mode {
            Mode::Complies => (item, parent),
            Mode::Extends => (parent, item),
        };
        if source["repeats"] == true && target["repeats"] != true {
            errors.push(error(
                &format!("{at}.repeats"),
                format!("Item '{id}' has incompatible repeatability"),
            ));
        }
        if required(target) && !required(source) && source.get("enableWhen").is_none() {
            errors.push(error(
                &format!("{at}.required"),
                format!("Item '{id}' has incompatible required status"),
            ));
        }
        compare_options(source, target, &at, errors);
        if item.get("item").is_some() || parent.get("item").is_some() {
            compare_items(parent, item, mode, &at, errors);
        }
    }
    // Iterate in declaration order so missing-item diagnostics are stable.
    for parent in items(base) {
        if let Some(id) = parent["linkId"].as_str()
            && inherited.contains_key(id)
            && (mode == Mode::Extends || required(parent))
        {
            errors.push(error(path, format!("Missing inherited item '{id}'")));
        }
    }
}

fn compare_options(source: &Value, target: &Value, path: &str, errors: &mut Vec<ValidationError>) {
    // Imported value sets and open choices do not establish a closed list.
    if [source, target].iter().any(|item| {
        item.get("answerValueSet").is_some()
            || item["type"] == "open-choice"
            || matches!(
                item["answerConstraint"].as_str(),
                Some("optionsOrType" | "optionsOrString")
            )
    }) {
        return;
    }
    let Some(allowed) = target["answerOption"].as_array().filter(|a| !a.is_empty()) else {
        return;
    };
    let at = format!("{path}.answerOption");
    let Some(options) = source["answerOption"].as_array().filter(|a| !a.is_empty()) else {
        errors.push(error(
            &at,
            "Derivation does not preserve the permitted answer options".into(),
        ));
        return;
    };
    for option in options {
        if let Some(key) = option.as_object().and_then(answer_value_key)
            && !allowed
                .iter()
                .any(|candidate| options::matches_option(candidate, key, &option[key]))
        {
            errors.push(error(
                &at,
                "Answer option is incompatible with the declared derivation".into(),
            ));
        }
    }
}
