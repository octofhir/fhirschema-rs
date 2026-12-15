use async_trait::async_trait;
use octofhir_fhirschema::{
    FhirValidator, FhirVersion,
    terminology::{CodeValidationResult, TerminologyError, TerminologyResult, TerminologyService},
};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

const VS: &str = "https://example.org/ValueSet/answers|2";
#[derive(Default)]
struct Service(AtomicUsize);
#[async_trait]
impl TerminologyService for Service {
    async fn validate_code(
        &self,
        url: &str,
        code: &str,
        system: Option<&str>,
    ) -> TerminologyResult<CodeValidationResult> {
        assert_eq!(url, VS);
        assert_eq!(system, Some("urn:example"));
        self.0.fetch_add(1, Ordering::Relaxed);
        match code {
            "a+b&c" => Ok(CodeValidationResult::valid()),
            "bad" => Ok(CodeValidationResult::invalid()),
            "offline" => Err(TerminologyError::NetworkError("sensitive details".into())),
            _ => panic!("unexpected request"),
        }
    }
}
fn response() -> Value {
    json!({"resourceType":"QuestionnaireResponse","status":"completed","questionnaire":"#q",
        "contained":[{"resourceType":"Questionnaire","id":"q","status":"active",
        "item":[{"type":"open-choice","linkId":"q1","answerValueSet":VS,"repeats":true}]}],
        "item":[{"linkId":"q1","answer":[
          {"valueCoding":{"code":"a+b&c","system":"urn:example","display":"private"}},
          {"valueCoding":{"code":"bad","system":"urn:example"}},
          {"valueCoding":{"code":"bad","system":"urn:example"}},
          {"valueCoding":{"code":"offline","system":"urn:example"}},
          {"valueString":"free text"}]}]})
}

#[tokio::test]
async fn explicit_service_deduplicates_codes_and_preserves_answer_locations() {
    let service = Arc::new(Service::default());
    let v = FhirValidator::from_embedded(FhirVersion::R4, None);
    let qr = response();
    let result = v.validate(&qr, vec!["QuestionnaireResponse".into()]).await;
    assert!(result.valid, "{result:?}");
    let v = v.with_questionnaire_terminology(service.clone());
    let result = v.validate(&qr, vec!["QuestionnaireResponse".into()]).await;
    assert_eq!(service.0.load(Ordering::Relaxed), 3);
    assert_eq!(result.errors.len(), 2, "{result:?}");
    for (i, e) in result.errors.iter().enumerate() {
        assert_eq!(e.error_type, "FS1016");
        assert_eq!(e.path[2], json!(format!("answer[{}]", i + 1)));
    }
    assert_eq!(result.warnings.len(), 1);
    assert_eq!(result.warnings[0].error_type, "VS1008");
    assert!(!format!("{result:?}").contains("sensitive details"));
}

#[tokio::test]
async fn local_links_open_constraints_and_versioned_codings_stay_local() {
    let service = Arc::new(Service::default());
    let v = FhirValidator::from_embedded(FhirVersion::R4, None)
        .with_questionnaire_terminology(service.clone());
    for mode in 0..3 {
        let mut qr = response();
        qr["item"][0]["answer"].as_array_mut().unwrap().truncate(4);
        let item = &mut qr["contained"][0]["item"][0];
        match mode {
            0 => item["answerValueSet"] = json!("#local"),
            1 => {
                item["extension"] = json!([{"url":"http://hl7.org/fhir/5.0/StructureDefinition/extension-Questionnaire.item.answerConstraint","valueCode":"optionsOrType"}])
            }
            _ => {
                qr["item"][0]["answer"] =
                    json!([{"valueCoding":{"code":"bad","system":"urn:example","version":"1"}}])
            }
        }
        let result = v.validate(&qr, vec!["QuestionnaireResponse".into()]).await;
        assert!(result.valid, "{result:?}");
        assert_eq!(service.0.load(Ordering::Relaxed), 0);
    }
}

/// Explicit network smoke test. All inputs are synthetic, fixed public codes.
#[cfg(feature = "http-client")]
#[tokio::test]
#[ignore = "sends two synthetic membership checks to a terminology server"]
async fn public_r4_answer_membership() {
    use octofhir_fhir_model::terminology::DefaultTerminologyProvider;
    use octofhir_fhirschema::TerminologyProviderAdapter;
    let endpoint = std::env::var("FHIR_TX_R4").unwrap_or_else(|_| "https://tx.fhir.org/r4".into());
    let provider = DefaultTerminologyProvider::with_server(&endpoint).unwrap();
    let v = FhirValidator::from_embedded(FhirVersion::R4, None).with_questionnaire_terminology(
        Arc::new(TerminologyProviderAdapter::new(Arc::new(provider))),
    );
    let mut qr = response();
    qr["contained"][0]["item"][0]["answerValueSet"] =
        json!("http://hl7.org/fhir/ValueSet/administrative-gender");
    qr["item"][0]["answer"] = json!([
        {"valueCoding":{"code":"male","system":"http://hl7.org/fhir/administrative-gender"}},
        {"valueCoding":{"code":"example-invalid","system":"http://hl7.org/fhir/administrative-gender"}}
    ]);
    let result = v.validate(&qr, vec!["QuestionnaireResponse".into()]).await;
    assert!(result.warnings.is_empty(), "{:?}", result.warnings);
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert_eq!(result.errors[0].error_type, "FS1016");
    assert_eq!(result.errors[0].path[2], json!("answer[1]"));
}
