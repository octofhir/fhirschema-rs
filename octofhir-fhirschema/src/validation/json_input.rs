//! Check source properties that disappear when JSON becomes a serde_json::Value.
use crate::FhirVersion;
use regex::Regex;
use serde_json::Value;
use std::{borrow::Cow, collections::HashSet, sync::LazyLock};
use thiserror::Error;

/// A source issue points at the first byte of a repeated key or oversized
/// number. Diagnostics omit property names and values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum SourceIssue {
    #[error("Duplicate JSON property at byte {0}")]
    Duplicate(usize),
    #[error("FHIR decimal exceeds the digit limits at byte {0}")]
    Decimal(usize),
}

#[derive(Debug, Error)]
pub enum ResourceJsonError {
    #[error(transparent)]
    Syntax(#[from] serde_json::Error),
    #[error("FHIR JSON contains invalid source tokens")]
    Invalid(Vec<SourceIssue>),
}

// Serde has already checked the grammar, including string escapes and nesting.
// Consume entire strings so braces, escaped quotes and digits inside them can
// never be confused with structural tokens.
static TOKEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#""(?:[^"\\]|\\.)*"|[{}]|-?[0-9][0-9eE+.\-]*"#).unwrap());

fn oversized(number: &str) -> bool {
    let number = number.trim_start_matches('-');
    let (mantissa, exponent) = number.split_once(['e', 'E']).unwrap_or((number, ""));
    let (integer, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    integer.len() > 18 || fraction.len() > 17 || exponent.trim_start_matches(['+', '-']).len() > 9
}

/// Decode a FHIR JSON resource before passing it to the validator. Reject
/// duplicate properties before the last value can silently replace the first.
/// R5 and R6 also bound the length of number tokens before float rounding.
/// This checks the wire format only. Use FhirValidator for model constraints.
pub fn parse_resource_json(source: &str, release: FhirVersion) -> Result<Value, ResourceJsonError> {
    let value = serde_json::from_str(source)?;
    let mut scopes: Vec<HashSet<Cow<'_, str>>> = Vec::new();
    let mut issues = Vec::new();
    for token in TOKEN.find_iter(source) {
        let text = token.as_str();
        match text.as_bytes()[0] {
            b'{' => scopes.push(HashSet::new()),
            b'}' => {
                scopes.pop();
            }
            b'"' => {
                if !source[token.end()..].trim_start().starts_with(':') {
                    continue;
                }
                let name = if text.contains('\\') {
                    Cow::Owned(serde_json::from_str::<String>(text)?)
                } else {
                    Cow::Borrowed(&text[1..text.len() - 1])
                };
                if let Some(scope) = scopes.last_mut()
                    && !scope.insert(name)
                {
                    issues.push(SourceIssue::Duplicate(token.start()));
                }
            }
            _ if matches!(release, FhirVersion::R5 | FhirVersion::R6) && oversized(text) => {
                issues.push(SourceIssue::Decimal(token.start()));
            }
            _ => {}
        }
    }
    if issues.is_empty() {
        Ok(value)
    } else {
        Err(ResourceJsonError::Invalid(issues))
    }
}
