use octofhir_fhirschema::translate;
use serde_json::{Value, json};

fn schema(path: &str, types: Value) -> Value {
    let profile = serde_json::from_value(json!({
        "resourceType":"StructureDefinition","type":"Observation","kind":"resource",
        "id":"different-profile-id","url":"https://example.org/ObservationTest","name":"ObservationTest",
        "status":"draft","derivation":"constraint","baseDefinition":"http://hl7.org/fhir/StructureDefinition/Observation",
        "differential":{"element":[
            {"id":path,"path":path,"type":types,"binding":{"strength":"required","valueSet":"https://example.org/states|1"}}
        ]}
    })).unwrap();
    serde_json::to_value(translate(profile, None).unwrap()).unwrap()
}

#[test]
fn differential_choice_binding_survives_type_restriction_without_snapshot() {
    let result = schema("Observation.value[x]", json!([{"code":"CodeableConcept"}]));
    let fields = &result["elements"];
    assert_eq!(
        fields["valueCodeableConcept"]["binding"]["valueSet"], "https://example.org/states|1",
        "{result}"
    );
    assert_eq!(
        fields["valueCodeableConcept"]["binding"]["strength"],
        "required"
    );
    assert!(fields["value"].get("binding").is_none());
}

#[test]
fn only_bindable_variants_receive_a_choice_binding() {
    let result = schema(
        "Observation.value[x]",
        json!([{"code":"boolean"},{"code":"CodeableConcept"},{"code":"Quantity"}]),
    );
    let fields = &result["elements"];
    for name in ["valueCodeableConcept", "valueQuantity"] {
        assert_eq!(fields[name]["binding"]["strength"], "required", "{result}");
    }
    for name in ["value", "valueBoolean"] {
        assert!(fields[name].get("binding").is_none(), "{result}");
    }
}
