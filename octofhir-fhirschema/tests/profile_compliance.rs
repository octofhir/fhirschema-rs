//! A compliesWithProfile claim compares the effective rules of two profiles.
//! Their baseDefinition URLs and local slice names need not be identical.
use octofhir_fhirschema::{FhirValidator, FhirVersion, get_schemas, translate};
use serde_json::{Value, json};

const CLAIM: &str =
    "http://hl7.org/fhir/StructureDefinition/structuredefinition-compliesWithProfile";
const TARGET: &str = "https://example.org/StructureDefinition/Target";

fn profile(name: &str, rows: Value) -> Value {
    json!({
        "resourceType":"StructureDefinition","url":format!("https://example.org/StructureDefinition/{name}"),
        "name":name,"status":"active","kind":"resource","abstract":false,"type":"Patient",
        "baseDefinition":"http://hl7.org/fhir/StructureDefinition/Patient",
        "version":"1.0","derivation":"constraint","differential":{"element":rows}
    })
}

fn validator(profiles: &[Value]) -> FhirValidator {
    let mut schemas = get_schemas(FhirVersion::R5).clone();
    for profile in profiles {
        let schema = translate(serde_json::from_value(profile.clone()).unwrap(), None).unwrap();
        schemas.insert(schema.url.clone(), schema);
    }
    FhirValidator::from_schemas(schemas, None)
}

fn candidate(rows: Value) -> Value {
    let mut sd = profile("Candidate", rows);
    sd["extension"] = json!([{"url": CLAIM,"valueCanonical": TARGET}]);
    sd
}

async fn check(v: &FhirValidator, sd: &Value, violation: Option<&str>) {
    let result = v.validate(sd, vec!["StructureDefinition".into()]).await;
    if let Some(reason) = violation {
        assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
        let error = &result.errors[0];
        assert_eq!(error.error_type, "FS1014");
        assert_eq!(
            error.path,
            [
                json!("StructureDefinition"),
                json!("extension[0]"),
                json!("valueCanonical")
            ]
        );
        let message = error.message.as_deref().unwrap();
        assert!(
            message.contains(TARGET) && message.contains(reason),
            "{message}"
        );
    } else {
        assert!(result.errors.is_empty(), "{:?}", result.errors);
    }
}

#[tokio::test]
async fn inherited_limits_and_versioned_claims() {
    let base = profile("Base", json!([{"path":"Patient.name","min":1,"max":"2"}]));
    let mut target = profile("Target", json!([{"path":"Patient"}]));
    target["baseDefinition"] = base["url"].clone();
    let v = validator(&[base, target]);
    let mut sd = candidate(json!([{"path":"Patient.name","max":"0"}]));
    check(&v, &sd, Some("Patient.name")).await;
    sd["differential"]["element"] = json!([{"path":"Patient.name","min":1,"max":"*"}]);
    check(&v, &sd, Some("maximum")).await;
    sd["extension"][0]["valueCanonical"] = json!(format!("{TARGET}|2.0"));
    check(&v, &sd, None).await;
    sd["extension"][0]["valueCanonical"] = json!(format!("{TARGET}|1.0"));
    check(&v, &sd, Some("maximum")).await;
    sd["differential"]["element"] = json!([{"path":"Patient.name","min":1,"max":"1"}]);
    check(&v, &sd, None).await;
    sd["differential"]["element"] = json!([{"path":"Patient.active","min":1}]);
    check(&v, &sd, Some("minimum")).await;
    sd["baseDefinition"] = json!(TARGET);
    check(&v, &sd, None).await;
    sd["baseDefinition"] = json!("https://example.org/StructureDefinition/Unknown");
    check(&v, &sd, None).await;
}

