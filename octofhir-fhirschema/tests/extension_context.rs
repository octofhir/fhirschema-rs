use octofhir_fhirschema::{FhirValidator, FhirVersion, StructureInterfaces};
use serde_json::{Value, json};

const URL: &str = "https://example.org/StructureDefinition/mark";
fn validator(context: Value) -> FhirValidator {
    let mut interfaces = StructureInterfaces::default();
    interfaces.register(&json!({"resourceType":"StructureDefinition","type":"Extension","derivation":"constraint","url":URL,"context":context}));
    FhirValidator::from_embedded(FhirVersion::R5, None).with_structure_interfaces(interfaces)
}
fn extension() -> Value {
    json!({"url":URL,"valueString":"ok"})
}
fn element(path: &str) -> Value {
    json!({"type":"element","expression":path})
}

#[tokio::test]
async fn element_context_resets_at_embedded_resources_and_checks_all_alternatives() {
    let bundle = json!({"resourceType":"Bundle","type":"collection","entry":[{"resource":{
        "resourceType":"Patient","meta":{"extension":[extension()]}}}]});
    let result = validator(json!([element("Encounter.meta")]))
        .validate(&bundle, vec!["Bundle".into()])
        .await;
    assert_eq!(result.errors.len(), 1, "{result:?}");
    assert_eq!(
        result.errors[0].path,
        json!(["Bundle", "entry[0]", "resource", "meta", "extension[0]"])
            .as_array()
            .unwrap()
            .clone()
    );
    for alternatives in [
        json!([element("Resource.meta")]),
        json!([element("Encounter.meta"), element("Patient.meta")]),
        json!([element("Encounter.meta"), element("Meta")]),
        json!([element("Encounter.meta"),{"type":"fhirpath","expression":"Patient.meta"}]),
    ] {
        let result = validator(alternatives)
            .validate(&bundle, vec!["Bundle".into()])
            .await;
        assert!(result.valid, "{result:?}");
    }
}

#[tokio::test]
async fn indexed_primitives_match_element_paths_but_not_sibling_fields() {
    let patient = json!({"resourceType":"Patient","name":[{"family":"A","_family":{"extension":[extension()]},
        "given":["B"],"_given":[{"extension":[extension()]}]}]});
    let result = validator(json!([element("Patient.name.given")]))
        .validate(&patient, vec!["Patient".into()])
        .await;
    assert_eq!(result.errors.len(), 1, "{result:?}");
    assert_eq!(result.errors[0].path[2], json!("_family"));
}
