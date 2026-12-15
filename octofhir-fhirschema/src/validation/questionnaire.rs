//! QuestionnaireResponse validation against its Questionnaire.
//!
//! When a `QuestionnaireResponse` carries a `questionnaire` canonical (or a
//! contained Questionnaire via `#id`), the response is validated against the
//! form definition. Checks cover nested group and answer scopes, answer types,
//! local options, extension-defined limits and attachment metadata.
//! Required, unknown and disabled items are controlled by [`QrStrictness`].

mod derivation;
pub(super) mod launch;
mod limits;
mod options;
pub(super) mod targets;
mod terminology;
pub(super) use terminology::{AnswerCheck, check_codes};

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value as JsonValue;

use super::{FhirSchemaErrorCode, ValidationError};

/// Resolves a `Questionnaire` canonical URL to its JSON definition.
///
/// Used to validate a `QuestionnaireResponse` against the form it claims to
/// answer. Contained questionnaires (`#id`) are resolved directly from the
/// response and do not require a provider.
#[async_trait]
pub trait QuestionnaireProvider: Send + Sync {
    /// Resolve a `Questionnaire` by canonical URL (an optional `|version`
    /// suffix may be present). Return `None` when it cannot be resolved; the
    /// validator then skips form-based checks rather than failing.
    async fn resolve(&self, canonical: &str) -> Option<Arc<JsonValue>>;
}

/// Which validator-convention checks to enforce, on top of the always-on
/// normative checks. Defaults to the safest set (normative only).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct QrStrictness {
    /// Error when a response `item.linkId` has no matching Questionnaire item.
    pub unknown_link_id: bool,
    /// Error when a required, enabled item has no answer.
    pub required_missing: bool,
    /// Error when an `enableWhen`-disabled item carries an answer.
    pub disabled_answered: bool,
}

impl QrStrictness {
    /// Mirror the HL7 Java validator: enable the convention checks too.
    pub fn java_like() -> Self {
        Self {
            unknown_link_id: true,
            required_missing: true,
            disabled_answered: true,
        }
    }
}

struct QItem<'a> {
    form: &'a JsonValue,
    obj: &'a serde_json::Map<String, JsonValue>,
    item_type: &'a str,
}

fn extensions(obj: &serde_json::Map<String, JsonValue>) -> impl Iterator<Item = &JsonValue> {
    obj.get("extension")
        .and_then(JsonValue::as_array)
        .into_iter()
        .flatten()
}

fn items(value: &JsonValue) -> &[JsonValue] {
    value["item"].as_array().map_or(&[], Vec::as_slice)
}

/// The `value[x]` key present on an answer object, if any (e.g. `valueBoolean`).
fn answer_value_key(answer: &serde_json::Map<String, JsonValue>) -> Option<&str> {
    answer
        .keys()
        .map(String::as_str)
        .find(|k| k.starts_with("value"))
}

fn path_vec(path: &str) -> Vec<JsonValue> {
    if path.is_empty() {
        vec![]
    } else {
        path.split('.')
            .map(|s| JsonValue::String(s.to_string()))
            .collect()
    }
}

fn error(path: &str, message: String) -> ValidationError {
    ValidationError {
        error_type: FhirSchemaErrorCode::QuestionnaireViolation.to_string(),
        path: path_vec(path),
        message: Some(message),
        value: None,
        expected: None,
        got: None,
        schema_path: None,
        constraint_key: None,
        constraint_expression: None,
        constraint_severity: Some("error".to_string()),
    }
}

/// Validate a QuestionnaireResponse (`qr`) against its `questionnaire`
/// definition, appending any violations to `errors`.
pub fn validate_questionnaire_response(
    qr: &JsonValue,
    questionnaire: &JsonValue,
    strictness: QrStrictness,
    errors: &mut Vec<ValidationError>,
) {
    validate_with_model(
        qr,
        questionnaire,
        strictness,
        None,
        false,
        &HashSet::new(),
        errors,
    );
}

pub(super) fn validate_with_model(
    qr: &JsonValue,
    questionnaire: &JsonValue,
    strictness: QrStrictness,
    release: Option<crate::FhirVersion>,
    remote: bool,
    disabled: &HashSet<String>,
    errors: &mut Vec<ValidationError>,
) -> Vec<AnswerCheck> {
    let mut checks = Vec::new();
    let mut answers = HashMap::new();
    if let Some(qr_items) = qr.get("item") {
        collect_qr_answers(qr_items, &mut answers);
    }
    Response {
        checks: remote.then_some(&mut checks),
        disabled,
        release,
        form: questionnaire,
        scopes: vec![answers],
        draft: qr["status"] == "in-progress",
        strictness,
        errors,
    }
    .validate_scope(
        items(questionnaire),
        items(qr),
        "QuestionnaireResponse.item",
    );
    checks
}

