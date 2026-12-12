//! A complex fixed[x] closes the value, whereas pattern[x] permits extra data.
use octofhir_fhirschema::{FhirValidator, FhirVersion, get_schemas, translate};
use serde_json::{Value, json};

async fn validate(elements: Value, patient: Value) -> Vec<String> {
    let sd=serde_json::from_value(json!({
        "resourceType":"StructureDefinition","name":"Example","status":"active",
        "url":"https://example.org/Example","type":"Patient","kind":"resource","abstract":false,
        "derivation":"constraint","baseDefinition":"http://hl7.org/fhir/StructureDefinition/Patient",
        "differential":{"element":elements}
    })).unwrap();
    let profile = translate(sd, None).unwrap();
    let encoded = serde_json::to_vec(&profile).unwrap();
    let mut map = get_schemas(FhirVersion::R4).clone();
    map.insert(profile.url, serde_json::from_slice(&encoded).unwrap());
    FhirValidator::from_schemas(map, None)
        .validate(&patient, vec!["https://example.org/Example".into()])
        .await
        .errors
        .into_iter()
        .map(|e| {
            e.path
                .iter()
                .map(|s| s.as_str().unwrap())
                .collect::<Vec<_>>()
                .join(".")
        })
        .collect()
}

#[tokio::test]
async fn fixed_complex_fields_and_nested_arrays_are_exact_after_roundtrip() {
    let name = json!({"family":"Test","given":["One","Two"]});
    let rule = json!([{"path":"Patient.name","fixedHumanName":name}]);
    let input = json!({"resourceType":"Patient","name":[{"given":["One","Two"],"family":"Test"}]});
    assert!(validate(rule.clone(), input).await.is_empty());
    for wrong in [
        json!({"family":"Test","given":["One","Two"],"use":"usual"}),
        json!({"family":"Test","given":["One","Two","Three"]}),
        json!({"family":"Test","given":["Two","One"]}),
        json!({"family":"Test"}),
    ] {
        let input = json!({"resourceType":"Patient","name":[name,wrong]});
        assert_eq!(
            validate(rule.clone(), input).await,
            ["Patient.name[1]"],
            "{wrong}"
        );
    }
    let rule = json!([{"path":"Patient.name","patternHumanName":name}]);
    let input = json!({"resourceType":"Patient","name":[{"family":"Test","given":["Two","One","Three"],"use":"usual"}]});
    assert!(validate(rule, input).await.is_empty());
}

#[tokio::test]
async fn a_fixed_object_supplies_the_discriminator_without_closing_other_slices() {
    let elements = json!([
        {"path":"Patient.telecom","id":"Patient.telecom","slicing":{"rules":"open","discriminator":[{"type":"value","path":"use"}]}},
        {"path":"Patient.telecom","id":"Patient.telecom:home","sliceName":"home","min":1,"max":"1","fixedContactPoint":{"use":"home"}}
    ]);
    let mut patient = json!({"resourceType":"Patient","telecom":[{"use":"home"},{"use":"work","system":"phone","value":"123"}]});
    assert!(validate(elements.clone(), patient.clone()).await.is_empty());
    patient["telecom"][0]["system"] = json!("phone");
    assert_eq!(validate(elements, patient).await, ["Patient.telecom[0]"]);
}
