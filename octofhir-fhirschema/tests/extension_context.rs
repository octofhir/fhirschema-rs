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

#[tokio::test]
async fn core_datatype_context_distinguishes_a_name_from_its_family_primitive() {
    let ext = json!({"url":"http://hl7.org/fhir/StructureDefinition/humanname-mothers-family","valueString":"Smith"});
    let patient = json!({"resourceType":"Patient","name":[
        {"family":"Smith","_family":{"extension":[ext]}},
        {"family":"Smith","extension":[ext]},
        {"given":["Jane"],"_given":[{"extension":[ext]}]}
    ]});
    for release in [FhirVersion::R4, FhirVersion::R4B] {
        let result = FhirValidator::from_embedded(release, None)
            .validate(&patient, vec!["Patient".into()])
            .await;
        assert_eq!(result.errors.len(), 2, "{result:?}");
        for i in [1, 2] {
            assert!(
                result
                    .errors
                    .iter()
                    .any(|e| e.path[1] == json!(format!("name[{i}]"))),
                "{result:?}"
            );
        }
    }
}

#[tokio::test]
async fn modifier_status_uses_the_registered_root_and_cross_version_field() {
    let mut interfaces = StructureInterfaces::default();
    interfaces.register(&json!({"resourceType":"StructureDefinition","type":"Extension","derivation":"constraint","url":URL,
        "snapshot":{"element":[{"path":"Extension","isModifier":false},{"path":"Extension.url","isModifier":true}]}}));
    let validator =
        FhirValidator::from_embedded(FhirVersion::R4, None).with_structure_interfaces(interfaces);
    let modifier = json!({"url":"http://hl7.org/fhir/5.0/StructureDefinition/extension-DeviceRequest.doNotPerform","valueBoolean":true});
    for (regular, special, count) in [
        (extension(), modifier.clone(), 0),
        (modifier, extension(), 2),
    ] {
        let request = json!({"resourceType":"DeviceRequest","extension":[regular],"modifierExtension":[special],
            "status":"completed","intent":"original-order","codeCodeableConcept":{"text":"test"},"subject":{"reference":"Patient/example"}});
        let result = validator
            .validate(&request, vec!["DeviceRequest".into()])
            .await;
        assert_eq!(result.errors.len(), count, "{result:?}");
    }
}

#[tokio::test]
async fn explicit_local_rules_override_core_even_when_context_is_undecidable() {
    let url = "http://hl7.org/fhir/StructureDefinition/humanname-mothers-family";
    let mut interfaces = StructureInterfaces::default();
    interfaces.register(&json!({"resourceType":"StructureDefinition","type":"Extension","derivation":"constraint","url":url,
        "differential":{"element":[{"path":"Extension","isModifier":true}]},
        "context":[{"type":"fhirpath","expression":"Patient"}]}));
    let validator =
        FhirValidator::from_embedded(FhirVersion::R4, None).with_structure_interfaces(interfaces);
    let patient =
        json!({"resourceType":"Patient","modifierExtension":[{"url":url,"valueString":"Smith"}]});
    let result = validator.validate(&patient, vec!["Patient".into()]).await;
    assert!(result.valid, "{result:?}");
}

#[tokio::test]
async fn recursive_parts_reuse_parameter_extension_context_without_leaking_to_root() {
    let ext = json!({"url":"http://hl7.org/fhir/StructureDefinition/operationdefinition-allowed-type","valueUri":"Reference"});
    let mut param =
        json!({"name":"leaf","use":"in","min":0,"max":"1","type":"Element","extension":[ext]});
    for _ in 0..2 {
        param = json!({"name":"parent","use":"in","min":0,"max":"1","part":[param]});
    }
    let op = json!({"resourceType":"OperationDefinition","name":"Test","status":"active","kind":"operation",
        "code":"test","system":true,"type":false,"instance":false,"extension":[ext],"parameter":[param]});
    let result = FhirValidator::from_embedded(FhirVersion::R4, None)
        .validate(&op, vec!["OperationDefinition".into()])
        .await;
    assert_eq!(result.errors.len(), 1, "{result:?}");
    assert_eq!(
        result.errors[0].path,
        vec![json!("OperationDefinition"), json!("extension[0]")]
    );
}

#[tokio::test]
async fn nested_primitive_extensions_restore_paths_between_siblings() {
    let metadata = json!({"extension":[{
        "url":"https://example.org/outer",
        "extension":[{"url":"inner","valueUnknown":"bad"}]
    }]});
    let patient = json!({"resourceType":"Patient","name":[
        {"family":"A","_family":metadata},
        {"family":"B"},
        {"given":["C","D"],"_given":[null,metadata]}
    ]});
    let result = FhirValidator::from_embedded(FhirVersion::R5, None)
        .validate(&patient, vec!["Patient".into()])
        .await;
    let paths: Vec<_> = result.errors.iter().map(|e| &e.path).collect();
    assert_eq!(
        json!(paths),
        json!([
            [
                "Patient",
                "name[0]",
                "_family",
                "extension[0]",
                "extension[0]",
                "valueUnknown"
            ],
            [
                "Patient",
                "name[2]",
                "_given[1]",
                "extension[0]",
                "extension[0]",
                "valueUnknown"
            ]
        ]),
        "{result:?}"
    );
}
