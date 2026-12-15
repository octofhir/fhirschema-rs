//! Core primitive semantics are shared by the validator and the embedded model.
use octofhir_fhirschema::{FhirValidator, FhirVersion, get_schemas, translate};
use serde_json::{Value, json};

fn validator(version: FhirVersion) -> FhirValidator {
    FhirValidator::from_schemas(get_schemas(version).clone(), None)
}

#[test]
fn core_primitive_aliases_apply_only_to_the_corresponding_standard_paths() {
    for (name, version, extension, expected) in [
        ("Resource", "4.0.1", "string", "id"),
        ("Element", "4.3.0", "id", "string"),
        ("Example", "4.0.1", "string", "string"),
    ] {
        let schema=translate(serde_json::from_value(json!({
            "resourceType":"StructureDefinition","name":name,"url":format!("http://hl7.org/fhir/StructureDefinition/{name}"),
            "kind":"resource","version":version,"type":name,"status":"active","derivation":"specialization",
            "differential":{"element":[
              {"path":name},
              {"path":format!("{name}.id"),"type":[{"code":"http://hl7.org/fhirpath/System.String",
              "extension":[{"url":"http://hl7.org/fhir/StructureDefinition/structuredefinition-fhir-type","valueUrl":extension}]}]}
            ]}
        })).unwrap(),None).unwrap();
        assert_eq!(
            schema.elements.unwrap()["id"].type_name.as_deref(),
            Some(expected),
            "{name}"
        );
    }
}

#[tokio::test]
async fn resource_id_is_lexical_but_element_id_is_a_string() {
    for version in [
        FhirVersion::R4,
        FhirVersion::R4B,
        FhirVersion::R5,
        FhirVersion::R6,
    ] {
        let model = get_schemas(version);
        if model.is_empty() {
            continue;
        }
        let v = validator(version);
        let patient = json!({"resourceType":"Patient","id":"aZ-1.".repeat(12)+"abcd","name":[{"id":"given_name","family":"Test"}]});
        let result = v.validate(&patient, vec!["Patient".into()]).await;
        assert!(result.valid, "{version:?}: {:?}", result.errors);
        for invalid in [
            "a".repeat(65),
            "bad_id".to_owned(),
            "&".to_owned(),
            "".to_owned(),
        ] {
            let result = v
                .validate(
                    &json!({"resourceType":"Patient","id":invalid}),
                    vec!["Patient".into()],
                )
                .await;
            assert!(
                result
                    .errors
                    .iter()
                    .any(|e| e.path == vec![json!("Patient"), json!("id")]),
                "{version:?} {invalid}: {:?}",
                result.errors
            );
        }
    }
}

#[tokio::test]
async fn fhir_strings_have_a_unicode_character_limit_and_bounded_errors() {
    let v = validator(FhirVersion::R4);
    let mut patient = json!({"resourceType":"Patient","name":[{"family":"é".repeat(1024*1024)}]});
    assert!(v.validate(&patient, vec!["Patient".into()]).await.valid);
    patient["name"][0]["family"] = json!("é".repeat(1024 * 1024 + 1));
    let result = v.validate(&patient, vec!["Patient".into()]).await;
    assert!(!result.valid);
    assert!(serde_json::to_string(&result).unwrap().len() < 1024);
}

#[tokio::test]
async fn parallel_primitive_arrays_have_no_empty_arrays_or_unpaired_nulls() {
    let v = validator(FhirVersion::R4);
    let ext = json!({"extension":[{"url":"http://example.org/masked","valueBoolean":true}]});
    for (name, valid) in [
        (json!({"family":"Test","_given":[]}), false),
        (json!({"given":["David"],"_given":[]}), false),
        (json!({"family":"Test","_given":[null,ext]}), false),
        (json!({"given":["David"],"_given":[null,null]}), false),
        (json!({"given":["David",null],"_given":[null,ext]}), true),
        (json!({"given":["David"],"_given":[null,ext]}), true),
        (json!({"_given":[ext]}), true),
        (json!({"given":["David","Peter"],"_given":[ext]}), true),
    ] {
        let patient = json!({"resourceType":"Patient","name":[name]});
        let result = v.validate(&patient, vec!["Patient".into()]).await;
        assert_eq!(result.valid, valid, "{name} {:?}", result.errors);
        if !valid {
            assert!(result.errors.iter().any(|e| {
                e.path
                    .last()
                    .and_then(Value::as_str)
                    .is_some_and(|p| p.starts_with("given"))
            }));
        }
    }
}

#[tokio::test]
async fn extension_only_repetitions_count_toward_profile_limits() {
    let sample: octofhir_fhirschema::FhirSchema = serde_json::from_value(json!({
        "name":"Example", "url":"https://example.org/Example", "kind":"resource",
        "type":"Example", "class":"resource",
        "elements":{"item":{"type":"string","array":true,"min":2,"max":2}}
    }))
    .unwrap();
    let v = FhirValidator::from_schemas([("Example".to_owned(), sample)].into(), None);
    let ext = json!({"extension":[{"url":"https://example.org/missing","valueBoolean":true}]});
    for (row, valid) in [
        (json!({"_item":[ext]}), false),
        (json!({"item":["one"],"_item":[null,ext]}), true),
        (json!({"item":["one"],"_item":[null,ext,ext]}), false),
        (json!({"_item":[ext,ext]}), true),
    ] {
        let result = v.validate(&row, vec!["Example".into()]).await;
        assert_eq!(result.valid, valid, "{row} {:?}", result.errors);
    }
}

