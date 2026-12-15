use octofhir_fhirschema::{FhirValidator, FhirVersion};
use serde_json::{Value, json};

const URL: &str = "https://test.org/Measure/summary";
fn measure(version: &str) -> Value {
    json!({"resourceType":"Measure","url":URL,"version":version,
        "scoring":{"coding":[{"system":"http://terminology.hl7.org/CodeSystem/measure-scoring","code":"cohort"}]},
        "group":[{"linkId":"a"},{"linkId":"b","scoring":{"coding":[{"system":"http://terminology.hl7.org/CodeSystem/measure-scoring","code":"ratio"}]}}]})
}
fn report() -> Value {
    json!({"resourceType":"MeasureReport","measure":URL,"status":"pending","type":"summary",
        "period":{"start":"2026-01-01"},"group":[{"linkId":"b"},{"linkId":"a"}]})
}
async fn check(v: &FhirValidator, r: &Value, expected: bool) {
    let result = v.validate(r, vec!["MeasureReport".into()]).await;
    assert_eq!(result.valid, expected, "{result:?}");
    if !expected {
        assert_eq!(result.errors.len(), 1, "{result:?}");
        assert_eq!(
            result.errors[0].path,
            vec![json!("MeasureReport"), json!("group[1]")]
        );
    }
}
#[tokio::test]
async fn summary_score_respects_group_overrides_and_version_pins() {
    let v = FhirValidator::from_embedded(FhirVersion::R5, None);
    let mut r = report();
    check(&v, &r, true).await;
    let v = v.with_measure(measure("1"));
    check(&v, &r, false).await;
    let v = v.with_measure(measure("2"));
    check(&v, &r, true).await;
    r["measure"] = json!(format!("{URL}|3"));
    check(&v, &r, true).await;
    r["measure"] = json!(format!("{URL}|1"));
    r["status"] = json!("complete");
    check(&v, &r, false).await;
    r["group"][1]["measureScoreQuantity"] = json!({"value":0});
    check(&v, &r, true).await;
}

#[tokio::test]
async fn r4_summary_matches_codings_and_preserves_zero() {
    let mut m = measure("1");
    let code = json!({"coding":[{"system":"https://test.org/groups","code":"a"}]});
    m["group"] = json!([{"code":code}]);
    let v = FhirValidator::from_embedded(FhirVersion::R4, None).with_measure(m);
    let mut r = report();
    r["group"] =
        json!([{"code":{"coding":[{"system":"https://test.org/other","code":"a"}]}},{"code":code}]);
    check(&v, &r, false).await;
    r["group"][1]["measureScore"] = json!({"value":0});
    check(&v, &r, true).await;
}
