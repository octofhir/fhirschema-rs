//! Resource.id is not Element.id. Exercise real invariant evaluation in all four cores.
use octofhir_fhirpath::{FhirPathEngine, create_function_registry};
use octofhir_fhirschema::{FhirSchemaModelProvider, FhirValidator, FhirVersion, get_schemas};
use serde_json::json;
use std::sync::Arc;

#[tokio::test]
async fn element_content_rule_applies_to_names_but_not_resources() {
    let mut failures = Vec::new();
    for version in [
        FhirVersion::R4,
        FhirVersion::R4B,
        FhirVersion::R5,
        FhirVersion::R6,
    ] {
        if get_schemas(version).is_empty() {
            continue;
        }
        let model = Arc::new(FhirSchemaModelProvider::from_embedded(version));
        let engine = FhirPathEngine::new(Arc::new(create_function_registry()), model.clone())
            .await
            .unwrap();
        let validator = FhirValidator::new_with_fhirpath(model, Arc::new(engine));
        for (patient, valid) in [
            (json!({"resourceType":"Patient","id":"p"}), true),
            (
                json!({"resourceType":"Patient","id":"p","name":[{"id":"n"}]}),
                false,
            ),
            (
                json!({"resourceType":"Patient","id":"p","name":[{"id":"n","family":"Smith"}]}),
                true,
            ),
        ] {
            let result = validator.validate(&patient, vec!["Patient".into()]).await;
            if result.valid != valid
                || (!valid
                    && !result.errors.iter().any(|error| {
                        error.constraint_key.as_deref() == Some("ele-1")
                            && error.path.last() == Some(&json!("name[0]"))
                    }))
            {
                failures.push(format!("{version:?} {patient}: {:?}", result.errors));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[tokio::test]
async fn preserve_independent_constraints_and_the_stored_schema() {
    use octofhir_fhirschema::{FhirSchema, InMemorySchemaProvider, validation::SchemaCompiler};

    let base_url = "http://hl7.org/fhir/StructureDefinition/Base";
    let expression = "hasValue() or (children().count() > id.count())";
    let schema = |url: &str, rule: &str| -> FhirSchema {
        serde_json::from_value(json!({
            "url": url, "name": "Base", "type": "Base", "kind": "complex-type",
            "class": "complex-type", "constraint": {
                "ele-1": {"expression":rule,"human":"Content","severity":"error"},
                "other": {"expression":"true","human":"Independent","severity":"error"}
            }
        }))
        .unwrap()
    };
    let stored = Arc::new(schema(base_url, expression));
    let mut provider = InMemorySchemaProvider::new();
    provider.add_schema("Base", stored.clone());
    let mut profile = schema("https://example.org/profile", expression);
    profile.base = Some(base_url.into());
    provider.add_schema_owned("Profile", profile);
    let compiler = SchemaCompiler::new(Arc::new(provider));
    let compiled = compiler.compile("Base").await.unwrap();
    assert_eq!(compiled.constraints.len(), 1);
    assert_eq!(compiled.constraints[0].key, "other");
    let compiled = compiler.compile("Profile").await.unwrap();
    assert_eq!(
        compiled
            .constraints
            .iter()
            .filter(|c| c.key == "ele-1")
            .count(),
        1
    );
    assert!(stored.constraint.as_ref().unwrap().contains_key("ele-1"));

    let mut provider = InMemorySchemaProvider::new();
    provider.add_schema_owned("Base", schema(base_url, "id.exists()"));
    let changed = SchemaCompiler::new(Arc::new(provider))
        .compile("Base")
        .await
        .unwrap();
    assert!(
        changed
            .constraints
            .iter()
            .any(|c| c.key == "ele-1" && c.expression == "id.exists()")
    );
}
