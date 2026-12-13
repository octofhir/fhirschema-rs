//! Bundle identity and mandatory Composition targets are local checks.
use octofhir_fhirschema::{FhirValidator, FhirVersion, get_schemas};
use serde_json::{Value, json};

fn validator() -> FhirValidator {
    FhirValidator::from_schemas(get_schemas(FhirVersion::R4).clone(), None)
}

async fn paths(v: &FhirValidator, bundle: &Value) -> Vec<String> {
    v.validate(bundle, vec!["Bundle".into()])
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

fn patient(full_url: &str) -> Value {
    json!({"fullUrl": full_url, "resource": {"resourceType":"Patient","id":"p"}})
}

#[tokio::test]
async fn restful_identity_is_consistent_and_opaque_urls_remain_opaque() {
    let v = validator();
    let bundle = json!({"resourceType":"Bundle","type":"collection","entry":[
        patient("https://a-b.example:443/base/Patient/p"),
        patient("urn:uuid:84c77e27-5419-4eca-b3d4-dcc570fbd4b1"),
        patient("https://a-b.example/static/opaque"),
        patient("Patient/p"), patient("http://example.org/Patient/o"),
        patient("https://a.example/Patient/p/_history/1"),
        patient("https://example.org/Practitioner/p")
    ]});
    assert_eq!(
        paths(&v, &bundle).await,
        [
            "Bundle.entry[3].fullUrl",
            "Bundle.entry[4].fullUrl",
            "Bundle.entry[5].fullUrl",
            "Bundle.entry[6].fullUrl"
        ]
    );
    let post = json!({"resourceType":"Bundle","type":"transaction","entry":[
        {"request":{"method":"POST","url":"Patient"},"resource":{"resourceType":"Patient","active":true}}]});
    assert!(paths(&v, &post).await.is_empty());
}

#[tokio::test]
async fn search_metadata_is_checked_in_search_context_only() {
    let v = validator();
    let mut bundle = json!({"resourceType":"Bundle","type":"searchset","link":[
        {"relation":"self","url":"https://example.org/Patient"},
        {"relation":"self","url":"https://example.org/Patient"},
        {"relation":"related","url":"https://example.org/a"},
        {"relation":"related","url":"https://example.org/b"}
    ],"entry":[
        {"fullUrl":"https://example.org/page/1","resource":{"resourceType":"Patient","active":true},"search":{"mode":"match"}},
        {"fullUrl":"https://example.org/page/2","resource":{"resourceType":"Patient","id":"q"},"search":{"mode":"outcome"}},
        {"fullUrl":"https://example.org/page/3","resource":{"resourceType":"OperationOutcome","issue":[{"severity":"warning","code":"processing"}]},"search":{"mode":"outcome"}}
    ]});
    assert_eq!(
        paths(&v, &bundle).await,
        [
            "Bundle.link[1].relation",
            "Bundle.entry[0].resource.id",
            "Bundle.entry[1].search.mode"
        ]
    );
    bundle["type"] = json!("collection");
    bundle.as_object_mut().unwrap().remove("link");
    bundle["entry"] = json!([{"fullUrl":"urn:uuid:c45cd144-18c2-46b0-9a3b-b3d4fcdc7899","resource":{"resourceType":"Patient","active":true}}]);
    assert!(paths(&v, &bundle).await.is_empty());
}

fn document() -> Value {
    json!({"resourceType":"Bundle","type":"document",
        "identifier":{"system":"https://example.org/ids","value":"doc"},
        "timestamp":"2024-01-01T00:00:00Z",
        "entry":[
            {"fullUrl":"https://example.org/fhir/Composition/c","resource":{
                "resourceType":"Composition","id":"c","status":"final","type":{"text":"Example"},"title":"Report",
                "date":"2024-01-01","subject":{"reference":"Patient/p"},
                "author":[{"reference":"urn:uuid:43dfcd3f-99ab-4937-88a6-528f216bc07a"}],
                "section":[{"section":[{"entry":[{"reference":"Patient/p/_history/2"}]}]}]
            }},
            {"fullUrl":"urn:uuid:43dfcd3f-99ab-4937-88a6-528f216bc07a","resource":{"resourceType":"Practitioner","id":"a"}},
            {"fullUrl":"https://example.org/fhir/Patient/p","resource":{"resourceType":"Patient","id":"p","meta":{"versionId":"2"}}}
        ]
    })
}

#[tokio::test]
async fn document_references_respect_rest_base_version_and_urn() {
    let v = validator();
    let mut doc = document();
    assert_eq!(paths(&v, &doc).await, Vec::<String>::new());
    doc["entry"][2]["resource"]["meta"]["versionId"] = json!("3");
    let section = "Bundle.entry[0].resource.section[0].section[0].entry[0].reference";
    assert_eq!(paths(&v, &doc).await, [section]);
    doc["entry"][2]["fullUrl"] = json!("https://another.example.org/Patient/p");
    doc["entry"][1]["fullUrl"] = json!("urn:uuid:43dfcd3f-99ab-4937-88a6-528f216bc07b");
    let mut errors = paths(&v, &doc).await;
    errors.sort();
    assert_eq!(
        errors,
        [
            "Bundle.entry[0].resource.author[0].reference",
            section,
            "Bundle.entry[0].resource.subject.reference"
        ]
    );
}

#[tokio::test]
async fn non_restful_origin_cannot_resolve_relative_references_by_guessing_an_id() {
    let v = validator();
    let mut doc = document();
    doc["entry"][0]["fullUrl"] = json!("urn:uuid:3c09f516-c2cb-4fd6-bbb5-2e78387ea614");
    let composition = &mut doc["entry"][0]["resource"];
    composition["subject"]["reference"] = json!("https://example.org/fhir/Patient/p");
    assert_eq!(
        paths(&v, &doc).await,
        ["Bundle.entry[0].resource.section[0].section[0].entry[0].reference"]
    );
    let composition = &mut doc["entry"][0]["resource"];
    composition["section"][0]["section"][0]["entry"][0] = json!({"display":"No literal target"});
    composition["author"] = json!([{"reference":"#inner"}]);
    composition["contained"] = json!([{"resourceType":"Practitioner","id":"inner"}]);
    assert!(paths(&v, &doc).await.is_empty());
}

#[tokio::test]
async fn conditional_reference_checks_parameter_pairs_without_rejecting_empty_values() {
    // The official bundle-conditional-reference-good/bad pair differs only in the final pair.
    for version in [
        FhirVersion::R4,
        FhirVersion::R4B,
        FhirVersion::R5,
        FhirVersion::R6,
    ] {
        let v = FhirValidator::from_embedded(version, None);
        let mut bundle = json!({"resourceType":"Bundle","type":"transaction","entry":[{
            "request":{"method":"POST","url":"Observation"},
            "resource":{"resourceType":"Observation","status":"final","code":{"text":"Example"}}
        }]});
        for reference in [
            "Device?identifier=1234&what=",
            "Device?identifier=x&identifier=y",
            "Device?identifier:of-type=urn:oid:1.2.3|abc",
            "Device?organization.name=North%20Lab",
            "Device?identifier=encoded%3Dvalue",
            "https://example.org/Device/1?opaque",
            "Device/1",
        ] {
            bundle["entry"][0]["resource"]["device"] = json!({"reference":reference});
            let issues = paths(&v, &bundle).await;
            assert!(issues.is_empty(), "{version:?} {reference} {issues:?}");
        }
        for reference in [
            "Device?identifier=1234&?==",
            "Device?identifier=1234&missing",
            "Device?identifier=x&what?=1",
            "Device?identifier=has space",
            "Device?",
        ] {
            bundle["entry"][0]["resource"]["device"] = json!({"reference":reference});
            assert_eq!(
                paths(&v, &bundle).await,
                ["Bundle.entry[0].resource.device.reference"],
                "{version:?} {reference}"
            );
        }
    }
}
