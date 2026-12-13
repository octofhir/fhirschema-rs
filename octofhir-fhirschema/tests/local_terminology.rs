//! Checks apply to declared FHIR types and unambiguous, local definitions only.
use octofhir_fhirschema::{FhirValidator, FhirVersion, LocalTerminology, get_schemas};
use serde_json::{Value, json};
use std::sync::Arc;
const SYSTEM: &str = "https://example.org/cs";
const SCOPE: &str = "https://example.org/vs";

fn system() -> Value {
    json!({"resourceType":"CodeSystem","content":"complete","caseSensitive":true,"url":SYSTEM,
    "version":"1","concept":[{"code":"parent","concept":[{"code":"A"}]}]})
}
fn validator(version: FhirVersion, resources: &[Value]) -> FhirValidator {
    let mut local = LocalTerminology::default();
    for r in resources {
        local.register(r);
    }
    FhirValidator::from_schemas(get_schemas(version).clone(), None)
        .with_local_terminology(Arc::new(local))
}
async fn issues(v: &FhirValidator, resource: Value) -> Vec<String> {
    let report = v
        .validate(
            &resource,
            vec![resource["resourceType"].as_str().unwrap().to_owned()],
        )
        .await;
    report
        .errors
        .iter()
        .map(|e| {
            assert_eq!(e.error_type, "FS1014", "{e:?}");
            e.path
                .iter()
                .map(|p| p.as_str().unwrap())
                .collect::<Vec<_>>()
                .join(".")
        })
        .collect()
}
fn observation(coding: Value) -> Value {
    json!({"resourceType":"Observation","status":"final","code":{"coding":[coding]}})
}

#[tokio::test]
async fn checks_nested_codes_and_only_coding_fields() {
    let v = validator(FhirVersion::R4, &[system()]);
    assert!(
        issues(&v, observation(json!({"system":SYSTEM,"code":"A"})))
            .await
            .is_empty()
    );
    assert_eq!(
        issues(&v, observation(json!({"system":SYSTEM,"code":"a"}))).await,
        ["Observation.code.coding[0].code"]
    );
    let mut obs = observation(json!({"system":"https://other.org","code":"other"}));
    obs["valueQuantity"] = json!({"value":3,"system":SYSTEM,"code":"missing"});
    assert!(issues(&v, obs).await.is_empty());
}
#[tokio::test]
async fn supplements_cannot_introduce_codes_or_be_used_as_systems() {
    let mut supplement = system();
    supplement["url"] = json!("https://example.org/supplement");
    supplement["supplements"] = json!(SYSTEM);
    supplement["concept"] = json!([{"code":"extra"}]);
    let v = validator(FhirVersion::R4, &[system(), supplement]);
    assert_eq!(
        issues(
            &v,
            observation(json!({"system":"https://example.org/supplement","code":"extra"}))
        )
        .await,
        ["Observation.code.coding[0].system"]
    );
    assert_eq!(
        issues(&v, observation(json!({"system":SYSTEM,"code":"extra"}))).await,
        ["Observation.code.coding[0].code"]
    );
}
#[tokio::test]
async fn fragment_unknown_version_and_ambiguous_references_are_inconclusive() {
    let mut fragment = system();
    fragment["version"] = json!("2");
    fragment["content"] = json!("fragment");
    let v = validator(FhirVersion::R5, &[system(), fragment]);
    for version in [None, Some("2"), Some("3")] {
        let mut c = json!({"system":SYSTEM,"code":"unknown"});
        if let Some(pin) = version {
            c["version"] = json!(pin);
        }
        assert!(issues(&v, observation(c)).await.is_empty());
    }
    assert_eq!(
        issues(
            &v,
            observation(json!({"system":SYSTEM,"version":"1","code":"unknown"}))
        )
        .await,
        ["Observation.code.coding[0].code"]
    );
}
fn explicit_set() -> Value {
    json!({"resourceType":"ValueSet","url":SCOPE,"version":"2","compose":{"include":[{"system":SYSTEM,"concept":[{"code":"A"}]}]}})
}
fn mapping() -> Value {
    json!({"resourceType":"ConceptMap","status":"draft","sourceScopeCanonical":format!("{SCOPE}|2"),"targetScopeCanonical":format!("{SCOPE}|2"),
 "group":[{"source":format!("{SYSTEM}|1"),"target":format!("{SYSTEM}|1"),"element":[{"code":"parent","target":[{"code":"parent","relationship":"equivalent"}]}]}]})
}
#[tokio::test]
async fn source_and_target_scopes_resolve_independently() {
    let v = validator(FhirVersion::R5, &[system(), explicit_set()]);
    let mut map = mapping();
    assert_eq!(
        issues(&v, map.clone()).await,
        [
            "ConceptMap.group[0].element[0].code",
            "ConceptMap.group[0].element[0].target[0].code"
        ]
    );
    map["sourceScopeCanonical"] = json!(format!("{SCOPE}|3"));
    assert_eq!(
        issues(&v, map.clone()).await,
        ["ConceptMap.group[0].element[0].target[0].code"]
    );
    map["group"][0]["element"][0]["target"][0]["code"] = json!("A");
    assert!(issues(&v, map).await.is_empty());
}
#[tokio::test]
async fn filters_and_other_unresolved_inclusions_are_not_closed_lists() {
    let mut vs = explicit_set();
    vs["compose"]["include"].as_array_mut().unwrap().push(
        json!({"system":SYSTEM,"filter":[{"property":"concept","op":"is-a","value":"parent"}]}),
    );
    let v = validator(FhirVersion::R5, &[system(), vs]);
    assert!(issues(&v, mapping()).await.is_empty());
}
#[tokio::test]
async fn insensitive_codes_work_for_membership_and_explicit_scopes() {
    let mut cs = system();
    cs["caseSensitive"] = json!(false);
    let v = validator(FhirVersion::R5, &[cs, explicit_set()]);
    assert!(
        issues(&v, observation(json!({"system":SYSTEM,"code":"a"})))
            .await
            .is_empty()
    );
    let mut map = mapping();
    let e = &mut map["group"][0]["element"][0];
    e["code"] = json!("a");
    e["target"][0]["code"] = json!("a");
    assert!(issues(&v, map).await.is_empty());
}
