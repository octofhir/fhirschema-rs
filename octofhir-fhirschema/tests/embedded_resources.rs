//! Resource-valued slots in Bundle and Parameters have their own identity scope.
use octofhir_fhirschema::{FhirValidator, FhirVersion, ValidationResult, get_schemas};
use serde_json::{Value, json};

fn validator() -> FhirValidator {
    FhirValidator::from_schemas(get_schemas(FhirVersion::R4).clone(), None)
}

async fn validate(v: &FhirValidator, resource: &Value) -> ValidationResult {
    v.validate(
        resource,
        vec![resource["resourceType"].as_str().unwrap().to_owned()],
    )
    .await
}

fn patient() -> Value {
    json!({"resourceType":"Patient","id":"p",
        "contained":[{"resourceType":"Organization","id":"org","name":"Example"}],
        "managingOrganization":{"reference":"#org"}})
}

#[tokio::test]
async fn wrappers_are_not_contained_resources_and_scopes_do_not_leak() {
    let v = validator();
    let mut second = patient();
    second["id"] = json!("q");
    for resource in [
        json!({"resourceType":"Parameters","parameter":[{"name":"wrapper","part":[{"name":"subject","resource":patient()}]}]}),
        json!({"resourceType":"Bundle","type":"collection","entry":[
            {"fullUrl":"https://example.org/Patient/p","resource":patient()},
            {"fullUrl":"https://example.org/Patient/q","resource":second}]}),
    ] {
        let result = validate(&v, &resource).await;
        assert!(result.valid, "{:?}", result.errors);
    }
    let result = validate(
        &v,
        &json!({"resourceType":"Patient","contained":[patient()]}),
    )
    .await;
    assert!(result.errors.iter().any(|e| {
        e.message
            .as_deref()
            .is_some_and(|m| m.contains("nested contained"))
    }));
}

#[tokio::test]
async fn duplicate_local_ids_are_ambiguous_even_across_types() {
    let v = validator();
    let mut input = patient();
    input["contained"]
        .as_array_mut()
        .unwrap()
        .push(json!({"resourceType":"Practitioner","id":"org"}));
    let result = validate(&v, &input).await;
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert_eq!(
        result.errors[0].path,
        vec![json!("Patient"), json!("contained[1]"), json!("id")]
    );
}

#[tokio::test]
async fn validate_nested_fields_at_their_actual_resource_path() {
    let v = validator();
    let input = json!({"resourceType":"Bundle","type":"collection","entry":[{
        "resource":{"resourceType":"Patient","contained":[{"resourceType":"Organization","id":"org_1"}],"activ":true}
    }]});
    let result = validate(&v, &input).await;
    let paths: Vec<_> = result.errors.iter().map(|e| json!(e.path)).collect();
    assert!(
        paths.contains(&json!(["Bundle", "entry[0]", "resource", "activ"])),
        "{paths:?}"
    );
    assert!(
        paths.contains(&json!([
            "Bundle",
            "entry[0]",
            "resource",
            "contained[0]",
            "id"
        ])),
        "{paths:?}"
    );
    assert_eq!(paths.len(), 2);
    let input = json!({"resourceType":"Parameters","parameter":[{"name":"arg","part":[{"name":"obs","resource":{"resourceType":"Observation"}}]}]});
    let result = validate(&v, &input).await;
    assert!(
        result
            .errors
            .iter()
            .any(|e| e.message.as_deref().is_some_and(|m| m.contains("status"))),
        "{:?}",
        result.errors
    );
}

#[tokio::test]
async fn an_embedded_type_must_resolve_to_a_resource_and_never_to_a_canonical() {
    let v = validator();
    for kind in [
        "",
        "HumanName",
        "NotAResource",
        "http://hl7.org/fhir/StructureDefinition/Patient",
    ] {
        let result=validate(&v,&json!({"resourceType":"Parameters","parameter":[{"name":"r","resource":{"resourceType":kind,"id":"x"}}]})).await;
        assert!(!result.valid, "accepted {kind}");
    }
}

#[tokio::test]
async fn custom_resource_specializations_can_supply_only_a_snapshot() {
    let doc = json!({"resourceType":"StructureDefinition","url":"https://example.org/StructureDefinition/Widget","name":"Widget","status":"active","kind":"resource","type":"Widget","derivation":"specialization","baseDefinition":"http://hl7.org/fhir/StructureDefinition/DomainResource",
      "snapshot":{"element":[{"path":"Widget"},{"path":"Widget.active","min":1,"max":"1","type":[{"code":"boolean"}]},{"path":"Widget.name","max":"*","type":[{"code":"string"}]}]}});
    let mut schemas = get_schemas(FhirVersion::R5).clone();
    let schema =
        octofhir_fhirschema::translate(serde_json::from_value(doc).unwrap(), None).unwrap();
    schemas.insert("Widget".into(), schema);
    let v = FhirValidator::from_schemas(schemas, None);
    let good = json!({"resourceType":"Widget","id":"w","active":true,"name":["a","b"]});
    let result = validate(&v, &good).await;
    assert!(result.valid, "{:?}", result.errors);
    for bad in [
        json!({"resourceType":"Widget"}),
        json!({"resourceType":"Widget","active":"true"}),
    ] {
        assert!(!validate(&v, &bad).await.valid);
    }
}
