//! A reslice refines its parent. A value that qualifies for both is counted
//! once toward the parent's limits and once toward the child's limits.
use octofhir_fhirschema::{FhirValidator, FhirVersion, get_schemas, translate};
use serde_json::{Value, json};

fn validator(discriminator: &str) -> FhirValidator {
    let profile=translate(serde_json::from_value(json!({
        "resourceType":"StructureDefinition","name":"Example","status":"active",
        "url":"https://example.org/Example","type":"Patient","kind":"resource","abstract":false,
        "derivation":"constraint","baseDefinition":"http://hl7.org/fhir/StructureDefinition/Patient",
        "differential":{"element":[
           {"id":"Patient.extension","path":"Patient.extension","slicing":{"discriminator":[{"type":"value","path":"$this.url"},{"type":"pattern","path":discriminator}],"rules":"open"}},
           {"id":"Patient.extension:identifier","path":"Patient.extension","sliceName":"identifier","min":1,"max":"2","type":[{"code":"Extension","profile":["https://example.org/id"]}]},
           {"id":"Patient.extension:identifier/a","path":"Patient.extension","sliceName":"identifier/a","min":0,"max":"1"},
           {"id":"Patient.extension:identifier/a.value[x].system","path":"Patient.extension.value[x].system","min":1,"patternUri":"urn:a"},
           {"id":"Patient.extension:identifier/a.value[x].use","path":"Patient.extension.value[x].use","min":1},
           {"id":"Patient.extension:identifier/b","path":"Patient.extension","sliceName":"identifier/b","min":0,"max":"1"},
           {"id":"Patient.extension:identifier/b.value[x].system","path":"Patient.extension.value[x].system","min":1,"patternUri":"urn:b"}
        ]}
    })).unwrap(),None).unwrap();
    let mut schemas = get_schemas(FhirVersion::R5).clone();
    schemas.insert(profile.url.clone(), profile);
    FhirValidator::from_schemas(schemas, None)
}
fn ext(code: &str) -> Value {
    json!({"url":"https://example.org/id","valueIdentifier":{"system":format!("urn:{code}"),"use":"usual","value":"x"}})
}
async fn check(v: &FhirValidator, items: Value) -> Vec<String> {
    let patient = json!({"resourceType":"Patient","extension":items});
    v.validate(&patient, vec!["https://example.org/Example".into()])
        .await
        .errors
        .into_iter()
        .filter_map(|e| e.message)
        .collect()
}
#[tokio::test]
async fn an_open_parent_accepts_other_children_and_aggregates_their_counts() {
    for path in ["value.system", "value.ofType(Identifier).system"] {
        let v = validator(path);
        let good = check(&v, json!([ext("a"), ext("b")])).await;
        assert!(good.is_empty(), "{path} {good:?}");
        assert!(check(&v, json!([ext("a"), ext("other")])).await.is_empty());
        let over = check(&v, json!([ext("a"), ext("b"), ext("other")])).await;
        assert_eq!(over.len(), 1, "{over:?}");
        assert!(
            over[0].contains("'identifier' allows maximum 2"),
            "{over:?}"
        );
        let duplicate = check(&v, json!([ext("a"), ext("a")])).await;
        assert!(
            duplicate
                .iter()
                .any(|s| s.contains("identifier/a") && s.contains("maximum 1")),
            "{duplicate:?}"
        );
    }
}
#[tokio::test]
async fn a_child_cannot_match_without_its_parent_url() {
    let v = validator("value.system");
    let mut other = ext("a");
    other["url"] = json!("https://example.org/other");
    let errors = check(&v, json!([other])).await;
    assert!(
        errors
            .iter()
            .any(|s| s.contains("'identifier' requires minimum")),
        "{errors:?}"
    );
    assert!(check(&v, json!([ext("a"), other])).await.is_empty());
}
#[tokio::test]
async fn a_reslice_requirement_applies_to_its_own_choice_value_only() {
    let v = validator("value.ofType(Identifier).system");
    let mut a = ext("a");
    a["valueIdentifier"].as_object_mut().unwrap().remove("use");
    let errors = check(&v, json!([a])).await;
    assert!(errors.iter().any(|m| m.contains("use")), "{errors:?}");
    let mut b = ext("b");
    b["valueIdentifier"].as_object_mut().unwrap().remove("use");
    assert!(check(&v, json!([b])).await.is_empty());
}
