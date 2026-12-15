//! Dynamic Resource slots in the structural walk. A Bundle entry or a Parameters
//! argument owns its own contained resources. Only DomainResource.contained
//! imposes the extra restrictions on nesting and local identifiers.

use super::bundle::EntryIndex;
use super::{
    CompiledElement, CompiledSchema, CompiledTypeInfo, FhirSchemaErrorCode as Code, FhirValidator,
    JsonValue, SharedCompiledSchema, ValidationError,
};
use std::collections::{HashMap, HashSet};

type Elements = HashMap<String, CompiledElement>;

/// Carry the compiled field definitions through the existing extension walk.
/// Do not interpret a resourceType property in arbitrary extension data as a
/// request to resolve a schema.
#[derive(Clone, Copy)]
pub(super) enum Scope<'a> {
    Fields {
        root: &'a Elements,
        fields: &'a Elements,
    },
    Resource {
        contained: bool,
    },
    Other,
}

impl<'a> Scope<'a> {
    pub(super) fn root(schema: &'a CompiledSchema) -> Self {
        Self::Fields {
            root: &schema.elements,
            fields: &schema.elements,
        }
    }
    pub(super) fn child(self, key: &str) -> Self {
        let Self::Fields { root, fields } = self else {
            return Self::Other;
        };
        let Some(field) = fields.get(key) else {
            return Self::Other;
        };
        let field = FhirValidator::content(root, field);
        if field.type_info == CompiledTypeInfo::Resource {
            Self::Resource {
                contained: key == "contained",
            }
        } else if field.children.is_empty() {
            Self::Other
        } else {
            Self::Fields {
                root,
                fields: &field.children,
            }
        }
    }
}