type AnswerIndex<'a> = HashMap<&'a str, Vec<&'a serde_json::Map<String, JsonValue>>>;

struct Response<'a, 'e> {
    checks: Option<&'e mut Vec<AnswerCheck>>,
    disabled: &'e HashSet<String>,
    release: Option<crate::FhirVersion>,
    form: &'a JsonValue,
    scopes: Vec<AnswerIndex<'a>>,
    draft: bool,
    strictness: QrStrictness,
    errors: &'e mut Vec<ValidationError>,
}

impl QItem<'_> {
    fn check_occurrences(
        &self,
        matches: &[(usize, &JsonValue)],
        path: &str,
        enabled: bool,
        draft: bool,
        strictness: QrStrictness,
        errors: &mut Vec<ValidationError>,
    ) -> usize {
        let id = self.obj["linkId"].as_str().unwrap_or_default();
        let is_group = self.item_type == "group";
        let count = if is_group {
            matches.len()
        } else {
            matches
                .iter()
                .filter_map(|(_, r)| r["answer"].as_array())
                .map(Vec::len)
                .sum()
        };
        let repeated = self.obj.get("repeats") == Some(&JsonValue::Bool(true));
        let item_path = || {
            matches
                .first()
                .map_or_else(|| path.to_owned(), |(i, _)| format!("{path}[{i}]"))
        };
        if enabled {
            let min = limits::occurrence(self.obj, "questionnaire-minOccurs").unwrap_or(0);
            let max = limits::occurrence(self.obj, "questionnaire-maxOccurs");
            let missing = if is_group {
                !matches.iter().any(|(_, group)| !items(group).is_empty())
            } else {
                count == 0
            };
            if !draft
                && strictness.required_missing
                && self.obj.get("required") == Some(&JsonValue::Bool(true))
                && missing
            {
                errors.push(error(
                    &item_path(),
                    format!("required item '{id}' has no answer"),
                ));
            } else if !draft && count < min {
                errors.push(error(
                    &item_path(),
                    format!("Item '{id}' needs at least {min} occurrences"),
                ));
            }
            if !repeated && count > 1 {
                errors.push(error(
                    &item_path(),
                    format!("Item '{id}' does not allow repeats"),
                ));
            } else if let Some(limit) = max
                && count > limit
            {
                errors.push(error(
                    &item_path(),
                    format!("Item '{id}' allows at most {limit} occurrences"),
                ));
            }
        } else if strictness.disabled_answered && count > 0 {
            errors.push(error(
                &item_path(),
                format!("Item '{id}' is answered but disabled by enableWhen"),
            ));
        }

        count
    }
}

