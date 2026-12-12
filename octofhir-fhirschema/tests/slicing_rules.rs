//! Rules that apply to a repeating element, including inherited slices.
use octofhir_fhirschema::{FhirSchema, FhirValidator, FhirVersion, get_schemas, translate};
use serde_json::{Value, json};

fn profile(name: &str, base: &str, elements: Value) -> FhirSchema {
    translate(
        serde_json::from_value(json!({
            "resourceType":"StructureDefinition","status":"active","name":name,
            "url":format!("https://example.org/{name}"),"kind":"resource","type":"Patient",
            "baseDefinition":base,"derivation":"constraint","abstract":false,
            "differential":{"element":elements}
        }))
        .unwrap(),
        None,
    )
    .unwrap()
}

fn validator(rules: &str) -> FhirValidator {
    let base = profile(
        "BaseIds",
        "http://hl7.org/fhir/StructureDefinition/Patient",
        json!([
            {"id":"Patient.identifier","path":"Patient.identifier","slicing":{"rules":rules,"discriminator":[{"type":"value","path":"system"}]}},
            {"id":"Patient.identifier:local","path":"Patient.identifier","sliceName":"local","min":1,"max":"2"},
            {"id":"Patient.identifier:local.system","path":"Patient.identifier.system","min":1,"fixedUri":"urn:local"},
            {"id":"Patient.identifier:local.value","path":"Patient.identifier.value","min":1}
        ]),
    );
    let derived = profile(
        "MoreIds",
        &base.url,
        json!([
            {"id":"Patient.identifier","path":"Patient.identifier"},
            {"id":"Patient.identifier:system","path":"Patient.identifier","sliceName":"system","min":0,"max":"*"},
            {"id":"Patient.identifier:system.system","path":"Patient.identifier.system","min":1,"fixedUri":"urn:system"}
        ]),
    );
    let mut map = get_schemas(FhirVersion::R4).clone();
    for p in [base, derived] {
        map.insert(p.url.clone(), p);
    }
    FhirValidator::from_schemas(map, None)
}

async fn check(v: &FhirValidator, profile: &str, ids: Value) -> Vec<(String, String)> {
    let mut input = json!({"resourceType":"Patient","active":true});
    if !ids.is_null() {
        input["identifier"] = ids;
    }
    v.validate(&input, vec![format!("https://example.org/{profile}")])
        .await
        .errors
        .into_iter()
        .map(|e| {
            (
                e.path
                    .iter()
                    .map(|s| s.as_str().unwrap())
                    .collect::<Vec<_>>()
                    .join("."),
                e.message.unwrap_or_default(),
            )
        })
        .collect()
}

fn local() -> Value {
    json!({"system":"urn:local","value":"a"})
}
fn other() -> Value {
    json!({"system":"urn:other","value":"b"})
}

#[tokio::test]
async fn open_at_end_has_one_unmatched_tail() {
    let v = validator("openAtEnd");
    assert!(
        check(&v, "BaseIds", json!([local(), other(), other()]))
            .await
            .is_empty()
    );
    let errors = check(&v, "BaseIds", json!([other(), local(), other()])).await;
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert_eq!(errors[0].0, "Patient.identifier[0]");
    assert!(errors[0].1.contains("openAtEnd"));
    let v = validator("open");
    assert!(
        check(&v, "BaseIds", json!([other(), local()]))
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn missing_repeating_property_cannot_satisfy_a_required_slice() {
    let errors = check(&validator("open"), "BaseIds", Value::Null).await;
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(
        errors[0].1.contains("local") || errors[0].1.contains("identifier"),
        "{errors:?}"
    );
}

#[tokio::test]
async fn a_derived_slice_inherits_discriminators_and_keeps_the_existing_slices() {
    let v = validator("openAtEnd");
    let system = json!({"system":"urn:system"});
    let errors = check(&v, "MoreIds", json!([local(), system, other()])).await;
    assert!(errors.is_empty(), "{errors:?}");
    let errors = check(&v, "MoreIds", json!([system])).await;
    assert!(
        errors.iter().any(|(_, msg)| msg.contains("local")),
        "{errors:?}"
    );
    let errors = check(&v, "MoreIds", json!([{"system":"urn:local"},system])).await;
    assert!(
        errors.iter().any(|(_, msg)| msg.contains("value")),
        "{errors:?}"
    );
    let errors = check(&v, "MoreIds", json!([local(), other(), system])).await;
    assert!(
        errors.iter().any(|(_, msg)| msg.contains("openAtEnd")),
        "{errors:?}"
    );
}