impl FhirValidator {
    /// Cross-field rules apply once per resource, including embedded resources,
    /// even when multiple profiles are validated.
    pub(super) async fn check_resource_fields(
        &self,
        kind: &str,
        resource: &JsonValue,
        errors: &mut Vec<ValidationError>,
        path: &str,
        first_issue: usize,
    ) {
        if let Some(profiles) = self.global_profiles.get(kind) {
            for profile in profiles {
                self.check_global_profile(kind, profile, resource, errors, path, first_issue)
                    .await;
            }
        }
        if self.require_hl7_workgroup {
            self.check_publication_workgroup(kind, resource, errors, path);
        }
        match kind {
            "MeasureReport" => self.check_measure_report(resource, errors, path),
            "CapabilityStatement" => self.check_capability_search(resource, errors, path),
            "SearchParameter" => self.check_search_parameter(resource, errors, path),
            "Questionnaire" => self.check_derivations(resource, errors, path).await,
            "ValueSet"
            | "CodeSystem"
            | "ConceptMap"
            | "NamingSystem"
            | "TerminologyCapabilities" => {
                self.check_terminology_resource(kind, resource, errors, path)
                    .await;
            }
            "ImplementationGuide" => {
                if self.check_hl7_guide_metadata {
                    self.check_guide_metadata(resource, errors, path);
                }
                // The guide dependency rule does not apply to arbitrary URI values.
                if let Some(dependencies) = resource["dependsOn"].as_array() {
                    for (i, dependency) in dependencies.iter().enumerate() {
                        if dependency["uri"]
                            .as_str()
                            .is_some_and(|uri| uri.ends_with('|'))
                        {
                            errors.push(self.structural_issue(
                                Code::InvalidValue,
                                &format!("{path}.dependsOn[{i}].uri"),
                                "A guide dependency canonical cannot end with an empty version separator '|'",
                            ));
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// The base cardinality of component is 0..*. A composite raises the minimum.
    fn check_search_parameter(
        &self,
        resource: &JsonValue,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        if let Some(release) = self.core_release {
            self.check_search_model(resource, release, errors, path);
        }
        if resource["type"] != "composite" {
            return;
        }
        // Empty arrays and non-arrays already have structural diagnostics.
        match resource.get("component") {
            None => {}
            Some(JsonValue::Array(items)) if items.len() == 1 => {}
            _ => return,
        }
        errors.push(self.structural_issue(
            Code::CardinalityViolation,
            &format!("{path}.component"),
            "A composite SearchParameter requires at least two components",
        ));
    }

    pub(super) fn check_contained_ids(
        &self,
        resources: &[JsonValue],
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        if resources.len() < 2 {
            return;
        }
        let mut seen = HashSet::new();
        for (index, resource) in resources.iter().enumerate() {
            if let Some(id) = resource.get("id").and_then(JsonValue::as_str)
                && !seen.insert(id)
            {
                errors.push(self.structural_issue(
                    Code::InvalidValue,
                    &format!("{path}[{index}].id"),
                    "Duplicate contained resource id",
                ));
            }
        }
    }

    pub(super) fn validate_resource_shape(
        &self,
        value: &JsonValue,
        errors: &mut Vec<ValidationError>,
        path: &str,
        contained: bool,
    ) {
        let Some(obj) = value.as_object() else {
            errors.push(self.structural_issue(
                Code::WrongType,
                path,
                "Embedded resource must be an object",
            ));
            return;
        };
        if obj
            .get("resourceType")
            .and_then(JsonValue::as_str)
            .is_none_or(str::is_empty)
        {
            errors.push(self.structural_issue(
                Code::CardinalityViolation,
                path,
                "Embedded resource must have resourceType",
            ));
        }
        if contained && obj.contains_key("contained") {
            errors.push(self.structural_issue(
                Code::UnknownElement,
                path,
                "Contained resources cannot have nested contained",
            ));
        }
    }

    /// Validate structural fields only. Do not start another full validation
    /// run, copy the subtree, or recursively evaluate root-only constraints.
    pub(super) async fn embedded_schema(
        &self,
        value: &JsonValue,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) -> Option<SharedCompiledSchema> {
        let kind = value
            .get("resourceType")?
            .as_str()
            .filter(|name| !name.is_empty())?;
        // Never pass a canonical supplied as resourceType to the provider.
        if !kind.as_bytes()[0].is_ascii_uppercase()
            || !kind.bytes().all(|b| b.is_ascii_alphanumeric())
        {
            errors.push(self.structural_issue(
                Code::InvalidValue,
                &format!("{path}.resourceType"),
                "Expected a resource type name",
            ));
            return None;
        }
        match self.compiler.compile(kind).await {
            Ok(schema) if schema.is_resource && !matches!(kind, "Resource" | "DomainResource") => {
                let first_issue = errors.len();
                self.validate_resource(value, &schema, errors, path);
                self.check_resource_fields(kind, value, errors, path, first_issue)
                    .await;
                if kind == "Bundle" {
                    self.validate_bundle(value, errors, path).await;
                }
                Some(schema)
            }
            _ => {
                errors.push(self.structural_issue(
                    Code::UnknownSchema,
                    &format!("{path}.resourceType"),
                    "The embedded type must resolve to a concrete resource",
                ));
                None
            }
        }
    }
}

impl FhirValidator {
    pub(super) fn matches_resource_type(
        &self,
        resource: &JsonValue,
        types: &super::CompiledResourceTypes,
        check_profiles: bool,
        origin: Option<(&EntryIndex<'_>, &JsonValue)>,
    ) -> bool {
        let Some(kind) = resource["resourceType"].as_str() else {
            return false;
        };
        types.alternatives.iter().any(|candidate| {
            if candidate.code != "Resource" && candidate.code != kind {
                return false;
            }
            if !check_profiles {
                return true;
            }
            candidate.profiles.as_ref().is_none_or(|profiles| {
                profiles.iter().any(|profile| {
                    if !super::base_type_covers(&profile.kind, kind) {
                        return false;
                    }
                    let mut errors = Vec::new();
                    self.validate_resource(resource, &profile.schema, &mut errors, kind);
                    if !errors.is_empty() {
                        return false;
                    }
                    let Some((index, entry)) = origin else {
                        return true;
                    };
                    for key in &profile.bundled_only {
                        let Some(value) = resource.get(key) else {
                            continue;
                        };
                        let resolved = |v: &JsonValue| {
                            v["reference"]
                                .as_str()
                                .and_then(|r| index.find(entry, r))
                                .is_some()
                        };
                        if !match value.as_array() {
                            Some(items) => items.iter().all(resolved),
                            None => resolved(value),
                        } {
                            return false;
                        }
                    }
                    profile.targets.iter().all(|(key, targets)| {
                        let conforms = |value: &JsonValue| {
                            let Some(referenced) = value["reference"]
                                .as_str()
                                .and_then(|r| index.find(entry, r))
                            else {
                                // Existence is a separate rule. A missing external
                                // target cannot disprove structural conformance.
                                return true;
                            };
                            let Some(target_kind) = referenced["resourceType"].as_str() else {
                                return false;
                            };
                            targets.iter().any(|(expected, schema)| {
                                if !super::base_type_covers(expected, target_kind) {
                                    return false;
                                }
                                let mut issues = Vec::new();
                                self.validate_resource(
                                    referenced,
                                    schema,
                                    &mut issues,
                                    target_kind,
                                );
                                issues.is_empty()
                            })
                        };
                        let value = &resource[key];
                        match value.as_array() {
                            Some(items) => items.iter().all(conforms),
                            None => conforms(value),
                        }
                    })
                })
            })
        })
    }

    pub(super) fn matches_resource_slice(
        &self,
        item: &JsonValue,
        content: &CompiledElement,
        index: &EntryIndex<'_>,
    ) -> bool {
        let matches = |value: &JsonValue, field: &CompiledElement| {
            let Some(types) = &field.resource_types else {
                return true;
            };
            let Some(discriminator) = types.discriminator else {
                return true;
            };
            self.matches_resource_type(
                value,
                types,
                discriminator == super::DiscriminatorType::Profile,
                Some((index, item)),
            )
        };
        matches(item, content)
            && content
                .children
                .get("resource")
                .is_none_or(|f| matches(&item["resource"], f))
    }
}