impl<'a> Response<'a, '_> {
    /// Match siblings only. Every group repetition and each individual answer
    /// owns its own child scope. An absent optional parent has no child scope.
    fn validate_scope(
        &mut self,
        questions: &'a [JsonValue],
        responses: &'a [JsonValue],
        path: &str,
    ) {
        let mut by_id = HashMap::<&str, Vec<(usize, &JsonValue)>>::new();
        for (i, response) in responses.iter().enumerate() {
            if let Some(id) = response["linkId"].as_str() {
                by_id.entry(id).or_default().push((i, response));
            }
        }
        // A sibling in this repetition shadows answers in other repetitions,
        // even when the sibling has no answer here.
        let mut local_answers = AnswerIndex::new();
        if questions
            .iter()
            .any(|q| q.get("enableWhen").is_some() || !items(q).is_empty())
        {
            for id in questions.iter().filter_map(|q| q["linkId"].as_str()) {
                let answers = by_id
                    .get(id)
                    .into_iter()
                    .flatten()
                    .filter_map(|(_, r)| r["answer"].as_array())
                    .flatten()
                    .filter_map(JsonValue::as_object)
                    .collect();
                local_answers.insert(id, answers);
            }
        }
        self.scopes.push(local_answers);
        for question in questions {
            let (Some(obj), Some(id)) = (question.as_object(), question["linkId"].as_str()) else {
                continue;
            };
            let q = QItem {
                form: self.form,
                obj,
                item_type: question["type"].as_str().unwrap_or(""),
            };
            let matches = by_id.remove(id).unwrap_or_default();
            let enabled = !self.disabled.contains(id) && item_enabled(obj, &self.scopes);
            let count = q.check_occurrences(
                &matches,
                path,
                enabled,
                self.draft,
                self.strictness,
                self.errors,
            );
            if matches.is_empty() {
                continue;
            }
            let is_group = q.item_type == "group";
            let limits = limits::Limits::new(&q);
            for (i, response) in matches {
                let current = format!("{path}[{i}]");
                let answers = response["answer"].as_array().map_or(&[][..], Vec::as_slice);
                if matches!(q.item_type, "group" | "display" | "question") {
                    if !answers.is_empty() {
                        self.errors.push(error(
                            &current,
                            format!(
                                "Item '{id}' of type '{}' must not have an answer",
                                q.item_type
                            ),
                        ));
                    }
                } else {
                    for (n, answer) in answers.iter().enumerate() {
                        let answer_path = format!("{current}.answer[{n}]");
                        if let Some(key) = answer.as_object().and_then(answer_value_key)
                            && options::validate(
                                &q,
                                key,
                                &answer[key],
                                count > 1,
                                &answer_path,
                                self.errors,
                            )
                        {
                            if key == "valueAttachment" {
                                check_attachment_limits(
                                    &q,
                                    &answer[key],
                                    &answer_path,
                                    self.errors,
                                );
                            }
                            if key == "valueReference"
                                && let Some(release) = self.release
                                && let Some(reference) = answer[key]["reference"].as_str()
                                && let Some(ty) = limits::unknown_rest_type(reference, release)
                            {
                                self.errors.push(error(
                                    &format!("{answer_path}.valueReference.reference"),
                                    format!("Unknown resource type '{ty}' in reference answer"),
                                ));
                            }
                            if enabled
                                && key == "valueCoding"
                                && let Some(checks) = self.checks.as_mut()
                                && let Some(check) =
                                    options::external_check(&q, &answer[key], &answer_path)
                            {
                                checks.push(check);
                            }
                            limits.check(&q, key, &answer[key], &answer_path, self.errors);
                        }
                        if enabled && (!items(question).is_empty() || !items(answer).is_empty()) {
                            self.validate_scope(
                                items(question),
                                items(answer),
                                &format!("{answer_path}.item"),
                            );
                        }
                    }
                }
                if enabled && (is_group || !items(response).is_empty()) {
                    self.validate_scope(
                        items(question),
                        items(response),
                        &format!("{current}.item"),
                    );
                }
            }
        }
        self.scopes.pop();
        if self.strictness.unknown_link_id && !by_id.is_empty() {
            // Keep diagnostics in input order, independent of the hash seed.
            for (i, response) in responses.iter().enumerate() {
                if let Some(id) = response["linkId"].as_str()
                    && !id.is_empty()
                    && by_id.contains_key(id)
                {
                    self.errors.push(error(
                        &format!("{path}[{i}]"),
                        format!("linkId '{id}' has no matching item in this Questionnaire scope"),
                    ));
                }
            }
        }
    }
}

/// Collect every answered `linkId` in the response, mapped to its answer
/// objects (recursively, including answers nested under answers).
fn collect_qr_answers<'a>(
    items: &'a JsonValue,
    out: &mut HashMap<&'a str, Vec<&'a serde_json::Map<String, JsonValue>>>,
) {
    let Some(arr) = items.as_array() else {
        return;
    };
    for item in arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        if let (Some(link_id), Some(answers)) = (
            obj.get("linkId").and_then(|v| v.as_str()),
            obj.get("answer").and_then(|v| v.as_array()),
        ) {
            let entry = out.entry(link_id).or_default();
            for a in answers {
                if let Some(ao) = a.as_object() {
                    entry.push(ao);
                }
            }
            for a in answers {
                if let Some(nested) = a.get("item") {
                    collect_qr_answers(nested, out);
                }
            }
        }
        if let Some(nested) = obj.get("item") {
            collect_qr_answers(nested, out);
        }
    }
}

