//! Resolve canonical target restrictions without fetching remote definitions.
//! A missing interface or version leaves the target undecided. A complete
//! cycle with no route to CanonicalResource is a definite mismatch.
use super::{Code, FhirValidator, ValidationError};
use crate::validation::compiler::MAX_EXPANSION_DEPTH;
use serde_json::Value;
use std::collections::{HashMap, HashSet};

const CORE: &str = "http://hl7.org/fhir/StructureDefinition/";
const IMPLEMENTS: &str = "http://hl7.org/fhir/StructureDefinition/structuredefinition-implements";

/// Interface declarations from the original StructureDefinitions. The compact
/// FHIRSchema model retains the base definition but omits resource extensions.
/// Register the same versions as those loaded into the schema provider.
#[derive(Default)]
pub struct StructureInterfaces {
    declarations: HashMap<String, Declaration>,
    pub(super) bindings: HashMap<String, super::contained_bindings::Bindings>,
    pub(in crate::validation) extension_contexts: HashMap<String, Vec<String>>,
    pub(in crate::validation) extension_modifiers: HashMap<String, Option<bool>>,
}

struct Declaration {
    version: Option<String>,
    implements: Vec<String>,
}

impl StructureInterfaces {
    /// Record interfaces, resource-relative Extension contexts and contained bindings.
    /// Call before converting the resource with [`crate::translate`].
    pub fn register(&mut self, definition: &Value) {
        if definition["resourceType"] == "StructureDefinition"
            && definition["derivation"] == "constraint"
            && let Some(url) = definition["url"].as_str()
        {
            self.bindings.remove(url);
            if let Some(bindings) = super::contained_bindings::Bindings::read(definition) {
                self.bindings.insert(url.to_owned(), bindings);
            }
        }
        if definition["resourceType"] == "StructureDefinition"
            && definition["type"] == "Extension"
            && definition["derivation"] == "constraint"
            && let Some(url) = definition["url"].as_str()
        {
            // A derived profile can inherit an unknown modifier status.
            // Keep even an undecidable local definition ahead of core metadata.
            let modifier = ["differential", "snapshot"]
                .into_iter()
                .find_map(|part| {
                    definition[part]["element"]
                        .as_array()?
                        .iter()
                        .find(|e| e["path"] == "Extension")?["isModifier"]
                        .as_bool()
                })
                .or_else(|| {
                    (definition["baseDefinition"]
                        == "http://hl7.org/fhir/StructureDefinition/Extension")
                        .then_some(false)
                });
            self.extension_modifiers.insert(url.to_owned(), modifier);
            self.extension_contexts.remove(url);
            // Contexts are alternatives. An unsupported alternative means we
            // cannot safely reject an instance based on the remaining ones.
            if let Some(entries) = definition["context"].as_array()
                && !entries.is_empty()
                && let Some(paths) = entries
                    .iter()
                    .map(|entry| {
                        let expression = entry["expression"].as_str()?;
                        (entry["type"] == "element"
                            && expression.split('.').all(|part| {
                                !part.is_empty() && part.bytes().all(|c| c.is_ascii_alphanumeric())
                            }))
                        .then(|| expression.to_owned())
                    })
                    .collect::<Option<Vec<_>>>()
            {
                self.extension_contexts.insert(url.to_owned(), paths);
            }
            return;
        }
        if definition["resourceType"] != "StructureDefinition"
            || definition["kind"] != "resource"
            || definition["derivation"] != "specialization"
        {
            return;
        }
        let Some(url) = definition["url"].as_str() else {
            return;
        };
        let mut implements = Vec::new();
        for extension in definition["extension"].as_array().into_iter().flatten() {
            if extension["url"] == IMPLEMENTS {
                let Some(interface) = extension["valueUri"].as_str() else {
                    return;
                };
                implements.push(interface.to_owned());
            }
        }
        self.declarations.insert(
            url.to_owned(),
            Declaration {
                version: definition["version"].as_str().map(str::to_owned),
                implements,
            },
        );
    }
}

impl FhirValidator {
    /// Supply canonical target interfaces and element contexts for extensions.
    pub fn with_structure_interfaces(mut self, interfaces: StructureInterfaces) -> Self {
        self.structure_interfaces = interfaces;
        self
    }

