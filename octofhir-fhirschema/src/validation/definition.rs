//! Cross-element checks on StructureDefinition resources. A differential
//! can mention only a slice's minimum and inherit a maximum from its parent.
use super::{FhirSchemaErrorCode as Code, FhirValidator, ValidationError};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

mod compliance;
mod contained_bindings;
mod inheritance;
pub(super) mod interfaces;

const CONTENT: &str = "http://hl7.org/fhir/StructureDefinition/contentReferenceProfile";

fn elements<'a>(sd: &'a Value, part: &str) -> &'a [Value] {
    sd[part]["element"].as_array().map_or(&[], Vec::as_slice)
}

fn max_card(el: &Value) -> Option<u64> {
    el["max"].as_str()?.parse().ok()
}

fn contradictory(min: &Value, max: &Value) -> bool {
    for suffix in [
        "Integer",
        "PositiveInt",
        "UnsignedInt",
        "Integer64",
        "Decimal",
        "Quantity",
        "Date",
        "Time",
        "DateTime",
        "Instant",
    ] {
        let Some(lo) = min.get(format!("minValue{suffix}")) else {
            continue;
        };
        let Some(hi) = max.get(format!("maxValue{suffix}")) else {
            continue;
        };
        let integer = |v: &Value| v.as_i64().or_else(|| v.as_str()?.parse::<i64>().ok());
        let order = match suffix {
            "Quantity" => super::bounds::quantity_order(lo, hi).ok().flatten(),
            "Decimal" => lo
                .as_f64()
                .zip(hi.as_f64())
                .and_then(|(l, h)| l.partial_cmp(&h)),
            "Time" | "Date" | "DateTime" | "Instant" => lo
                .as_str()
                .zip(hi.as_str())
                .and_then(|(l, h)| super::bounds::temporal_order(l, h)),
            _ => integer(lo).zip(integer(hi)).map(|(l, h)| l.cmp(&h)),
        };
        if order.is_some_and(|o| o.is_gt()) {
            return true;
        }
    }
    false
}

