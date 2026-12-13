//! Structural checks on terminology resources need no terminology server.
use octofhir_fhirschema::{FhirValidator, FhirVersion};
use serde_json::{Value, json};

async fn paths(validator: &FhirValidator, resource: &Value) -> Vec<String> {
    let kind = resource["resourceType"].as_str().unwrap();
    let result = validator.validate(resource, vec![kind.to_owned()]).await;
    let mut paths = result
        .errors
        .iter()
        .map(|issue| {
            assert_eq!(issue.error_type, "FS1014", "{issue:?}");
            issue
                .path
                .iter()
                .map(|part| part.as_str().unwrap())
                .collect::<Vec<_>>()
                .join(".")
        })
        .collect::<Vec<_>>();
    paths.sort();
    paths
}

#[tokio::test]
async fn included_and_excluded_systems_require_absolute_uris_even_when_contained() {
    for version in [
        FhirVersion::R4,
        FhirVersion::R4B,
        FhirVersion::R5,
        FhirVersion::R6,
    ] {
        let validator = FhirValidator::from_embedded(version, None);
        let mut values = json!({
            "resourceType":"ValueSet","status":"active",
            "contained":[{"resourceType":"CodeSystem","id":"local","status":"active",
                "url":"https://example.org/cs","content":"complete"}],
            "compose":{
                "include":[
                    {"system":"https://example.org/cs","_system":{"extension":[{
                        "url":"http://hl7.org/fhir/StructureDefinition/valueset-system","valueCanonical":"#local"
                    }]}},
                    {"valueSet":["https://example.org/vs"]}
                ],
                "exclude":[{"system":"urn:oid:1.2.3.4"}]
            }
        });
        assert_eq!(
            paths(&validator, &values).await,
            Vec::<String>::new(),
            "{version:?}"
        );
        values["compose"]["include"][0]["system"] = json!("#local");
        values["compose"]["exclude"][0]["system"] = json!("CodeSystem/local");
        assert_eq!(
            paths(&validator, &values).await,
            [
                "ValueSet.compose.exclude[0].system",
                "ValueSet.compose.include[0].system"
            ],
            "{version:?}"
        );
    }
}

#[tokio::test]
async fn terminology_canonical_urls_are_checked_on_the_resource_and_its_children() {
    let validator = FhirValidator::from_embedded(FhirVersion::R4, None);
    let mut vs = json!({
        "resourceType":"ValueSet","url":"ValueSet/example","status":"active",
        "contained":[{"resourceType":"CodeSystem","id":"local","status":"active",
            "url":"local","content":"not-present"}],
        "compose":{"include":[{"system":"#local"}]}
    });
    let invalid = [
        "ValueSet.compose.include[0].system",
        "ValueSet.contained[0].url",
        "ValueSet.url",
    ];
    assert_eq!(paths(&validator, &vs).await, invalid);
    vs["url"] = json!("urn:uuid:6a2ee390-978e-42c6-8f88-c17dff3bd8a");
    vs["contained"][0]["url"] = json!("urn:uuid:f3b2bd36-199b-4591-b4db-f49db0912b6");
    assert_eq!(paths(&validator, &vs).await, invalid);
    vs["url"] = json!("urn:uuid:6a2ee390-978e-42c6-8f88-c17dff3bd8a3");
    vs["contained"][0]["url"] = json!("urn:uuid:f3b2bd36-199b-4591-b4db-f49db0912b62");
    vs["compose"]["include"][0]["system"] = vs["contained"][0]["url"].clone();
    assert!(paths(&validator, &vs).await.is_empty());
}

#[tokio::test]
async fn a_code_system_supplement_cannot_declare_complete_content() {
    for version in [
        FhirVersion::R4,
        FhirVersion::R4B,
        FhirVersion::R5,
        FhirVersion::R6,
    ] {
        let validator = FhirValidator::from_embedded(version, None);
        let mut cs = json!({"resourceType":"CodeSystem","status":"active","content":"complete"});
        assert!(paths(&validator, &cs).await.is_empty());
        cs["supplements"] = json!("http://loinc.org");
        assert_eq!(paths(&validator, &cs).await, ["CodeSystem.content"]);
        cs["content"] = json!("supplement");
        assert!(paths(&validator, &cs).await.is_empty());
    }
}

#[tokio::test]
async fn a_supplement_needs_its_base_system_without_a_fhirpath_evaluator() {
    for version in [FhirVersion::R4, FhirVersion::R5, FhirVersion::R6] {
        let v = FhirValidator::from_embedded(version, None);
        let cs = json!({"resourceType":"CodeSystem","status":"draft","content":"supplement"});
        let result = v.validate(&cs, vec!["CodeSystem".into()]).await;
        assert_eq!(result.errors.len(), 1, "{result:?}");
        assert_eq!(result.errors[0].error_type, "FS1011");
        assert_eq!(
            result.errors[0].path,
            [json!("CodeSystem"), json!("supplements")]
        );
    }
}

#[tokio::test]
async fn a_system_version_is_separate_and_ordinary_uri_fields_can_still_be_relative() {
    let v = FhirValidator::from_embedded(FhirVersion::R5, None);
    let mut set = json!({"resourceType":"ValueSet","status":"active",
        "compose":{"include":[{"system":"http://loinc.org","version":"2.78"}]}});
    assert!(paths(&v, &set).await.is_empty());
    for invalid in [
        "http://loinc.org|2.78",
        "https://example.org/missing space",
        "urn:uuid:FB486BE5-9BBA-49FB-9328-DABAC17E0C60",
    ] {
        set["compose"]["include"][0]["system"] = json!(invalid);
        assert_eq!(
            paths(&v, &set).await,
            ["ValueSet.compose.include[0].system"]
        );
    }
    let params =
        json!({"resourceType":"Parameters","parameter":[{"name":"link","valueUri":"#fragment"}]});
    assert!(paths(&v, &params).await.is_empty());
}