#[tokio::test]
async fn honor_stronger_bindings_and_fixed_values_that_satisfy_a_pattern() {
    let rules = json!([{"path":"Patient.maritalStatus",
        "binding":{"strength":"extensible","valueSet":"https://example.org/ValueSet/Marital"},
        "patternCodeableConcept":{"coding":[{"system":"urn:example","code":"M"}]}}]);
    let v = validator(&[profile("Target", rules.clone())]);
    let mut sd = candidate(rules);
    let row = &mut sd["differential"]["element"][0];
    row["binding"]["strength"] = json!("required");
    row.as_object_mut()
        .unwrap()
        .remove("patternCodeableConcept");
    row["fixedCodeableConcept"] =
        json!({"coding":[{"system":"urn:example","code":"M","version":"2"}]});
    check(&v, &sd, None).await;
    sd["differential"]["element"][0]["binding"]["strength"] = json!("preferred");
    check(&v, &sd, Some("binding")).await;
    sd["differential"]["element"][0]["binding"]["strength"] = json!("required");
    sd["differential"]["element"][0]["fixedCodeableConcept"]["coding"][0]["code"] = json!("S");
    check(&v, &sd, Some("pattern")).await;
    sd["differential"]["element"] = json!([{"path":"Patient.maritalStatus","max":"0"}]);
    check(&v, &sd, None).await;
}

#[tokio::test]
async fn compare_required_invariants_by_expression_and_severity() {
    let rules = json!([{"path":"Patient.name","constraint":[
        {"key":"name-1","expression":"family.exists()","severity":"error","human":"Family required"}
    ]}]);
    let v = validator(&[profile("Target", rules.clone())]);
    let mut sd = candidate(rules);
    sd["differential"]["element"][0]["constraint"][0]["key"] = json!("local-2");
    check(&v, &sd, None).await;
    sd["differential"]["element"][0]["constraint"][0]["severity"] = json!("warning");
    check(&v, &sd, Some("name-1")).await;
}

fn identifiers(rules: &str, name: &str, system: &str, min: u8) -> Value {
    json!([{"path":"Patient.identifier","id":"Patient.identifier","slicing":{
        "discriminator":[{"type":"value","path":"system"}],"rules":rules}},
        {"path":"Patient.identifier","id":format!("Patient.identifier:{name}"),"sliceName":name,
         "min":min,"max":"1"},
        {"path":"Patient.identifier.system","id":format!("Patient.identifier:{name}.system"),
         "patternUri":system}
    ])
}

#[tokio::test]
async fn discriminate_slices_by_value_instead_of_slice_name() {
    let v = validator(&[profile(
        "Target",
        identifiers("open", "primary", "urn:one", 1),
    )]);
    check(
        &v,
        &candidate(identifiers("open", "renamed", "urn:one", 1)),
        None,
    )
    .await;
    check(
        &v,
        &candidate(identifiers("open", "primary", "urn:two", 1)),
        Some("primary"),
    )
    .await;
    check(
        &v,
        &candidate(identifiers("open", "renamed", "urn:one", 0)),
        Some("primary"),
    )
    .await;
    let v = validator(&[profile(
        "Target",
        identifiers("closed", "primary", "urn:one", 0),
    )]);
    check(
        &v,
        &candidate(identifiers("closed", "other", "urn:two", 1)),
        Some("other"),
    )
    .await;
    check(
        &v,
        &candidate(identifiers("open", "primary", "urn:one", 1)),
        Some("closed"),
    )
    .await;
}

#[tokio::test]
async fn a_slice_cannot_exceed_the_maximum_of_its_parent() {
    let v = validator(&[profile(
        "Target",
        identifiers("open", "primary", "urn:one", 0),
    )]);
    let mut rows = identifiers("open", "local", "urn:one", 0);
    rows[1]["max"] = json!("*");
    check(&v, &candidate(rows.clone()), Some("slice maximum")).await;
    rows[0]["max"] = json!("1");
    check(&v, &candidate(rows), None).await;
}

#[tokio::test]
async fn an_unresolved_or_unrelated_claim_does_not_add_an_error() {
    let v = validator(&[profile("Target", json!([{"path":"Patient.name","min":1}]))]);
    let mut sd = candidate(json!([{"path":"Patient.name","min":0}]));
    sd["extension"] = json!([
        {"url":"https://example.org/StructureDefinition/related","valueCanonical":TARGET},
        {"url":CLAIM,"valueCanonical":"https://example.org/StructureDefinition/Unknown"}
    ]);
    check(&v, &sd, None).await;
}
