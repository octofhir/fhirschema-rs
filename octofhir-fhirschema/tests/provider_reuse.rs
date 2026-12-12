//! Provider caches must never store validation results or leak between models.
use octofhir_fhir_model::ValidationProvider;
use octofhir_fhirschema::{
    EmbeddedSchemaProvider, FhirSchema, FhirVersion, ValidationProviderBuilder, get_schemas,
};
use serde_json::json;
use std::sync::Arc;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn embedded_model_is_shared_and_concurrent_results_remain_input_specific() {
    let model = Arc::new(EmbeddedSchemaProvider::r4());
    assert!(std::ptr::eq(model.schemas(), get_schemas(FhirVersion::R4)));
    let mut tasks = tokio::task::JoinSet::new();
    for i in 0..32 {
        let model = model.clone();
        tasks.spawn(async move {
            let valid = i % 2 == 0;
            let patient = if valid {
                json!({"resourceType":"Patient","active":true})
            } else {
                json!({"resourceType":"Patient","active":"yes"})
            };
            let result = if i % 4 < 2 {
                model
                    .validate_resource_against_profile(
                        &patient,
                        "http://hl7.org/fhir/StructureDefinition/Patient",
                    )
                    .await
            } else {
                model
                    .validate_resource_against_resource_type(&patient, "Patient")
                    .await
            };
            assert_eq!(result.unwrap().valid, valid);
        });
    }
    while let Some(done) = tasks.join_next().await {
        done.unwrap();
    }
    assert!(
        model
            .validate_resource_against_profile(&json!({}), "https://example.org/Missing")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn identical_keys_in_two_custom_models_do_not_share_compiled_schemas() {
    let make = |required: bool| {
        let mut schema = FhirSchema {
            url: "https://example.org/Local".into(),
            name: "Local".into(),
            type_name: "Patient".into(),
            kind: "resource".into(),
            ..Default::default()
        };
        if required {
            schema.required = Some(vec!["active".into()]);
        }
        ValidationProviderBuilder::new(FhirVersion::R4)
            .with_schemas(std::collections::HashMap::from([(
                "Local".to_owned(),
                schema,
            )]))
            .build()
            .unwrap()
    };
    let required = make(true);
    let optional = make(false);
    let patient = json!({"resourceType":"Patient"});
    for key in ["Local", "https://example.org/Local", "Local"] {
        assert!(!required.validate(&patient, key).await.unwrap());
        assert!(optional.validate(&patient, key).await.unwrap());
    }
    assert!(required.validate(&patient, "Patient").await.is_err());
}

#[tokio::test]
async fn a_dynamic_context_uses_its_own_profiles() {
    use octofhir_fhirschema::{FhirSchemaValidationProvider, ValidationContext};
    let schema = FhirSchema {
        url: "https://example.org/Local".into(),
        name: "Local".into(),
        kind: "resource".into(),
        type_name: "Patient".into(),
        required: Some(vec!["active".into()]),
        ..Default::default()
    };
    let source = Arc::new(EmbeddedSchemaProvider::r4());
    let provider = FhirSchemaValidationProvider::from_dynamic_provider(
        source,
        ValidationContext {
            schemas: std::collections::HashMap::from([("Local".into(), schema)]),
        },
    )
    .await
    .unwrap();
    assert!(
        !provider
            .validate(
                &json!({"resourceType":"Patient"}),
                "https://example.org/Local"
            )
            .await
            .unwrap()
    );
    assert!(
        provider
            .validate(&json!({"resourceType":"Patient"}), "Missing")
            .await
            .is_err()
    );
}

#[tokio::test]
async fn borrowed_validator_keeps_release_specific_definitions() {
    use octofhir_fhirschema::FhirValidator;
    for version in [
        FhirVersion::R4,
        FhirVersion::R4B,
        FhirVersion::R5,
        FhirVersion::R6,
    ] {
        let schemas = get_schemas(version);
        if schemas.is_empty() {
            continue;
        }
        let v = FhirValidator::from_embedded(version, None);
        let owned = FhirValidator::from_schemas(schemas.clone(), None);
        let url = schemas["Patient"].url.clone();
        for patient in [
            json!({"resourceType":"Patient","active":true}),
            json!({"resourceType":"Patient","active":"true"}),
        ] {
            for name in ["Patient", &url] {
                let result = v.validate(&patient, vec![name.to_owned()]).await;
                let previous = owned.validate(&patient, vec![name.to_owned()]).await;
                assert_eq!(result.valid, previous.valid, "{version:?} {name}");
                assert_eq!(result.errors.len(), previous.errors.len());
                assert_eq!(result.valid, patient["active"].is_boolean());
            }
        }
    }
}
