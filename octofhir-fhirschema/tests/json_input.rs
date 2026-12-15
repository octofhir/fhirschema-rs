use octofhir_fhirschema::{
    FhirVersion,
    validation::{ResourceJsonError, SourceIssue, parse_resource_json},
};

#[test]
fn duplicate_keys_use_decoded_names_and_object_scope() {
    let source = r#"{"name":[{"text":"123 \"text\": {}, 9999999999999999999999"},{"text":"other"}],"active":true}"#;
    assert!(parse_resource_json(source, FhirVersion::R5).is_ok());
    let source = r#"{"name":[{"text":"a","\u0074ext":"b"}]}"#;
    let Err(ResourceJsonError::Invalid(issues)) = parse_resource_json(source, FhirVersion::R4)
    else {
        panic!()
    };
    assert_eq!(
        issues,
        [SourceIssue::Duplicate(source.find(r#""\u0074"#).unwrap())]
    );
    assert!(matches!(
        parse_resource_json("{", FhirVersion::R5),
        Err(ResourceJsonError::Syntax(_))
    ));
}

#[test]
fn count_digits_before_numeric_conversion() {
    let ok = r#"{"n":[-999999999999999999,1.00000000000000000e-12,1e+22]}"#;
    let bad = r#"{"n":[1000000000000000000,1.000000000000000000e-24,-1.000000000000000000e+245]}"#;
    for v in [FhirVersion::R5, FhirVersion::R6] {
        assert!(parse_resource_json(ok, v).is_ok());
        let Err(ResourceJsonError::Invalid(issues)) = parse_resource_json(bad, v) else {
            panic!()
        };
        assert_eq!(issues.len(), 3);
        assert!(issues.iter().all(|i| matches!(i, SourceIssue::Decimal(_))));
    }
    for v in [FhirVersion::R4, FhirVersion::R4B] {
        assert!(parse_resource_json(bad, v).is_ok());
    }
}
