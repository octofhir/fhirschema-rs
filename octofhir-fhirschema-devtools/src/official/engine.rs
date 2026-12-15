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
    ModelFhirVersion, QrStrictness, StructureDefinition, StructureInterfaces,
    TerminologyProviderAdapter, get_schemas, translate,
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
    tx: Option<Arc<TerminologyProviderAdapter>>,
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
        // Share one connection pool and cache across overlays of the same
        // release. Local schema and Questionnaire registrations stay per run.
        let tx = endpoint(version, args)
            .map(|url| {
                octofhir_fhir_model::terminology::DefaultTerminologyProvider::with_server(url)
                    .map(|provider| Arc::new(TerminologyProviderAdapter::new(Arc::new(provider))))
            })
            .transpose()?;
        let validator = validator(
            core.clone(),
            &fhirpath,
            MapQuestionnaireProvider::default(),
            tx.as_ref(),
        )
        .with_core_release(version)
        .with_core_codings(version, true);
        Ok(Self {
            version,
            core,
            fhirpath,
            validator,
            tx,
        })
    }

    pub async fn validate(
        &self,
        run: &Run<'_>,
        root: &Path,
        resource: &Value,
        mut names: Vec<String>,
    ) -> Result<OctofhirCliOutput> {
        let files = run
            .case
            .supporting
            .iter()
            .chain(&run.case.profiles)
            .chain(run.profile.into_iter().flat_map(|p| &p.supporting));
        if run.profile.is_none()
            && files.clone().next().is_none()
            && run.case.launch_context.is_empty()
            && run.case.examples
            && !run.case.for_publication
            && !run.case.security_checks
            && !run.case.no_html_in_markdown
        {
            return validate_library(&self.validator, resource, &names).await;
        }
        let mut schemas = self.core.clone();
        let mut guides = Vec::new();
        let mut measures = Vec::new();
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
                Some("Measure") => measures.push(doc),
                Some("ImplementationGuide") => guides.push(doc),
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
        let mut local = validator(schemas, &self.fhirpath, forms, self.tx.as_ref())
            .with_core_release(self.version)
            .with_core_codings(self.version, true)
            .with_hl7_publication_workgroup(run.case.for_publication)
            .with_example_urls_allowed(run.case.examples)
            .with_no_html_in_strings(run.case.security_checks)
            .with_no_html_in_markdown(run.case.no_html_in_markdown)
            .with_structure_interfaces(interfaces)
            .with_local_terminology(Arc::new(terms));
        for measure in measures {
            local = local.with_measure(measure);
        }
        for guide in guides {
            local = local.with_implementation_guide(&guide);
        }
        if run.case.launch_context.is_empty() {
            return validate_library(&local, resource, &names).await;
        }
        let mut context = HashMap::new();
        for (name, file) in &run.case.launch_context {
            let path = fixture(root, file)?;
            let value = if path.try_exists()? {
                read_json(root, file)?
            } else {
                Value::Null
            };
            context.insert(name.clone(), Arc::new(value));
        }
        let result = local
            .validate_with_launch_context(resource, names.clone(), &context)
            .await;
        super::library_output(result, &names)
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
    tx: Option<&Arc<TerminologyProviderAdapter>>,
) -> FhirValidator {
    let mut validator = FhirValidator::from_arc_schemas(schemas, Some(engine.clone()))
        .with_hl7_guide_metadata_checks(true)
        .with_questionnaire_target_constraints(true)
        .with_questionnaire_provider(Arc::new(forms))
        .with_questionnaire_strictness(QrStrictness::java_like());
    if let Some(adapter) = tx {
        validator = validator
            .with_terminology_service(adapter.clone())
            .with_questionnaire_terminology(adapter.clone());
    }
    validator
}

