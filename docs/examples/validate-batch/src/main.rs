//! Reuse a compiled R4 schema and check an invariant across independent inputs.
use octofhir_fhirpath::{FhirPathEngine, create_function_registry};
use octofhir_fhirschema::{EmbeddedSchemaProvider, FhirValidator, FhirVersion, ModelFhirVersion};
use serde_json::json;
use std::sync::Arc;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let model = Arc::new(EmbeddedSchemaProvider::new(ModelFhirVersion::R4));
    let engine = FhirPathEngine::new(Arc::new(create_function_registry()), model).await?;
    let validator = FhirValidator::from_embedded(FhirVersion::R4, Some(Arc::new(engine)));
    let plan = validator
        .prepare_validation(vec!["Observation".into()])
        .await?;

    let measured = Arc::new(json!({
        "resourceType": "Observation",
        "status": "final",
        "code": {"text": "Temperature"},
        "valueQuantity": {"value": 37, "unit": "Cel"}
    }));
    let mut conflicting = measured.as_ref().clone();
    conflicting["dataAbsentReason"] = json!({"text": "Unknown"});

    // obs-6 excludes an absence reason when a value is present.
    for (record, expect_valid) in [
        (measured.clone(), true),
        (Arc::new(conflicting), false),
        (measured, true),
    ] {
        let result = plan.validate_shared(&record).await;
        let keys: Vec<_> = result
            .errors
            .iter()
            .filter_map(|e| e.constraint_key.as_deref())
            .collect();
        println!("valid={} constraints={keys:?}", result.valid);
        assert_eq!(result.valid, expect_valid, "{:?}", result.errors);
        assert_eq!(keys.contains(&"obs-6"), !expect_valid);
    }
    Ok(())
}
