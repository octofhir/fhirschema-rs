//! Primitive and quantity bounds shared with QuestionnaireResponse validation.
//! Missing precision or an unsupported scale cannot prove a range violation.

use super::CompiledLimits;
use crate::types::FhirSchemaPattern;
use chrono::{DateTime, Months, TimeDelta, Utc};
use serde_json::Value as JsonValue;
use std::cmp::Ordering;

pub(super) fn temporal_order(a: &str, b: &str) -> Option<Ordering> {
    if a.contains('T') && b.contains('T') {
        return Some(
            chrono::DateTime::parse_from_rfc3339(a)
                .ok()?
                .cmp(&chrono::DateTime::parse_from_rfc3339(b).ok()?),
        );
    }
    if a.as_bytes().get(2) == Some(&b':') {
        let parse = |s: &str| chrono::NaiveTime::parse_from_str(s, "%H:%M:%S%.f").ok();
        return Some(parse(a)?.cmp(&parse(b)?));
    }
    // Equal prefixes at different precisions have overlapping ranges.
    let n = a.len().min(b.len()).min(10);
    match a.as_bytes()[..n].cmp(&b.as_bytes()[..n]) {
        Ordering::Equal if a.len() != b.len() => None,
        order => Some(order),
    }
}

/// A missing value or a comparator does not give us a definite point value.
/// Return an error for a known bound that cannot be compared in coded units.
pub(super) fn quantity_order(a: &JsonValue, b: &JsonValue) -> Result<Option<Ordering>, ()> {
    let Some((x, y)) = a["value"].as_f64().zip(b["value"].as_f64()) else {
        return Ok(None);
    };
    if a.get("comparator").is_some() || b.get("comparator").is_some() {
        return Ok(None);
    }
    let system = a["system"].as_str().ok_or(())?;
    if system.is_empty() || b["system"] != system {
        return Err(());
    }
    let (from, to) = a["code"].as_str().zip(b["code"].as_str()).ok_or(())?;
    if from.is_empty() || to.is_empty() {
        return Err(());
    }
    if from == to {
        return Ok(x.partial_cmp(&y));
    }
    if system != "http://unitsofmeasure.org" {
        return Err(());
    }
    #[cfg(feature = "ucum")]
    {
        let converted = octofhir_ucum::convert(x, from, to).map_err(|_| ())?;
        if !converted.is_finite() {
            return Err(());
        }
        // Allow for the last few floating-point bits at an inclusive boundary.
        if (converted - y).abs() <= 8.0 * f64::EPSILON * converted.abs().max(y.abs()) {
            return Ok(Some(Ordering::Equal));
        }
        Ok(converted.partial_cmp(&y))
    }
    #[cfg(not(feature = "ucum"))]
    Ok(None)
}

impl CompiledLimits {
    pub(super) fn violation(
        &self,
        value: &JsonValue,
        primitive: Option<&str>,
    ) -> Option<&'static str> {
        if let Some(max) = self.max_length
            && let Some(text) = value.as_str()
            && text.len() > max as usize
            && text.chars().nth(max as usize).is_some()
        {
            return Some("Value exceeds the maximum length defined by the profile");
        }
        for (bound, violation, reason) in [
            (
                self.minimum.as_ref(),
                Ordering::Less,
                "Value is below the inclusive profile minimum",
            ),
            (
                self.maximum.as_ref(),
                Ordering::Greater,
                "Value is above the inclusive profile maximum",
            ),
        ] {
            let Some(limit) = bound else { continue };
            let order = compare_bound(value, primitive, limit, violation);
            if order == Some(violation) {
                return Some(reason);
            }
        }
        None
    }
}