/// Whether a Questionnaire item is enabled, per its `enableWhen` conditions and
/// `enableBehavior` (`all` / `any`). An item with no `enableWhen` is always
/// enabled.
fn item_enabled(qobj: &serde_json::Map<String, JsonValue>, scopes: &[AnswerIndex<'_>]) -> bool {
    let Some(conds) = qobj.get("enableWhen").and_then(|v| v.as_array()) else {
        return true;
    };
    if conds.is_empty() {
        return true;
    }
    // Default to `all`; `enableBehavior` is required by the spec when there is
    // more than one condition, but a single condition is unambiguous.
    let any = qobj.get("enableBehavior").and_then(|v| v.as_str()) == Some("any");
    let mut results = conds
        .iter()
        .filter_map(|c| c.as_object())
        .map(|c| eval_enable_when(c, scopes));
    if any {
        results.any(|r| r)
    } else {
        results.all(|r| r)
    }
}

/// Evaluate a single `enableWhen` condition against the collected answers.
fn eval_enable_when(cond: &serde_json::Map<String, JsonValue>, scopes: &[AnswerIndex<'_>]) -> bool {
    let question = cond.get("question").and_then(|v| v.as_str()).unwrap_or("");
    let operator = cond.get("operator").and_then(|v| v.as_str()).unwrap_or("");
    let answered = scopes.iter().rev().find_map(|scope| scope.get(question));

    if operator == "exists" {
        let want = cond
            .get("answerBoolean")
            .and_then(|v| v.as_bool())
            .unwrap_or(true);
        let has = answered.is_some_and(|a| !a.is_empty());
        return has == want;
    }

    let Some(answer_key) = cond
        .keys()
        .map(String::as_str)
        .find(|k| k.starts_with("answer") && *k != "answer")
    else {
        return false;
    };
    let target = &cond[answer_key];
    // The matching answer value key: answerBoolean -> valueBoolean, etc.
    let value_key = format!("value{}", &answer_key["answer".len()..]);
    let is_coding = answer_key == "answerCoding";

    answered.is_some_and(|list| {
        list.iter().any(|a| {
            let Some(av) = a.get(&value_key) else {
                return false;
            };
            match operator {
                "=" => value_equal(av, target, is_coding),
                "!=" => !value_equal(av, target, is_coding),
                ">" | "<" | ">=" | "<=" => numeric_compare(av, target, operator),
                _ => false,
            }
        })
    })
}

/// Equality for enableWhen: Codings compare on `system` + `code`; other values
/// compare structurally.
fn value_equal(a: &JsonValue, b: &JsonValue, is_coding: bool) -> bool {
    if is_coding {
        options::same_code(a, b)
    } else {
        a == b
    }
}

/// Ordered comparison for numeric enableWhen operators.
fn numeric_compare(a: &JsonValue, b: &JsonValue, op: &str) -> bool {
    let (Some(x), Some(y)) = (a.as_f64(), b.as_f64()) else {
        return false;
    };
    match op {
        ">" => x > y,
        "<" => x < y,
        ">=" => x >= y,
        "<=" => x <= y,
        _ => false,
    }
}

/// Repeated mimeType extensions offer alternatives. A maxSize limit is
/// inclusive and expressed in bytes, independent of base64 whitespace.
fn check_attachment_limits(
    item: &QItem<'_>,
    attachment: &JsonValue,
    path: &str,
    errors: &mut Vec<ValidationError>,
) {
    let Some(extensions) = item.obj.get("extension").and_then(JsonValue::as_array) else {
        return;
    };
    let mut media = extensions
        .iter()
        .filter(|ext| ext["url"] == "http://hl7.org/fhir/StructureDefinition/mimeType")
        .filter_map(|ext| ext["valueCode"].as_str())
        .peekable();
    if let Some(content_type) = attachment["contentType"].as_str()
        && media.peek().is_some()
        && !media.any(|allowed| {
            let mime = content_type.split(';').next().unwrap_or_default().trim();
            allowed.eq_ignore_ascii_case(mime) || allowed.eq_ignore_ascii_case(content_type)
        })
    {
        errors.push(error(
            path,
            "Attachment content type is not allowed by the Questionnaire".into(),
        ));
    }
    let max = extensions
        .iter()
        .filter(|ext| ext["url"] == "http://hl7.org/fhir/StructureDefinition/maxSize")
        .filter_map(|ext| ext["valueDecimal"].as_f64())
        .filter(|n| *n >= 0.0)
        .reduce(f64::min);
    if let Some(max) = max
        && let Some(bytes) = super::attachment::byte_count(attachment)
        && bytes > max as u64
    {
        errors.push(error(
            path,
            format!("Attachment exceeds the Questionnaire limit of {max} bytes"),
        ));
    }
}
