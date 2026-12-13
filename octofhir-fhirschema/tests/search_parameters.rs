//! HL7 validator api/sp-composite.json and the boundaries of the same rule.
use octofhir_fhirschema::{FhirValidator, FhirVersion};
use serde_json::{Value, json};

fn parameter() -> Value {
    json!({
        "resourceType":"SearchParameter", "url":"https://example.org/SearchParameter/Test",
        "name":"Test", "status":"active", "description":"Component code and value",
        "code":"component-code-value-quantity", "base":["Observation"], "type":"composite",
        "component":[
            {"definition":"http://hl7.org/fhir/SearchParameter/Observation-component-code", "expression":"code"},
            {"definition":"http://hl7.org/fhir/SearchParameter/Observation-component-value-quantity", "expression":"value.as(Quantity)"}
        ]
    })
}

#[tokio::test]
async fn a_composite_requires_at_least_two_components() {
    for version in [
        FhirVersion::R4,
        FhirVersion::R4B,
        FhirVersion::R5,
        FhirVersion::R6,
    ] {
        let validator = FhirValidator::from_embedded(version, None);
        let mut sp = parameter();
        let result = validator
            .validate(&sp, vec!["SearchParameter".into()])
            .await;
        assert!(result.valid, "{version:?} {result:?}");
        sp["component"].as_array_mut().unwrap().pop();
        let one = sp.clone();
        sp.as_object_mut().unwrap().remove("component");
        for incomplete in [&one, &sp] {
            let result = validator
                .validate(incomplete, vec!["SearchParameter".into()])
                .await;
            assert!(
                !result.valid && result.errors.len() == 1,
                "{version:?} {incomplete} {result:?}"
            );
            assert_eq!(result.errors[0].error_type, "FS1011");
            assert_eq!(
                result.errors[0].path,
                [json!("SearchParameter"), json!("component")]
            );
        }
        sp["type"] = json!("token");
        let result = validator
            .validate(&sp, vec!["SearchParameter".into()])
            .await;
        assert!(result.valid, "{version:?} {result:?}");
    }
}

#[tokio::test]
async fn embedded_parameters_report_the_location_of_the_composite() {
    let validator = FhirValidator::from_embedded(FhirVersion::R4, None);
    let mut sp = parameter();
    sp.as_object_mut().unwrap().remove("component");
    let input = json!({"resourceType":"Parameters","parameter":[{"name":"search","resource":sp}]});
    let result = validator.validate(&input, vec!["Parameters".into()]).await;
    assert_eq!(result.errors.len(), 1, "{result:?}");
    assert_eq!(result.errors[0].error_type, "FS1011");
    assert_eq!(
        json!(result.errors[0].path),
        json!(["Parameters", "parameter[0]", "resource", "component"])
    );
}
