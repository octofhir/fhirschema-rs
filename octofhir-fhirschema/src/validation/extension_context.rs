//! Extension placement from registered definitions and the embedded core release.
use super::{FhirSchemaErrorCode as Code, FhirValidator, ValidationError, base_type_covers};
use crate::{FhirVersion, get_schema};
use serde_json::Value;
use std::{collections::HashMap, sync::LazyLock};

type Rules = HashMap<&'static str, (bool, Vec<String>)>;

fn core_rule(release: FhirVersion, url: &str) -> Option<&'static (bool, Vec<String>)> {
    let name = url.strip_prefix("http://hl7.org/fhir/StructureDefinition/")?;
    macro_rules! rules {
        ($release:literal) => {{
            static TABLE: LazyLock<Rules> = LazyLock::new(|| {
                include_str!(concat!(
                    "../../precompiled_schemas/",
                    $release,
                    "_extensions.tsv"
                ))
                .lines()
                .map(|row| {
                    let mut fields = row.split('\t');
                    (
                        fields.next().unwrap(),
                        (
                            fields.next() == Some("1"),
                            fields.map(str::to_owned).collect(),
                        ),
                    )
                })
                .collect()
            });
            TABLE.get(name)
        }};
    }
    match release {
        #[cfg(fhirschema_r4)]
        FhirVersion::R4 => rules!("r4"),
        #[cfg(fhirschema_r4b)]
        FhirVersion::R4B => rules!("r4b"),
        _ => None,
    }
}

// Cross-version extensions carry the modifier status of the original
// element. Only infer it for direct fields of a known source release.
fn cross_version_modifier(url: &str) -> Option<bool> {
    let (version, field) = url
        .strip_prefix("http://hl7.org/fhir/")?
        .split_once("/StructureDefinition/extension-")?;
    let release = match version {
        "4.0" => FhirVersion::R4,
        "4.3" => FhirVersion::R4B,
        "5.0" => FhirVersion::R5,
        "6.0" => FhirVersion::R6,
        _ => return None,
    };
    let (kind, name) = field.split_once('.')?;
    let schema = get_schema(release, kind)?;
    if schema.type_name != kind {
        return None;
    }
    schema.elements.as_ref()?.get(name)?.is_modifier
}

fn segments(path: &str) -> impl Iterator<Item = &str> + Clone {
    path.split('.').filter(|s| !s.is_empty()).map(|s| {
        s.split('[')
            .next()
            .unwrap_or_default()
            .trim_start_matches('_')
    })
}

// A contentReference reuses the target element's extension context.
// Follow only local schema references and consume one input segment per step.
fn referenced_context(
    release: FhirVersion,
    resource: &str,
    location: &str,
    expression: &str,
) -> Option<bool> {
    let schema = get_schema(release, resource)?;
    let root = schema.elements.as_ref()?;
    let mut children = root;
    let mut fields = segments(location);
    while let Some(field) = fields.next() {
        let mut element = children.get(field)?;
        if let Some(reference) = &element.element_reference {
            let (url, steps) = reference.split_first()?;
            let (pairs, remainder) = steps.as_chunks::<2>();
            if url != &schema.url || pairs.is_empty() || !remainder.is_empty() {
                return None;
            }
            let mut names = expression.split('.').skip(1);
            let mut matches = true;
            children = root;
            for [kind, name] in pairs {
                if kind != "elements" {
                    return None;
                }
                element = children.get(name)?;
                matches &= names.next() == Some(name.as_str());
                if let Some(nested) = &element.elements {
                    children = nested;
                }
            }
            if matches && names.eq(fields.clone()) {
                return Some(true);
            }
        }
        children = element.elements.as_ref()?;
    }
    Some(false)
}

// A context such as HumanName.family can start at any datatype boundary.
// An unresolved path or a polymorphic ancestor leaves the decision open.
fn datatype_context(
    release: FhirVersion,
    resource: &str,
    location: &str,
    expression: &str,
) -> Option<bool> {
    let mut parts = expression.split('.');
    let root = parts.next()?;
    if matches!(
        root,
        "Element" | "BackboneElement" | "DataType" | "Extension"
    ) {
        return None;
    }
    let mut schema = get_schema(release, resource)?;
    let mut fields = segments(location);
    while let Some(key) = fields.next() {
        let field = schema.elements.as_ref()?.get(key)?;
        let kind = field.type_name.as_deref()?;
        if kind == root && fields.clone().eq(parts.clone()) {
            return Some(true);
        }
        if fields.clone().next().is_some() {
            schema = get_schema(release, kind)?;
        }
    }
    Some(false)
}

impl FhirValidator {
    pub(super) async fn check_extension_context(
        &self,
        extension: &Value,
        modifier: bool,
        owner: Option<(&str, usize)>,
        parent: &str,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        let Some((resource, start)) = owner else {
            return;
        };
        let Some(url) = extension["url"].as_str() else {
            return;
        };
        let local = &self.structure_interfaces;
        let core = self.core_release.and_then(|v| core_rule(v, url));
        let registered = local.extension_modifiers.get(url);
        let expected = match registered {
            Some(value) => *value,
            None => core.map(|r| r.0).or_else(|| cross_version_modifier(url)),
        };
        if let Some(expected) = expected
            && expected != modifier
        {
            let field = if expected {
                "modifierExtension"
            } else {
                "extension"
            };
            errors.push(self.structural_issue(
                Code::InvalidValue,
                path,
                format!("Extension {url} must be placed in {field}"),
            ));
        }
        let paths = if registered.is_some() {
            local.extension_contexts.get(url)
        } else {
            core.map(|(_, paths)| paths)
        };
        let Some(paths) = paths.filter(|p| !p.is_empty()) else {
            return;
        };
        let location = parent[start..].trim_start_matches('.');
        for expression in paths {
            let mut parts = expression.split('.');
            let root = parts.next().unwrap_or_default();
            if !matches!(root, "Resource" | "DomainResource") {
                let Some(schema) = self
                    .compiler
                    .schema_provider()
                    .get_schema_by_url(root)
                    .await
                else {
                    return;
                };
                if schema.type_name != root {
                    return;
                }
                if schema.kind != "resource" {
                    if schema.kind != "complex-type"
                        || self.core_release.and_then(|release| {
                            datatype_context(release, resource, location, expression)
                        }) != Some(false)
                    {
                        return;
                    }
                    continue;
                }
            }
            if base_type_covers(root, resource)
                && (parts.eq(segments(location))
                    || self.core_release.is_some_and(|v| {
                        referenced_context(v, resource, location, expression) == Some(true)
                    }))
            {
                return;
            }
        }
        errors.push(self.structural_issue(
            Code::InvalidValue,
            path,
            format!("Extension {url} is not permitted at this location in {resource}"),
        ));
    }
}