fn compare_bound(
    value: &JsonValue,
    primitive: Option<&str>,
    bound: &FhirSchemaPattern,
    violation: Ordering,
) -> Option<Ordering> {
    let other = &bound.value;
    let kind = bound.type_name.as_str();
    // A choice can carry a limit for one of its permitted types only.
    if let Some(actual) = primitive
        && actual != kind
        && !(kind == "Duration" && matches!(actual, "date" | "dateTime" | "instant"))
    {
        return None;
    }
    match kind {
        "date" | "dateTime" | "instant" | "time" => {
            temporal_order(value.as_str()?, other.as_str()?)
        }
        "integer" | "positiveInt" | "unsignedInt" => Some(value.as_i64()?.cmp(&other.as_i64()?)),
        "integer64" => {
            let integer = |v: &JsonValue| v.as_i64().or_else(|| v.as_str()?.parse::<i64>().ok());
            Some(integer(value)?.cmp(&integer(other)?))
        }
        "decimal" => value.as_f64()?.partial_cmp(&other.as_f64()?),
        "Quantity" => quantity_order(value, other).ok().flatten(),
        "Duration" => {
            let actual = value.as_str()?;
            // The compiled schema may outlive the time window. Consult the clock
            // only for relative bounds, and only when a value is present.
            let at = relative_bound(Utc::now(), other, violation)?;
            if actual.contains('T') {
                Some(
                    chrono::DateTime::parse_from_rfc3339(actual)
                        .ok()?
                        .to_utc()
                        .cmp(&at),
                )
            } else {
                temporal_order(actual, &at.date_naive().to_string())
            }
        }
        _ => None,
    }
}

/// ElementDefinition.minValueDuration is relative to the past and
/// maxValueDuration to the future. Use the calendar for years and months,
/// including month-end clamping. Do not guess from a display-only unit.
/// <https://hl7.org/fhir/R5/elementdefinition-definitions.html#ElementDefinition.minValue_x_>
fn relative_bound(
    now: DateTime<Utc>,
    duration: &JsonValue,
    side: Ordering,
) -> Option<DateTime<Utc>> {
    if duration["system"] != "http://unitsofmeasure.org" || duration.get("comparator").is_some() {
        return None;
    }
    let n = duration["value"].as_f64()?;
    if n < 0.0 || !n.is_finite() {
        return None;
    }
    let code = duration["code"].as_str()?;
    if matches!(code, "a" | "mo") {
        let months = if code == "a" { n * 12.0 } else { n };
        if months.fract() != 0.0 || months > u32::MAX as f64 {
            return None;
        }
        let delta = Months::new(months as u32);
        return match side {
            Ordering::Less => now.checked_sub_months(delta),
            Ordering::Greater => now.checked_add_months(delta),
            _ => None,
        };
    }
    let seconds = n * match code {
        "wk" => 604800.0,
        "d" => 86400.0,
        "h" => 3600.0,
        "min" => 60.0,
        "s" => 1.0,
        "ms" => 0.001,
        _ => return None,
    };
    let delta = TimeDelta::from_std(std::time::Duration::try_from_secs_f64(seconds).ok()?).ok()?;
    match side {
        Ordering::Less => now.checked_sub_signed(delta),
        Ordering::Greater => now.checked_add_signed(delta),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn relative_bounds_use_calendar_months_and_checked_elapsed_time() {
        let now = "2024-02-29T12:00:00Z".parse::<DateTime<Utc>>().unwrap();
        let duration = |n: f64, code: &str| json!({"value":n,"system":"http://unitsofmeasure.org","code":code});
        let offset =
            |n, code, side| relative_bound(now, &duration(n, code), side).map(|d| d.to_rfc3339());
        assert_eq!(
            offset(1., "a", Ordering::Less).as_deref(),
            Some("2023-02-28T12:00:00+00:00")
        );
        assert_eq!(
            offset(1., "mo", Ordering::Greater).as_deref(),
            Some("2024-03-29T12:00:00+00:00")
        );
        assert_eq!(
            offset(1.5, "d", Ordering::Greater).as_deref(),
            Some("2024-03-02T00:00:00+00:00")
        );
        for (n, code) in [(-1., "a"), (1e99, "s"), (1e99, "a"), (1., "kg")] {
            assert_eq!(offset(n, code, Ordering::Less), None);
        }
    }
}