    async fn canonical_target(&self, target: &str) -> Option<bool> {
        let provider = self.compiler.schema_provider();
        let mut pending = vec![target.to_owned()];
        let mut visited = HashSet::new();
        let mut complete = true;
        while let Some(canonical) = pending.pop() {
            if !visited.insert(canonical.clone()) {
                continue;
            }
            if visited.len() > MAX_EXPANSION_DEPTH {
                return None;
            }
            let (url, version) = canonical
                .split_once('|')
                .map_or((canonical.as_str(), None), |(u, v)| (u, Some(v)));
            let Some(schema) = provider.get_schema_by_url(url).await else {
                complete = false;
                continue;
            };
            if schema.url != url || version.is_some_and(|v| schema.version.as_deref() != Some(v)) {
                complete = false;
                continue;
            }
            if schema.kind != "resource" {
                continue;
            }
            if schema.derivation.as_deref() == Some("constraint") {
                if let Some(base) = &schema.base {
                    pending.push(base.clone());
                } else {
                    complete = false;
                }
                continue;
            }
            // Resource is the unrestricted target of canonical in the core.
            if matches!(
                url.strip_prefix(CORE),
                Some("CanonicalResource" | "Resource")
            ) {
                return Some(true);
            }
            if let Some(declaration) = self.structure_interfaces.declarations.get(url) {
                if declaration.version != schema.version {
                    complete = false;
                } else {
                    pending.extend(declaration.implements.iter().cloned());
                }
                continue;
            }
            if schema.version.as_deref() == Some("5.0.0")
                && let Some(name) = url.strip_prefix(CORE)
                && crate::get_schemas(crate::FhirVersion::R5)
                    .get(name)
                    .is_some_and(|s| s.url == url)
            {
                if R5_CANONICAL.contains(&name) {
                    return Some(true);
                }
            } else {
                complete = false;
            }
        }
        complete.then_some(false)
    }

    pub(super) async fn check_canonical_targets(
        &self,
        sd: &Value,
        errors: &mut Vec<ValidationError>,
    ) {
        let mut results = HashMap::new();
        let mut reported = HashSet::new();
        for part in ["differential", "snapshot"] {
            for (i, row) in super::elements(sd, part).iter().enumerate() {
                for (j, ty) in row["type"].as_array().into_iter().flatten().enumerate() {
                    if ty["code"] != "canonical" {
                        continue;
                    }
                    for (k, target) in ty["targetProfile"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .enumerate()
                    {
                        let Some(url) = target.as_str() else {
                            continue;
                        };
                        let verdict = match results.get(url) {
                            Some(v) => *v,
                            None => {
                                let v = self.canonical_target(url).await;
                                results.insert(url, v);
                                v
                            }
                        };
                        if verdict == Some(false)
                            && reported
                                .insert((row["id"].as_str().or_else(|| row["path"].as_str()), url))
                        {
                            errors.push(self.structural_issue(Code::InvalidValue,
                                &format!("StructureDefinition.{part}.element[{i}].type[{j}].targetProfile[{k}]"),
                                format!("Canonical target '{url}' does not implement CanonicalResource")));
                        }
                    }
                }
            }
        }
    }
}

// hl7.fhir.r5.core#5.0.0 resource specializations whose
// structuredefinition-implements chain reaches CanonicalResource.
// Presence of a field named "url" is neither sufficient nor necessary.
const R5_CANONICAL: &[&str] = &[
    "ActivityDefinition",
    "ActorDefinition",
    "CapabilityStatement",
    "ChargeItemDefinition",
    "Citation",
    "CodeSystem",
    "CompartmentDefinition",
    "ConceptMap",
    "ConditionDefinition",
    "EventDefinition",
    "Evidence",
    "EvidenceReport",
    "EvidenceVariable",
    "ExampleScenario",
    "GraphDefinition",
    "ImplementationGuide",
    "Library",
    "Measure",
    "MedicationKnowledge",
    "MessageDefinition",
    "MetadataResource",
    "NamingSystem",
    "ObservationDefinition",
    "OperationDefinition",
    "PlanDefinition",
    "Questionnaire",
    "Requirements",
    "SearchParameter",
    "SpecimenDefinition",
    "StructureDefinition",
    "StructureMap",
    "SubscriptionTopic",
    "TerminologyCapabilities",
    "TestPlan",
    "TestScript",
    "ValueSet",
];
