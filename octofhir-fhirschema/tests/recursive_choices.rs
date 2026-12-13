//! R6 Dosage.condition.value[x] can itself hold a Dosage.
use octofhir_fhirschema::{FhirValidator, FhirVersion, get_schemas, translate};
use serde_json::json;

#[tokio::test]
async fn r6_medication_request_profiles_compile_and_validate_nested_dosages() {
    let mut schemas = get_schemas(FhirVersion::R6).clone();
    let profile = translate(serde_json::from_value(json!({
        "resourceType":"StructureDefinition", "type":"MedicationRequest", "kind":"resource",
        "url":"https://example.org/RecordedRequest", "name":"RecordedRequest", "status":"active",
        "baseDefinition":"http://hl7.org/fhir/StructureDefinition/MedicationRequest",
        "derivation":"constraint", "differential":{"element":[
            {"path":"MedicationRequest.isRecordOfRequest","min":1}
        ]}
    })).unwrap(), None).unwrap();
    let url = profile.url.clone();
    schemas.insert(url.clone(), profile);
    let validator = FhirValidator::from_schemas(schemas, None);
    let mut request = json!({
        "resourceType":"MedicationRequest", "intent":"order","status":"active",
        "medication":{"reference":{"reference":"Medication/1"}},
        "subject":{"reference":"Patient/1"}
    });
    let base = validator
        .validate(&request, vec!["MedicationRequest".into()])
        .await;
    assert!(base.valid && base.warnings.is_empty(), "{base:?}");
    let missing = validator.validate(&request, vec![url.clone()]).await;
    assert!(!missing.valid && missing.errors.len() == 1, "{missing:?}");
    assert!(missing.errors[0].to_string().contains("isRecordOfRequest"));
    request["isRecordOfRequest"] = json!(false);
    request["dosageInstruction"] = json!({
        "renderedInstruction":"Example",
        "step":[{"component":[{"condition":[{
            "code":{"text":"Condition"},
            "valueDosage":{"condition":[{"code":{"text":"Nested"},"valueDosage":{"asNeeded":true}}]}
        }]}]}]
    });
    let valid = validator.validate(&request, vec![url.clone()]).await;
    assert!(valid.valid && valid.warnings.is_empty(), "{valid:?}");
    request["dosageInstruction"]["step"][0]["component"][0]["condition"][0]["valueDosage"]["condition"]
        [0]["valueDosage"]["asNeeded"] = json!("yes");
    let invalid = validator.validate(&request, vec![url]).await;
    assert!(!invalid.valid && invalid.errors.len() == 1, "{invalid:?}");
    // The diagnostic points to the inner dose, through both choice arms.
    let path = &invalid.errors[0].path;
    assert_eq!(path.last(), Some(&json!("asNeeded")));
    assert_eq!(
        path.iter().filter(|item| *item == "condition[0]").count(),
        2
    );
}

#[tokio::test]
async fn r6_core_types_reaching_dosage_compile_independently() {
    use octofhir_fhirschema::{FhirSchemaModelProvider, validation::SchemaCompiler};
    use std::sync::Arc;

    let compiler = SchemaCompiler::new(Arc::new(FhirSchemaModelProvider::from_embedded(
        FhirVersion::R6,
    )));
    for name in [
        "Dosage",
        "DosageCondition",
        "DosageDetails",
        "Extension",
        "ElementDefinition",
        "ActivityDefinition",
        "Claim",
        "ClaimResponse",
        "ExplanationOfBenefit",
        "MedicationDispense",
        "MedicationRequest",
        "MedicationStatement",
        "Parameters",
        "StructureDefinition",
        "Task",
    ] {
        compiler
            .compile(name)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
    }
}