fn endpoint(release: FhirVersion, args: &Args) -> Option<&str> {
    if !args.terminology {
        return None;
    }
    Some(args.terminology_server.as_deref().unwrap_or(match release {
        FhirVersion::R4 | FhirVersion::R4B => "https://tx.fhir.org/r4",
        FhirVersion::R5 | FhirVersion::R6 => "https://tx.fhir.org/r5",
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;
    #[tokio::test]
    async fn publication_policy_is_scoped_to_each_manifest_entry() {
        use serde_json::json;
        let engine = Engine::new(FhirVersion::R4, &Args::parse_from(["runner"]))
            .await
            .unwrap();
        let resource = json!({"resourceType":"CodeSystem","status":"draft","content":"complete",
            "url":"http://hl7.org/fhir/sample"});
        for (flag, publish) in [
            (json!(false), false),
            (json!("true"), true),
            (json!("false"), false),
            (json!(true), true),
            (json!(false), false),
        ] {
            let case = serde_json::from_value(json!({"name":"sample","file":"sample.json",
                "for-publication":flag}))
            .unwrap();
            let run = Run {
                module: "tx",
                version: FhirVersion::R4,
                case: &case,
                profile: None,
                expected_errors: usize::from(publish),
            };
            let result = engine
                .validate(&run, Path::new("."), &resource, vec!["CodeSystem".into()])
                .await
                .unwrap();
            assert_eq!(result.error_count, run.expected_errors);
        }
    }

    #[test]
    fn endpoint_requires_opt_in_and_honors_custom_servers() {
        let mut args =
            Args::parse_from(["runner", "--terminology-server", "https://example.org/fhir"]);
        assert_eq!(endpoint(FhirVersion::R5, &args), None);
        args.terminology = true;
        assert_eq!(
            endpoint(FhirVersion::R4, &args),
            Some("https://example.org/fhir")
        );
        assert_eq!(
            endpoint(FhirVersion::R5, &args),
            Some("https://example.org/fhir")
        );
        args.terminology_server = None;
        for release in [FhirVersion::R4, FhirVersion::R4B] {
            assert_eq!(endpoint(release, &args), Some("https://tx.fhir.org/r4"));
        }
        for release in [FhirVersion::R5, FhirVersion::R6] {
            assert_eq!(endpoint(release, &args), Some("https://tx.fhir.org/r5"));
        }
    }
}

#[cfg(test)]
mod launch_tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn declared_launch_resources_are_scoped_to_one_response() {
        let model = Arc::new(octofhir_fhirschema::EmbeddedSchemaProvider::r4());
        let engine = FhirPathEngine::new(
            Arc::new(octofhir_fhirpath::create_function_registry()),
            model,
        )
        .await
        .unwrap();
        let mut forms = MapQuestionnaireProvider::default();
        let url = "https://test.org/Questionnaire/visit";
        forms.add(json!({"resourceType":"Questionnaire","url":url,"status":"active",
            "extension":[{"url":"http://hl7.org/fhir/uv/sdc/StructureDefinition/sdc-questionnaire-launchContext",
                "extension":[{"url":"name","valueCoding":{"code":"patient"}},{"url":"type","valueCode":"Patient"}]}],
            "item":[{"linkId":"group","type":"group","item":[{"linkId":"visit","type":"boolean",
                "extension":[{"url":"http://hl7.org/fhir/uv/sdc/StructureDefinition/sdc-questionnaire-enableWhenExpression",
                     "valueExpression":{"language":"text/fhirpath","expression":"%patient.active = true"}}]}]}]}));
        let v = FhirValidator::from_embedded(FhirVersion::R4, Some(Arc::new(engine)))
            .with_questionnaire_provider(Arc::new(forms))
            .with_questionnaire_strictness(QrStrictness::java_like());
        let qr = json!({"resourceType":"QuestionnaireResponse","questionnaire":url,"status":"completed",
            "item":[{"linkId":"group","item":[{"linkId":"visit","answer":[{"valueBoolean":false}]}]}]});
        for (key, resource, valid) in [
            (
                "patient",
                json!({"resourceType":"Patient","active":false}),
                false,
            ),
            (
                "other",
                json!({"resourceType":"Patient","active":false}),
                true,
            ),
            (
                "patient",
                json!({"resourceType":"Patient","active":true}),
                true,
            ),
            (
                "patient",
                json!({"resourceType":"Practitioner","active":false}),
                false,
            ),
            ("patient", Value::Null, false),
            ("patient", json!({"active":false}), false),
        ] {
            let context = HashMap::from([(key.into(), Arc::new(resource))]);
            let result = v
                .validate_with_launch_context(&qr, vec!["QuestionnaireResponse".into()], &context)
                .await;
            assert_eq!(result.valid, valid, "{result:?}");
            assert_eq!(result.errors.len(), usize::from(!valid), "{result:?}");
        }
        assert!(
            v.validate(&qr, vec!["QuestionnaireResponse".into()])
                .await
                .valid
        );
    }
}

#[cfg(test)]
mod target_tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn trusted_targets_are_opt_in_and_scoped_to_completed_answers() {
        let engine = FhirPathEngine::new(
            Arc::new(octofhir_fhirpath::create_function_registry()),
            Arc::new(octofhir_fhirschema::EmbeddedSchemaProvider::r4()),
        )
        .await
        .unwrap();
        let url = "https://test.org/Questionnaire/check";
        let constraint = |key: &str, severity: &str, expr: &str| {
            json!({
                "url":"http://hl7.org/fhir/StructureDefinition/targetConstraint",
                "extension":[{"url":"key","valueId":key},{"url":"severity","valueCode":severity},
                    {"url":"human","valueString":"Check response"},
                    {"url":"expression","valueExpression":{"language":"text/fhirpath","expression":expr}}]
            })
        };
        let mut forms = MapQuestionnaireProvider::default();
        forms.add(json!({"resourceType":"Questionnaire","url":url,"status":"active",
            "extension":[{"url":"http://hl7.org/fhir/StructureDefinition/variable",
                "valueExpression":{"name":"answered","language":"text/fhirpath","expression":"item.answer.exists()"}},
                constraint("answered","warning","%answered")],
            "item":[{"linkId":"x","type":"boolean","extension":[
                constraint("consent","error","%qitem.linkId = 'x' and %resource.item.answer.value = true")]}]}));
        let validator = FhirValidator::from_embedded(FhirVersion::R4, Some(Arc::new(engine)))
            .with_questionnaire_provider(Arc::new(forms));
        let mut qr = json!({"resourceType":"QuestionnaireResponse","questionnaire":url,"status":"completed",
            "item":[{"linkId":"x","answer":[{"valueBoolean":false}]}]});
        let schemas = || vec!["QuestionnaireResponse".to_owned()];
        assert!(validator.validate(&qr, schemas()).await.valid);
        let validator = validator.with_questionnaire_target_constraints(true);
        let result = validator.validate(&qr, schemas()).await;
        assert_eq!(result.errors.len(), 1, "{result:?}");
        assert_eq!(result.errors[0].constraint_key.as_deref(), Some("consent"));
        assert!(!result.warnings.iter().any(|w| w.constraint_key.is_some()));
        qr["status"] = json!("in-progress");
        assert!(validator.validate(&qr, schemas()).await.valid);
        qr["status"] = json!("amended");
        qr["item"][0]["answer"][0]["valueBoolean"] = json!(true);
        assert!(validator.validate(&qr, schemas()).await.valid);
        qr.as_object_mut().unwrap().remove("item");
        let result = validator.validate(&qr, schemas()).await;
        assert!(result.valid);
        assert!(
            result
                .warnings
                .iter()
                .any(|w| w.constraint_key.as_deref() == Some("answered")
                    && w.message.as_deref() == Some("Check response")),
            "{result:?}"
        );
    }
}
