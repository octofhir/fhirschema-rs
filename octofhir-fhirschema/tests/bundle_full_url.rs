//! Bundle identity is checked even without FHIRPath or external resolvers.
use octofhir_fhirschema::{FhirValidator, FhirVersion, get_schemas};
use serde_json::json;

#[tokio::test]
async fn malformed_uuid_entries_are_reported_at_each_full_url() {
    let validator = FhirValidator::from_schemas(get_schemas(FhirVersion::R4).clone(), None);
    let bundle = json!({
        "resourceType": "Bundle",
        "type": "collection",
        "entry": [
            {"fullUrl":"urn:uuid:patient-1","resource":{"resourceType":"Patient","id":"patient-1"}},
            {"fullUrl":"urn:uuid:12345678-1234-1234-1234-123456789abc","resource":{"resourceType":"Patient"}},
            {"fullUrl":"urn:uuid:observation-1","resource":{"resourceType":"Observation","status":"final","code":{"text":"Test"}}}
        ]
    });
    let result = validator.validate(&bundle, vec!["Bundle".into()]).await;
    assert!(!result.valid);
    let mut paths = Vec::new();
    for error in result.errors {
        assert!(error.message.unwrap_or_default().contains("UUID"));
        paths.push(
            error
                .path
                .iter()
                .map(|p| p.as_str().unwrap())
                .collect::<Vec<_>>()
                .join("."),
        );
    }
    assert_eq!(
        paths,
        ["Bundle.entry[0].fullUrl", "Bundle.entry[2].fullUrl"]
    );
}

#[tokio::test]
async fn uuid_syntax_applies_to_the_urn_before_the_fragment() {
    let validator = FhirValidator::from_schemas(get_schemas(FhirVersion::R4).clone(), None);
    for (url, expected) in [
        ("urn:uuid:00000000-0000-0000-0000-000000000000", true),
        ("urn:uuid:12345678-1234-9234-1234-123456789abc", true),
        ("urn:uuid:12345678-1234-1234-1234-123456789abc#ABC", true),
        ("urn:example:patient-1", true),
        ("urn:uuid:", false),
        ("urn:uuid:12345678123412341234123456789abc", false),
        ("urn:uuid:12345678-1234-1234-1234-123456789abz", false),
        ("urn:uuid:12345678-1234-1234-1234-123456789abC", false),
        ("urn:uuid:12345678-1234-1234-1234-123456789abc?x", false),
        ("urn:uuid:patient-1#ABC", false),
    ] {
        let bundle = json!({
            "resourceType":"Bundle", "type":"collection",
            "entry":[{"fullUrl":url,"resource":{"resourceType":"Patient","id":"p"}}]
        });
        let result = validator.validate(&bundle, vec!["Bundle".into()]).await;
        assert_eq!(result.valid, expected, "{url}: {:?}", result.errors);
    }
}

#[tokio::test]
async fn embedded_bundle_errors_keep_the_containing_path() {
    let validator = FhirValidator::from_schemas(get_schemas(FhirVersion::R4).clone(), None);
    let params = json!({
        "resourceType": "Parameters",
        "parameter": [{"name":"batch","resource":{
            "resourceType":"Bundle","type":"transaction",
            "entry":[{"fullUrl":"urn:uuid:local","resource":{"resourceType":"Patient"},
                "request":{"method":"POST","url":"Patient"}}]
        }}]
    });
    let result = validator.validate(&params, vec!["Parameters".into()]).await;
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    let path = result.errors[0]
        .path
        .iter()
        .map(|p| p.as_str().unwrap())
        .collect::<Vec<_>>()
        .join(".");
    assert_eq!(path, "Parameters.parameter[0].resource.entry[0].fullUrl");
}