impl FhirValidator {
    pub(super) async fn check_definition(&self, sd: &Value, errors: &mut Vec<ValidationError>) {
        self.check_compliance(sd, errors).await;
        self.check_inherited_rules(sd, errors).await;
        self.check_canonical_targets(sd, errors).await;
        let mut checked = HashSet::new();
        let mut checked_paths = HashSet::new();
        let ids: HashSet<_> = ["snapshot", "differential"]
            .into_iter()
            .flat_map(|part| elements(sd, part))
            .filter_map(|e| e["id"].as_str())
            .collect();
        for part in ["differential", "snapshot"] {
            let rows = elements(sd, part);
            let by_id: HashMap<_, _> = rows
                .iter()
                .filter_map(|e| Some((e["id"].as_str()?, e)))
                .collect();
            let mut minimums = HashMap::<&str, u64>::new();
            for (i, e) in rows.iter().enumerate() {
                let Some(id) = e["id"].as_str().or_else(|| e["path"].as_str()) else {
                    continue;
                };
                let path = || format!("StructureDefinition.{part}.element[{i}]");
                // Both extension and modifierExtension slice Extension.
                // Check plain field discriminators only. Functions and deeper
                // paths need the full discriminator evaluation context.
                if let Some(release) = self.core_release
                    && matches!(
                        e["path"].as_str().and_then(|p| p.rsplit('.').next()),
                        Some("extension" | "modifierExtension")
                    )
                    && let Some(discs) = e["slicing"]["discriminator"].as_array()
                    && let Some(fields) =
                        crate::get_schema(release, "Extension").and_then(|s| s.elements.as_ref())
                {
                    for (j, disc) in discs.iter().enumerate() {
                        let Some(field) = disc["path"].as_str() else {
                            continue;
                        };
                        let field = field.strip_prefix("$this.").unwrap_or(field);
                        if !field.is_empty()
                            && field.bytes().all(|b| b.is_ascii_alphanumeric())
                            && !matches!(field, "extension" | "id")
                            && !fields.contains_key(field)
                            && checked_paths.insert((id, field))
                        {
                            errors.push(self.structural_issue(
                                Code::InvalidValue,
                                &format!("{}.slicing.discriminator[{j}].path", path()),
                                format!("Unknown Extension discriminator field '{field}'"),
                            ));
                        }
                    }
                }
                let min = e["min"].as_u64().unwrap_or(0);
                let parent = id.rsplit_once('.').map_or(id, |(_, tail)| tail);
                let slice = parent.contains(':');
                // Older snapshots copy the parent choice binding into every
                // slice. Only a binding explicitly stated on a concrete
                // non-bindable primitive slice is contradictory.
                if part == "differential"
                    && slice
                    && e["binding"].is_object()
                    && e["path"].as_str().is_some_and(|p| p.ends_with("[x]"))
                    && let Some([ty]) = e["type"].as_array().map(Vec::as_slice)
                    && let Some(
                        code @ ("boolean" | "integer" | "integer64" | "positiveInt" | "unsignedInt"
                        | "decimal" | "date" | "dateTime" | "instant" | "time"
                        | "base64Binary"),
                    ) = ty["code"].as_str()
                {
                    errors.push(self.structural_issue(
                        Code::InvalidValue,
                        &format!("{}.binding", path()),
                        format!("A {code} choice slice cannot declare a terminology binding"),
                    ));
                }
                if slice
                    && min > 0
                    && let Some((base, _)) = id.rsplit_once([':', '/'])
                {
                    let sum = minimums.entry(base).or_default();
                    *sum = sum.saturating_add(min);
                    if max_card(by_id.get(base).copied().unwrap_or(&Value::Null))
                        .is_some_and(|max| *sum > max && *sum - min <= max)
                    {
                        errors.push(self.structural_issue(
                            Code::CardinalityViolation,
                            &path(),
                            format!("Slice minima exceed the maximum cardinality of {base}"),
                        ));
                    }
                }
                let base = e["path"]
                    .as_str()
                    .filter(|p| *p != id)
                    .and_then(|p| by_id.get(p).copied());
                if max_card(e).is_some_and(|m| min > m)
                    || (!slice
                        && base.is_some_and(|b| {
                            max_card(b).is_some_and(|m| min > m)
                                || max_card(e)
                                    .is_some_and(|m| b["min"].as_u64().is_some_and(|n| n > m))
                        }))
                {
                    errors.push(self.structural_issue(
                        Code::CardinalityViolation,
                        &path(),
                        format!("Minimum exceeds maximum cardinality for {id}"),
                    ));
                }
                if e.as_object().is_some_and(|fields| {
                    fields
                        .keys()
                        .any(|k| k.starts_with("minValue") || k.starts_with("maxValue"))
                }) && (contradictory(e, e)
                    || base.is_some_and(|b| contradictory(e, b) || contradictory(b, e)))
                {
                    errors.push(self.structural_issue(
                        Code::InvalidValue,
                        &path(),
                        format!("Minimum value exceeds maximum for {id}"),
                    ));
                }
                for ext in e["extension"].as_array().into_iter().flatten() {
                    if ext["url"] != CONTENT {
                        continue;
                    }
                    let reference = ext["valueUri"].as_str().unwrap_or_default();
                    if !checked.insert((id, reference)) {
                        continue;
                    }
                    let mut valid = false;
                    if let Some((url, fragment)) = reference.split_once('#')
                        && url.contains(':')
                        && fragment.contains('.')
                        && !fragment.contains('#')
                        && !reference.chars().any(char::is_whitespace)
                    {
                        let (canonical, version) = url
                            .split_once('|')
                            .map_or((url, None), |(u, v)| (u, Some(v)));
                        if sd["url"] == canonical && version.is_none_or(|v| sd["version"] == v) {
                            valid = ids.contains(fragment);
                            if !valid
                                && elements(sd, "snapshot").is_empty()
                                && let Some(parent) = sd["baseDefinition"].as_str()
                            {
                                valid = self
                                    .compiler
                                    .has_content_target(&format!("{parent}#{fragment}"))
                                    .await;
                            }
                        } else {
                            valid = self.compiler.has_content_target(reference).await;
                        }
                    }
                    if !valid {
                        errors.push(self.structural_issue(Code::InvalidValue,&path(),format!("Invalid or unresolved contentReferenceProfile '{reference}' on {id}")));
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    async fn issues(resource: Value) -> Vec<ValidationError> {
        let v = FhirValidator::from_schemas(HashMap::new(), None);
        let mut errors = Vec::new();
        v.check_definition(&resource, &mut errors).await;
        errors
    }

    #[tokio::test]
    async fn sum_siblings_but_do_not_count_a_reslice_twice() {
        let mut profile = json!({"differential":{"element":[
            {"id":"X.item","path":"X.item","max":"2"},
            {"id":"X.item:a","path":"X.item","min":1,"max":"1"},
            {"id":"X.item:a/x","path":"X.item","min":1},
            {"id":"X.item:b","path":"X.item","min":1}
        ]}});
        assert!(issues(profile.clone()).await.is_empty());
        profile["differential"]["element"][3]["min"] = json!(2);
        assert_eq!(issues(profile).await.len(), 1);
    }

    #[tokio::test]
    async fn child_bounds_intersect_only_for_compatible_types() {
        let mut profile = json!({"differential":{"element":[
            {"id":"X.item:a.value[x]","path":"X.item.value[x]","minValueInteger":5,"min":1},
            {"id":"X.item.value[x]","path":"X.item.value[x]","maxValueInteger":5,"maxValueDecimal":3,"max":"*"}
        ]}});
        assert!(issues(profile.clone()).await.is_empty());
        let max = &mut profile["differential"]["element"][1];
        max["max"] = json!("0");
        max["maxValueInteger"] = json!(4);
        assert_eq!(issues(profile).await.len(), 2);
    }

    #[tokio::test]
    async fn repeated_self_references_are_checked_once_across_both_sources() {
        let element =
            json!({"id":"X.item","extension":[{"url":CONTENT,"valueUri":"urn:example|1#X.item"}]});
        let mut sd = json!({"url":"urn:example","version":"1","snapshot":{"element":[element]},"differential":{"element":[element]}});
        assert!(issues(sd.clone()).await.is_empty());
        sd["version"] = json!("2");
        assert_eq!(issues(sd.clone()).await.len(), 1);
        sd["snapshot"]["element"][0]["extension"][0]["valueUri"] = json!("#X.item");
        assert_eq!(issues(sd).await.len(), 2);
    }
}
