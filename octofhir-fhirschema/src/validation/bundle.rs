//! Check identity at the Bundle boundary, once per Bundle regardless of profile
//! count. Document targets are resolved against the document itself, offline.
//! See https://hl7.org/fhir/R4/bundle.html#references and
//! https://hl7.org/fhir/R4/documents.html#content.

use super::{FhirSchemaErrorCode as Code, FhirValidator, JsonValue as Value, ValidationError};
use std::collections::HashSet;

fn absolute(uri: &str) -> bool {
    uri.split_once(':').is_some_and(|(scheme, rest)| {
        scheme
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
            && !rest.is_empty()
            && (!matches!(scheme, "http" | "https")
                || rest
                    .strip_prefix("//")
                    .is_some_and(|s| !s.is_empty() && !s.starts_with(['/', '?', '#'])))
    })
}

/// Parse a candidate REST identity. An arbitrary absolute URL can also be
/// a fullUrl, so the caller must confirm the type against the model.
fn rest_parts(url: &str) -> Option<(&str, &str, &str)> {
    let (prefix, id) = url.rsplit_once('/')?;
    let (base, kind) = prefix.rsplit_once('/')?;
    let host = base
        .strip_prefix("https://")
        .or_else(|| base.strip_prefix("http://"))?;
    if host.is_empty()
        || host.starts_with('/')
        || host.contains(['?', '#'])
        || !kind.as_bytes().first()?.is_ascii_uppercase()
        || !kind.bytes().all(|b| b.is_ascii_alphanumeric())
        || !(1..=64).contains(&id.len())
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
    {
        return None;
    }
    Some((base, kind, id))
}

impl FhirValidator {
    pub(super) async fn validate_bundle(
        &self,
        bundle: &Value,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        let kind = bundle["type"].as_str().unwrap_or_default();
        if kind == "searchset" {
            let mut seen = HashSet::new();
            for (i, link) in bundle["link"].as_array().into_iter().flatten().enumerate() {
                if let Some(relation @ ("self" | "first" | "last" | "next" | "previous")) =
                    link["relation"].as_str()
                    && !seen.insert(relation)
                {
                    errors.push(self.structural_issue(
                        Code::InvalidValue,
                        &format!("{path}.link[{i}].relation"),
                        "Repeated search page link relation",
                    ));
                }
            }
        }
        let Some(entries) = bundle["entry"].as_array() else {
            return;
        };
        for (i, entry) in entries.iter().enumerate() {
            let resource = &entry["resource"];
            let resource_type = resource["resourceType"].as_str();
            let id = resource["id"].as_str();
            let mut issue = |field: &str, message: &str| {
                errors.push(self.structural_issue(
                    Code::InvalidValue,
                    &format!("{path}.entry[{i}].{field}"),
                    message,
                ))
            };
            if let Some(url) = entry["fullUrl"].as_str() {
                if !absolute(url) {
                    issue("fullUrl", "Bundle fullUrl must be absolute");
                } else if url.contains("/_history/") {
                    issue("fullUrl", "Bundle fullUrl must be version independent");
                } else if let (Some((_, url_type, url_id)), Some(actual)) =
                    (rest_parts(url), resource_type)
                {
                    if actual == url_type {
                        if id.is_some_and(|id| id != url_id) {
                            issue("fullUrl", "REST fullUrl disagrees with the resource id");
                        }
                    } else if self
                        .compiler
                        .schema_provider()
                        .get_schema(url_type)
                        .await
                        .is_some_and(|s| s.kind == "resource")
                    {
                        issue("fullUrl", "REST fullUrl disagrees with the resource type");
                    }
                }
            }
            if kind == "searchset" {
                match entry["search"]["mode"].as_str() {
                    Some("outcome") if resource_type != Some("OperationOutcome") => issue(
                        "search.mode",
                        "An outcome entry must contain an OperationOutcome",
                    ),
                    Some("match" | "include") if resource_type.is_some() && id.is_none() => {
                        issue("resource.id", "A search result must have an id")
                    }
                    _ => {}
                }
            }
        }
        if kind == "document"
            && let Some(first) = entries.first()
            && first["resource"]["resourceType"] == "Composition"
        {
            self.validate_composition(entries, first, errors, path);
        }
    }

    fn validate_composition(
        &self,
        entries: &[Value],
        first: &Value,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        let mut urls = HashSet::with_capacity(entries.len());
        let mut versions = HashSet::new();
        for entry in entries {
            if let Some(url) = entry["fullUrl"].as_str()
                && entry["resource"].is_object()
            {
                urls.insert(url);
                if let Some(version) = entry["resource"]["meta"]["versionId"].as_str() {
                    versions.insert((url, version));
                }
            }
        }
        let base = first["fullUrl"]
            .as_str()
            .and_then(rest_parts)
            .filter(|(_, kind, _)| *kind == "Composition")
            .map(|(base, _, _)| base);
        let mut check = |reference: &str, location: &str| {
            // Local fragments are scoped to the Composition, not Bundle entries.
            if reference.starts_with('#') {
                return;
            }
            let target = reference.split('#').next().unwrap_or_default();
            let (url, version) = match target.rsplit_once("/_history/") {
                Some((url, version)) => (url, Some(version)),
                None => (target, None),
            };
            let resolved;
            let key = if !absolute(url)
                && let Some(base) = base
            {
                resolved = format!("{base}/{url}");
                &resolved
            } else {
                url
            };
            let found = match version {
                Some(version) => versions.contains(&(key, version)),
                None => urls.contains(key),
            };
            if !found {
                errors.push(self.structural_issue(Code::InvalidValue,location,
                    "Composition target is missing from this document at the specified URL or version"));
            }
        };
        let composition = &first["resource"];
        let root = format!("{path}.entry[0].resource");
        for key in ["subject", "encounter", "author", "custodian"] {
            targets(&composition[key], &format!("{root}.{key}"), &mut check);
        }
        for (group, key) in [("attester", "party"), ("event", "detail")] {
            for (i, node) in composition[group]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                targets(
                    &node[key],
                    &format!("{root}.{group}[{i}].{key}"),
                    &mut check,
                );
            }
        }
        sections(composition, &root, &mut check);
    }
}

fn sections(node: &Value, path: &str, check: &mut impl FnMut(&str, &str)) {
    for (i, section) in node["section"].as_array().into_iter().flatten().enumerate() {
        let child = format!("{path}.section[{i}]");
        for key in ["author", "focus", "entry"] {
            targets(&section[key], &format!("{child}.{key}"), check);
        }
        sections(section, &child, check);
    }
}

fn targets(node: &Value, path: &str, check: &mut impl FnMut(&str, &str)) {
    if let Some(items) = node.as_array() {
        for (i, r) in items.iter().enumerate() {
            if let Some(reference) = r["reference"].as_str() {
                check(reference, &format!("{path}[{i}].reference"));
            }
        }
    } else if let Some(reference) = node["reference"].as_str() {
        check(reference, &format!("{path}.reference"));
    }
}
