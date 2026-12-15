//! SearchParameter structure, inheritance and model-specific expressions.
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

fn search(base: &str, expression: &str) -> Value {
    let mut sp = parameter();
    sp.as_object_mut().unwrap().remove("component");
    sp["base"] = json!([base]);
    sp["type"] = json!("string");
    sp["expression"] = json!(expression);
    sp["processingMode"] = json!("normal");
    sp
}

async fn fields(v: &FhirValidator, sp: &Value) -> Vec<String> {
    v.validate(sp, vec!["SearchParameter".into()])
        .await
        .errors
        .into_iter()
        .map(|e| e.path.last().unwrap().as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn derived_parameters_keep_the_parent_type_and_narrow_the_base() {
    let v = FhirValidator::from_embedded(FhirVersion::R4, None);
    let mut sp = search("Organization", "Organization.name");
    sp.as_object_mut().unwrap().remove("processingMode");
    let parent = "http://hl7.org/fhir/SearchParameter/Organization-name";
    sp["derivedFrom"] = json!(format!("{parent}|4.0.1"));
    assert!(fields(&v, &sp).await.is_empty());
    sp["type"] = json!("token");
    assert_eq!(fields(&v, &sp).await, ["type"]);
    sp["type"] = json!("string");
    sp["base"] = json!(["Patient"]);
    sp["expression"] = json!("Patient.name");
    assert_eq!(fields(&v, &sp).await, ["base[0]"]);
    sp["derivedFrom"] = json!(format!("{parent}|9.0"));
    assert!(fields(&v, &sp).await.is_empty());
}

#[tokio::test]
async fn active_search_bases_and_simple_paths_use_the_consuming_model() {
    let v = FhirValidator::from_embedded(FhirVersion::R5, None);
    let mut sp = search("DeviceUsage", "DeviceUsage.unknownField");
    assert_eq!(fields(&v, &sp).await, ["expression"]);
    sp["expression"] = json!("DeviceUsage.status");
    sp["base"] = json!(["DeviceUsage", "DeviceUseStatement"]);
    assert_eq!(fields(&v, &sp).await, ["base[1]"]);
    sp["_base"] = json!([null,{"extension":[{"url":"http://hl7.org/fhir/StructureDefinition/version-specific-use","extension":[{"url":"endFhirVersion","valueCode":"4.3"}]}]}]);
    assert!(fields(&v, &sp).await.is_empty());
    sp["expression"] = json!("DeviceUsage.extension('https://example.org/test').value");
    assert!(fields(&v, &sp).await.is_empty());
}

#[tokio::test]
async fn resource_search_parameters_can_narrow_to_concrete_types_and_inherit_fields() {
    for release in [
        FhirVersion::R4,
        FhirVersion::R4B,
        FhirVersion::R5,
        FhirVersion::R6,
    ] {
        let v = FhirValidator::from_embedded(release, None);
        let mut sp = search("Patient", "Patient.id");
        if matches!(release, FhirVersion::R4 | FhirVersion::R4B) {
            sp.as_object_mut().unwrap().remove("processingMode");
        }
        sp["derivedFrom"] = json!("http://hl7.org/fhir/SearchParameter/Resource-id");
        assert_eq!(fields(&v, &sp).await, ["type"], "{release:?}");
        sp["type"] = json!("token");
        assert!(fields(&v, &sp).await.is_empty(), "{release:?}");
        sp["expression"] = json!("Observation.id | Observation.status");
        assert_eq!(fields(&v, &sp).await, ["expression"], "{release:?}");
        sp["expression"] = json!("Patient.id | Patient.name.where(use='usual').text");
        assert!(fields(&v, &sp).await.is_empty());
    }
}

#[tokio::test]
async fn capability_search_types_follow_the_referenced_definition() {
    let v = FhirValidator::from_embedded(FhirVersion::R4, None);
    let parameter = json!({"name":"identifier","type":"string","definition":"http://hl7.org/fhir/SearchParameter/Patient-identifier|4.0.1"});
    let mut input = json!({"resourceType":"CapabilityStatement","status":"active","date":"2026-12-15","kind":"requirements","fhirVersion":"4.0.1","format":["json"],"rest":[{"mode":"server","searchParam":[parameter],"resource":[{"type":"Patient","searchParam":[parameter]}]}]});
    let validator = &v;
    let check = |doc: Value| async move {
        validator
            .validate(&doc, vec!["CapabilityStatement".into()])
            .await
            .errors
    };
    let errors = check(input.clone()).await;
    assert_eq!(errors.len(), 2, "{errors:?}");
    for e in errors {
        assert_eq!(e.error_type, "FS1014");
        assert_eq!(e.path.last(), Some(&json!("type")));
    }
    input["rest"][0]["searchParam"][0]["type"] = json!("token");
    input["rest"][0]["resource"][0]["searchParam"][0]["definition"] =
        json!("http://hl7.org/fhir/SearchParameter/Patient-identifier|5.0.0");
    assert!(check(input).await.is_empty());
}
