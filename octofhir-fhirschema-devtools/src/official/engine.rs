//! Per-release OctoFHIR validators for the official suite.
//!
//! # Contents
//! Shared core models and per-run schema and Questionnaire overlays.
//!
//! # Invariants
//! A fixture may only resolve supporting files from its own manifest entry.
//! Explicit profiles must resolve before their verdict can be compared.

use super::corpus::fixture;
use super::{Args, OctofhirCliOutput, Run, validate_library};
use anyhow::{Context, Result, ensure};
use octofhir_fhirpath::FhirPathEngine;
use octofhir_fhirschema::{
    DynamicSchemaProvider, FhirSchema, FhirValidator, FhirVersion, LocalTerminology,
    ModelFhirVersion, QrStrictness, StructureDefinition, StructureInterfaces, get_schemas,
    translate,
};
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

type Schemas = HashMap<String, Arc<FhirSchema>>;

pub struct Engine {
    version: FhirVersion,
    core: Schemas,
    fhirpath: Arc<FhirPathEngine>,
    validator: FhirValidator,
}

impl Engine {
    pub async fn new(version: FhirVersion, args: &Args) -> Result<Self> {
        let schemas = get_schemas(version);
        ensure!(
            !schemas.is_empty(),
            "no embedded {} schemas",
            version.as_str()
        );
        let model = match version {
            FhirVersion::R4 => ModelFhirVersion::R4,
            FhirVersion::R4B => ModelFhirVersion::R4B,
            FhirVersion::R5 => ModelFhirVersion::R5,
            FhirVersion::R6 => ModelFhirVersion::R6,
        };
        let provider = Arc::new(DynamicSchemaProvider::new(schemas.clone(), model));
        let registry = Arc::new(octofhir_fhirpath::create_function_registry());
        let fhirpath = Arc::new(FhirPathEngine::new(registry, provider).await?);
        let mut core = Schemas::new();
        for (key, schema) in schemas {
            let shared = Arc::new(schema.clone());
            core.insert(key.clone(), shared.clone());
            core.insert(schema.url.clone(), shared);
        }
        let validator = validator(
            core.clone(),
            &fhirpath,
            MapQuestionnaireProvider::default(),
            args,
        )?
        .with_core_release(version);
        Ok(Self {
            version,
            core,
            fhirpath,
            validator,
        })
    }

    pub async fn validate(
        &self,
        run: &Run<'_>,
        root: &Path,
        args: &Args,
        resource: &Value,
        mut names: Vec<String>,
    ) -> Result<OctofhirCliOutput> {
        let files = run
            .case
            .supporting
            .iter()
            .chain(&run.case.profiles)
            .chain(run.profile.into_iter().flat_map(|p| &p.supporting));
        if run.profile.is_none() && files.clone().next().is_none() {
            return validate_library(&self.validator, resource, &names).await;
        }
        let mut schemas = self.core.clone();
        let mut forms = MapQuestionnaireProvider::default();
        let mut interfaces = StructureInterfaces::default();
        let mut terms = LocalTerminology::default();
        for file in files {
            let doc = read_json(root, file)?;
            match doc["resourceType"].as_str() {
                Some("StructureDefinition") => {
                    insert_profile(self.version, &mut schemas, &mut interfaces, doc)
                        .with_context(|| format!("supporting profile {file}"))?;
                }
                Some("Questionnaire") => forms.add(doc),
                Some("CodeSystem" | "ValueSet") => terms.register(&doc),
                _ => {}
            }
        }
        if let Some(profile) = run.profile {
            let source = &profile.source;
            let url = if source.contains("://") {
                ensure!(schemas.contains_key(source), "unresolved profile {source}");
                source.clone()
            } else {
                insert_profile(
                    self.version,
                    &mut schemas,
                    &mut interfaces,
                    read_json(root, source)?,
                )
                .with_context(|| format!("invalid profile {source}"))?
            };
            if !names.contains(&url) {
                names.push(url);
            }
        }
        let local = validator(schemas, &self.fhirpath, forms, args)?
            .with_core_release(self.version)
            .with_structure_interfaces(interfaces)
            .with_local_terminology(Arc::new(terms));
        validate_library(&local, resource, &names).await
    }
}

fn read_json(root: &Path, file: &str) -> Result<Value> {
    ensure!(file.ends_with(".json"), "non-JSON supporting file {file}");
    let text = fs::read_to_string(fixture(root, file)?)?;
    serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .with_context(|| format!("cannot read {file}"))
}

fn insert_profile(
    version: FhirVersion,
    schemas: &mut Schemas,
    interfaces: &mut StructureInterfaces,
    doc: Value,
) -> Result<String> {
    ensure!(
        doc["resourceType"] == "StructureDefinition",
        "expected a StructureDefinition"
    );
    interfaces.register(&doc);
    let sd = StructureDefinition::from_json_for_version(doc, version)?;
    let schema = Arc::new(translate(sd, None)?);
    ensure!(!schema.url.is_empty(), "missing profile canonical");
    if !schema.name.is_empty() {
        schemas
            .entry(schema.name.clone())
            .or_insert_with(|| schema.clone());
    }
    schemas.insert(schema.url.clone(), schema.clone());
    Ok(schema.url.clone())
}

#[derive(Default)]
struct MapQuestionnaireProvider {
    by_url: HashMap<String, Arc<Value>>,
}

impl MapQuestionnaireProvider {
    fn add(&mut self, doc: Value) {
        let Some(url) = doc["url"].as_str().map(str::to_owned) else {
            return;
        };
        let q = Arc::new(doc);
        if let Some(version) = q["version"].as_str() {
            self.by_url.insert(format!("{url}|{version}"), q.clone());
        }
        self.by_url.insert(url, q);
    }
}

#[async_trait::async_trait]
impl octofhir_fhirschema::QuestionnaireProvider for MapQuestionnaireProvider {
    async fn resolve(&self, canonical: &str) -> Option<Arc<Value>> {
        self.by_url.get(canonical).cloned()
    }
}

fn validator(
    schemas: Schemas,
    engine: &Arc<FhirPathEngine>,
    forms: MapQuestionnaireProvider,
    args: &Args,
) -> Result<FhirValidator> {
    let mut validator = FhirValidator::from_arc_schemas(schemas, Some(engine.clone()))
        .with_questionnaire_provider(Arc::new(forms))
        .with_questionnaire_strictness(QrStrictness::java_like());
    if args.terminology {
        let provider = octofhir_fhir_model::terminology::DefaultTerminologyProvider::with_server(
            &args.terminology_server,
        )?;
        let adapter = octofhir_fhirschema::TerminologyProviderAdapter::new(Arc::new(provider));
        let adapter = Arc::new(adapter);
        validator = validator
            .with_terminology_service(adapter.clone())
            .with_questionnaire_terminology(adapter);
    }
    Ok(validator)
}