#[tokio::test]
async fn legacy_fhir_comments_are_unknown_fields_at_the_resource_root_too() {
    for version in [
        FhirVersion::R4,
        FhirVersion::R4B,
        FhirVersion::R5,
        FhirVersion::R6,
    ] {
        let validator = FhirValidator::from_embedded(version, None);
        for comments in [json!([]), json!(["comment"]), json!(["comment", true])] {
            let patient = json!({"resourceType":"Patient","fhir_comments":comments});
            let result = validator.validate(&patient, vec!["Patient".into()]).await;
            assert_eq!(result.errors.len(), 1, "{version:?} {result:?}");
            assert_eq!(result.errors[0].error_type, "FS1001");
            assert_eq!(
                result.errors[0].path,
                [json!("Patient"), json!("fhir_comments")]
            );
        }
    }
}

#[tokio::test]
async fn a_guide_dependency_cannot_end_in_an_empty_version_separator() {
    for version in [
        FhirVersion::R4,
        FhirVersion::R4B,
        FhirVersion::R5,
        FhirVersion::R6,
    ] {
        let validator = FhirValidator::from_embedded(version, None);
        for (suffix, valid) in [
            ("", true),
            ("|1.0.0", true),
            ("|1.0.0#example", true),
            ("|", false),
        ] {
            let guide = json!({
                "resourceType":"ImplementationGuide", "name":"Example", "packageId":"example.fhir",
                "url":"https://example.org/ImplementationGuide/test","status":"draft",
                "fhirVersion":["4.0.1"],
                "dependsOn":[
                    {"uri":"https://example.org/ImplementationGuide/core"},
                    {"uri":format!("https://example.org/ImplementationGuide/other{suffix}")}
                ]
            });
            let result = validator
                .validate(&guide, vec!["ImplementationGuide".into()])
                .await;
            assert_eq!(result.valid, valid, "{version:?} {guide:?} {result:?}");
            if !valid {
                assert_eq!(result.errors.len(), 1);
                assert_eq!(result.errors[0].error_type, "FS1014");
                assert_eq!(
                    result.errors[0].path,
                    [
                        json!("ImplementationGuide"),
                        json!("dependsOn[1]"),
                        json!("uri")
                    ]
                );
            }
        }
    }
}

#[tokio::test]
async fn hl7_guide_metadata_is_opt_in_and_scoped_to_the_canonical_namespace() {
    let mut guide = json!({
        "resourceType":"ImplementationGuide","name":"Example","packageId":"example.fhir",
        "url":"http://hl7.org/fhir/test/ImplementationGuide/sample","status":"draft",
        "fhirVersion":["4.0.1"]
    });
    let v = validator(FhirVersion::R4);
    let default = v.validate(&guide, vec!["ImplementationGuide".into()]).await;
    assert!(default.valid, "{default:?}");
    let v = v.with_hl7_guide_metadata_checks(true);
    let missing = v.validate(&guide, vec!["ImplementationGuide".into()]).await;
    assert_eq!(missing.errors.len(), 2, "{missing:?}");
    for issue in missing.errors {
        assert_eq!(
            issue.path,
            vec![json!("ImplementationGuide"), json!("extension")]
        );
    }
    guide["extension"] = json!([{
        "url":"http://hl7.org/fhir/StructureDefinition/structuredefinition-wg","valueCode":"fhir"
    }]);
    let partial = v.validate(&guide, vec!["ImplementationGuide".into()]).await;
    assert_eq!(partial.errors.len(), 1, "{partial:?}");
    assert!(
        partial.errors[0]
            .message
            .as_ref()
            .unwrap()
            .contains("standards-status")
    );
    guide["extension"].as_array_mut().unwrap().push(json!({
        "url":"http://hl7.org/fhir/StructureDefinition/structuredefinition-standards-status","valueCode":"draft"
    }));
    let complete = v.validate(&guide, vec!["ImplementationGuide".into()]).await;
    assert!(complete.valid, "{complete:?}");
    guide.as_object_mut().unwrap().remove("extension");
    for url in [
        "https://hl7.org/fhir-other/ImplementationGuide/sample",
        "http://hl7.org.example/fhir/ImplementationGuide/sample",
    ] {
        guide["url"] = json!(url);
        let other = v.validate(&guide, vec!["ImplementationGuide".into()]).await;
        assert!(other.valid, "{other:?}");
    }
}

#[tokio::test]
async fn publication_workgroup_requires_a_root_extension_only_in_the_hl7_namespace() {
    let v = validator(FhirVersion::R4).with_hl7_publication_workgroup(true);
    let wg = json!({"url":"http://hl7.org/fhir/StructureDefinition/structuredefinition-wg","valueCode":"fhir"});
    let mut vs = json!({"resourceType":"ValueSet","status":"draft","publisher":"HL7"});
    for url in [
        "http://example.org/fhir/test",
        "http://hl7.org/fhir-other/test",
        "https://hl7.org/fhir/test",
        "http://terminology.hl7.org/ValueSet/test",
    ] {
        vs["url"] = json!(url);
        let result = v.validate(&vs, vec!["ValueSet".into()]).await;
        assert!(result.valid, "{url}: {result:?}");
    }
    vs["url"] = json!("http://hl7.org/fhir/uv/test/ValueSet/one");
    vs["publisher"] = json!("Test");
    vs["extension"] = json!([{"url":"http://example.org/outer","extension":[wg]}]);
    let result = v.validate(&vs, vec!["ValueSet".into()]).await;
    assert_eq!(result.errors.len(), 1, "{result:?}");
    assert_eq!(
        result.errors[0].path,
        vec![json!("ValueSet"), json!("extension")]
    );
    vs["extension"] = json!([wg]);
    let result = v.validate(&vs, vec!["ValueSet".into()]).await;
    assert!(result.valid, "{result:?}");
}
