//! Explicit derivations describe which direction permits additional answers.
use octofhir_fhirschema::{FhirValidator, FhirVersion, QuestionnaireProvider};
use serde_json::{Value, json};
use std::sync::Arc;

const BASE: &str = "https://example.org/Questionnaire/Parent|2";

struct Forms(Arc<Value>);

#[async_trait::async_trait]
impl QuestionnaireProvider for Forms {
    async fn resolve(&self, canonical: &str) -> Option<Arc<Value>> {
        (canonical == BASE).then(|| self.0.clone())
    }
}

fn validator(items: Value) -> FhirValidator {
    let form = json!({"resourceType":"Questionnaire","url":"https://example.org/Questionnaire/Parent",
        "version":"2","status":"active","item":items});
    FhirValidator::from_embedded(FhirVersion::R5, None)
        .with_questionnaire_provider(Arc::new(Forms(Arc::new(form))))
}

fn derived(mode: &str, items: Value) -> Value {
    json!({"resourceType":"Questionnaire","status":"active","item":items,
    "derivedFrom":[BASE],"_derivedFrom":[{"extension":[{
        "url":"http://hl7.org/fhir/StructureDefinition/questionnaire-derivationType",
        "valueCoding":{"system":"http://hl7.org/fhir/questionnaire-derivationType","code":mode}
    }]}]})
}

async fn issues(v: &FhirValidator, form: &Value) -> Vec<String> {
    let result = v.validate(form, vec!["Questionnaire".into()]).await;
    result
        .errors
        .into_iter()
        .map(|e| {
            assert_eq!(e.error_type, "FS1016", "{e:?}");
            assert_eq!(e.path.first(), Some(&json!("Questionnaire")));
            e.message.unwrap()
        })
        .collect()
}

#[tokio::test]
async fn check_nested_types_and_answer_cardinality_in_the_declared_direction() {
    let parent = json!([{"type":"group","linkId":"g","item":[{"type":"integer","linkId":"a","required":true}]}]);
    let v = validator(parent.clone());
    let narrow = derived("compliesWith", parent.clone());
    assert!(issues(&v, &narrow).await.is_empty());
    let broader = json!([{"type":"group","linkId":"g","item":[{"type":"integer","linkId":"a","repeats":true}]}]);
    assert_eq!(
        issues(&v, &derived("compliesWith", broader.clone()))
            .await
            .len(),
        2
    );
    assert!(
        issues(&v, &derived("extends", broader.clone()))
            .await
            .is_empty()
    );
    let v = validator(broader);
    assert_eq!(issues(&v, &derived("extends", parent)).await.len(), 2);
    assert!(issues(&v, &narrow).await.is_empty());
    let mut change = narrow;
    change["item"][0]["item"][0]["type"] = json!("string");
    let messages = issues(&v, &change).await;
    assert_eq!(messages.len(), 1);
    assert!(messages[0].contains("integer"));
}

#[tokio::test]
async fn optional_items_can_be_added_by_an_extension_and_omitted_by_a_constraint() {
    let a = json!({"type":"string","linkId":"a","required":true});
    let b = json!({"type":"boolean","linkId":"b"});
    let v = validator(json!([a, b]));
    assert!(
        issues(&v, &derived("compliesWith", json!([a])))
            .await
            .is_empty()
    );
    assert_eq!(
        issues(&v, &derived("compliesWith", json!([b]))).await.len(),
        1
    );
    assert_eq!(
        issues(&v, &derived("compliesWith", json!([b, a])))
            .await
            .len(),
        1
    );
    let extra = json!([a,b,{"type":"text","linkId":"c"}]);
    assert_eq!(
        issues(&v, &derived("compliesWith", extra.clone()))
            .await
            .len(),
        1
    );
    assert!(issues(&v, &derived("extends", extra)).await.is_empty());
    assert_eq!(issues(&v, &derived("extends", json!([a]))).await.len(), 1);
}

#[tokio::test]
async fn preserve_code_identity_and_distinguish_extending_choices_from_constraining_them() {
    let a = json!({"valueCoding":{"system":"urn:x","code":"a"}});
    let b = json!({"valueCoding":{"system":"urn:y","code":"a"}});
    let parent = json!([{"type":"coding","linkId":"a","answerOption":[a]}]);
    let v = validator(parent.clone());
    let mut offered = parent;
    offered[0]["answerOption"][0]["valueCoding"]["display"] = json!("New label");
    assert!(
        issues(&v, &derived("compliesWith", offered.clone()))
            .await
            .is_empty()
    );
    offered[0]["answerOption"].as_array_mut().unwrap().push(b);
    assert_eq!(
        issues(&v, &derived("compliesWith", offered.clone()))
            .await
            .len(),
        1
    );
    assert!(
        issues(&v, &derived("extends", offered.clone()))
            .await
            .is_empty()
    );
    offered[0]["answerOption"].as_array_mut().unwrap().remove(0);
    assert_eq!(issues(&v, &derived("extends", offered)).await.len(), 1);
}

#[tokio::test]
async fn only_apply_matching_derivation_codes_on_the_corresponding_primitive() {
    let v = validator(json!([{"type":"integer","linkId":"a"}]));
    let mut q = derived("inspiredBy", json!([{"type":"string","linkId":"a"}]));
    assert!(issues(&v, &q).await.is_empty());
    q["_derivedFrom"][0]["extension"][0]["valueCoding"]["code"] = json!("compliesWith");
    q["derivedFrom"] = json!(["https://example.org/Other", BASE]);
    q["_derivedFrom"].as_array_mut().unwrap().push(Value::Null);
    assert!(issues(&v, &q).await.is_empty());
    q["_derivedFrom"].as_array_mut().unwrap().reverse();
    assert_eq!(issues(&v, &q).await.len(), 1);
    q["_derivedFrom"][1]["extension"][0]["valueCoding"]["system"] = json!("urn:other");
    assert!(issues(&v, &q).await.is_empty());
}
