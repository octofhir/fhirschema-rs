//! FHIR JSON integer64 and Attachment validation with embedded release schemas.

use octofhir_fhirschema::{FhirValidator, FhirVersion, get_schemas};
use serde_json::json;

#[tokio::test]
async fn integer64_is_a_bounded_decimal_string() {
    let v = FhirValidator::from_schemas(get_schemas(FhirVersion::R5).clone(), None);
    for (value, valid) in [
        (json!("-9223372036854775808"), true),
        (json!("9223372036854775807"), true),
        (json!("+42"), true),
        (json!("0"), true),
        (json!("-0"), false),
        (json!("01"), false),
        (json!(" 42"), false),
        (json!("9223372036854775808"), false),
        (json!("-9223372036854775809"), false),
        (json!(42), false),
    ] {
        let input =
            json!({"resourceType":"Parameters","parameter":[{"name":"x","valueInteger64":value}]});
        let result = v.validate(&input, vec!["Parameters".into()]).await;
        assert_eq!(
            result.errors.is_empty(),
            valid,
            "{input}: {:?}",
            result.errors
        );
    }
}

#[tokio::test]
async fn check_decoded_bytes_for_numeric_and_string_sizes() {
    for (version, size) in [(FhirVersion::R4, json!(3)), (FhirVersion::R5, json!("3"))] {
        let v = FhirValidator::from_schemas(get_schemas(version).clone(), None);
        let mut input = json!({"resourceType":"Parameters","parameter":[{"name":"x","valueAttachment":{
            "contentType":"text/plain", "data":"Y W\r\nJj", "size":size,
            "hash":"qZk+NkcGgWq6PiVxeFDCbJzQ2J0="
        }}]});
        let result = v.validate(&input, vec!["Parameters".into()]).await;
        assert!(result.errors.is_empty(), "{:?}", result.errors);
        input["parameter"][0]["valueAttachment"]["data"] = json!("YWJjZA==");
        let result = v.validate(&input, vec!["Parameters".into()]).await;
        assert_eq!(result.errors.len(), 2, "{:?}", result.errors);
        for field in ["size", "hash"] {
            assert!(
                result
                    .errors
                    .iter()
                    .any(|e| e.error_type == "FS1014" && e.path.last() == Some(&json!(field)))
            );
        }
        input["parameter"][0]["valueAttachment"]["data"] = json!("YmFk=padding");
        let result = v.validate(&input, vec!["Parameters".into()]).await;
        assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
        let error = &result.errors[0];
        assert_eq!(error.path.last(), Some(&json!("data")));
        assert!(error.value.is_none());
        assert!(!error.message.as_deref().unwrap().contains("YmFk"));
        input["parameter"][0]["valueAttachment"] =
            json!({"url":"https://example.org/blob", "size":size});
        let result = v.validate(&input, vec!["Parameters".into()]).await;
        assert!(result.errors.is_empty(), "{:?}", result.errors);
    }
}
