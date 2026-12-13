//! FHIR R4 §4.1.5.1: at least one coding per CodeableConcept, for every repetition.
use async_trait::async_trait;
use octofhir_fhirschema::{
    CodeValidationResult, FhirValidator, FhirVersion, TerminologyError, TerminologyResult,
    TerminologyService, get_schemas,
};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const STATUS: &str = "http://hl7.org/fhir/ValueSet/condition-clinical|4.0.1";
const SYSTEM: &str = "http://terminology.hl7.org/CodeSystem/condition-clinical";

#[derive(Default)]
struct Local(AtomicUsize);

#[async_trait]
impl TerminologyService for Local {
    async fn validate_code(
        &self,
        value_set_url: &str,
        code: &str,
        system: Option<&str>,
    ) -> TerminologyResult<CodeValidationResult> {
        self.0.fetch_add(1, Ordering::Relaxed);
        match code {
            "active" if value_set_url == STATUS && system == Some(SYSTEM) => {
                Ok(CodeValidationResult::valid())
            }
            "unknown" => Err(TerminologyError::ValueSetNotFound {
                url: value_set_url.to_string(),
            }),
            "rejected" => Err(TerminologyError::CodeNotInValueSet {
                code: code.into(),
                system: system.map(str::to_owned),
                value_set: value_set_url.into(),
            }),
            "offline" => Err(TerminologyError::NetworkError("private details".into())),
            _ => Ok(CodeValidationResult::invalid()),
        }
    }
}

fn validator() -> (FhirValidator, Arc<Local>) {
    let mut schemas = get_schemas(FhirVersion::R4).clone();
    let binding = json!({"strength":"required", "valueSet":STATUS});
    schemas.insert(
        "Trace".into(),
        serde_json::from_value(json!({
            "url": "http://example.org/StructureDefinition/Trace",
            "name": "Trace", "type": "Trace", "kind": "resource", "class": "resource",
            "elements": {
                "statuses": {"type":"CodeableConcept", "array":true, "binding":binding},
                "single": {"type":"Coding", "binding":binding},
                "status": {"type":"code", "binding":binding}
            }
        }))
        .unwrap(),
    );
    let local = Arc::new(Local::default());
    (
        FhirValidator::from_schemas(schemas, None).with_terminology_service(local.clone()),
        local,
    )
}

fn condition(status: Value) -> Value {
    json!({
        "resourceType": "Condition",
        "clinicalStatus": status,
        "subject": {"reference":"Patient/1"}
    })
}

#[tokio::test]
async fn any_member_satisfies_a_required_concept_and_ends_lookup() {
    let (validator, calls) = validator();
    let member = json!({"system":SYSTEM, "code":"active"});
    let extra = json!({"system":"http://hl7.org/fhir/publication-status", "code":"active"});
    for (codings, lookups) in [
        (json!([member, extra]), 1),
        (json!([member, extra, {"code":"offline"}]), 1),
        (json!([extra, member]), 2),
        (json!([{"code":"unknown"}, member]), 2),
        (json!([{"display":"no code"}, member]), 1),
    ] {
        let result = validator
            .validate(
                &condition(json!({"coding":codings})),
                vec!["Condition".into()],
            )
            .await;
        assert!(result.valid && result.warnings.is_empty(), "{result:?}");
        assert_eq!(calls.0.swap(0, Ordering::Relaxed), lookups);
    }
}

#[tokio::test]
async fn a_required_concept_needs_a_code_even_with_text_or_display() {
    let (validator, calls) = validator();
    for status in [
        json!({"text":"active"}),
        json!({"coding":[{"display":"active"}]}),
    ] {
        let result = validator
            .validate(&condition(status), vec!["Condition".into()])
            .await;
        assert!(!result.valid, "{result:?}");
        let issue = result
            .errors
            .iter()
            .find(|e| e.error_type == "FS1012")
            .unwrap();
        assert_eq!(issue.path, [json!("Condition"), json!("clinicalStatus")]);
        assert_eq!(issue.expected, Some(json!(STATUS)));
    }
    assert_eq!(calls.0.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn a_matching_code_in_a_different_system_does_not_satisfy_the_binding() {
    let (validator, _) = validator();
    let status =
        json!({"coding":[{"system":"http://hl7.org/fhir/publication-status", "code":"active"}]});
    let result = validator
        .validate(&condition(status), vec!["Condition".into()])
        .await;
    assert!(!result.valid);
    assert_eq!(result.errors.len(), 1);
    assert_eq!(result.errors[0].error_type, "FS1012");
    assert_eq!(
        result.errors[0].path,
        [json!("Condition"), json!("clinicalStatus")]
    );
}

#[tokio::test]
async fn repeated_concepts_require_a_member_in_each_and_report_one_issue_per_failure() {
    let (validator, _) = validator();
    let result = validator
        .validate(
            &json!({
                "resourceType": "Trace",
                "statuses": [
                    {"coding":[{"system": SYSTEM, "code":"active"}]},
                    {"coding":[{"code":"bad"}, {"code":"rejected"}]},
                    {"coding":[{"code":"bad"}, {"code":"unknown"}]},
                ]
            }),
            vec!["Trace".into()],
        )
        .await;
    assert!(!result.valid);
    assert_eq!(result.errors.len(), 1, "{result:?}");
    assert_eq!(
        result.errors[0].path,
        [json!("Trace"), json!("statuses[1]")]
    );
    assert_eq!(result.errors[0].error_type, "FS1012");
    assert_eq!(result.warnings.len(), 1);
    assert_eq!(result.warnings[0].error_type, "VS1001");
    assert_eq!(
        result.warnings[0].path,
        [json!("Trace"), json!("statuses[2]"), json!("coding[1]")]
    );
}

#[tokio::test]
async fn unavailable_terminology_is_visible_without_rejecting_an_unchecked_value() {
    let (validator, _) = validator();
    for (key, value) in [
        ("status", json!("offline")),
        ("single", json!({"code":"offline"})),
        (
            "statuses",
            json!([{"coding":[{"code":"offline"},{"code":"bad"}]}]),
        ),
    ] {
        let result = validator
            .validate(
                &json!({"resourceType":"Trace", (key):value}),
                vec!["Trace".into()],
            )
            .await;
        assert!(result.valid && result.errors.is_empty(), "{result:?}");
        assert_eq!(result.warnings.len(), 1);
        let warning = &result.warnings[0];
        assert_eq!(warning.error_type, "VS1008");
        assert_eq!(warning.constraint_severity.as_deref(), Some("warning"));
        assert_eq!(warning.expected, Some(json!(STATUS)));
        assert!(!warning.to_string().contains("private details"));
    }
}

#[tokio::test]
async fn extensible_concepts_are_unchanged_and_standalone_coding_is_checked() {
    let (validator, calls) = validator();
    let patient = json!({"resourceType":"Patient", "maritalStatus":{"text":"other"}});
    assert!(
        validator
            .validate(&patient, vec!["Patient".into()])
            .await
            .valid
    );
    assert_eq!(calls.0.load(Ordering::Relaxed), 0);
    let trace = json!({"resourceType":"Trace", "single":{"code":"bad"}});
    let result = validator.validate(&trace, vec!["Trace".into()]).await;
    assert!(!result.valid);
    assert_eq!(result.errors[0].got, Some(json!("bad")));
    assert_eq!(result.errors[0].path, [json!("Trace"), json!("single")]);
}

#[tokio::test]
async fn codeable_reference_binds_only_its_concept() {
    const SERVICES: &str = "https://example.org/ValueSet/services";
    for version in [FhirVersion::R5, FhirVersion::R6] {
        let mut schemas = get_schemas(version).clone();
        let profile = octofhir_fhirschema::translate(serde_json::from_value(json!({
            "resourceType":"StructureDefinition", "type":"ServiceRequest", "kind":"resource",
            "url":"https://example.org/BoundService", "name":"BoundService", "status":"active",
            "baseDefinition":"http://hl7.org/fhir/StructureDefinition/ServiceRequest",
            "derivation":"constraint", "differential":{"element":[
                {"path":"ServiceRequest.code","binding":{"strength":"required","valueSet":SERVICES}}
            ]}
        })).unwrap(),None).unwrap();
        let url = profile.url.clone();
        schemas.insert(url.clone(), profile);
        let mut tx = octofhir_fhirschema::InMemoryTerminologyService::new();
        tx.add_code(SERVICES, "allowed", None, None);
        let validator =
            FhirValidator::from_schemas(schemas, None).with_terminology_service(Arc::new(tx));
        let reference = json!({"reference":"ActivityDefinition/1"});
        for (code, valid) in [
            (json!({"reference":reference}), true),
            (
                json!({"concept":{"coding":[{"code":"other"},{"code":"allowed"}]}}),
                true,
            ),
            (
                json!({"concept":{"coding":[{"code":"other"}]},"reference":reference}),
                false,
            ),
            (json!({"concept":{"text":"allowed"}}), false),
        ] {
            let request = json!({"resourceType":"ServiceRequest","intent":"order","status":"active",
                "subject":{"reference":"Patient/1"},"code":code});
            let result = validator.validate(&request, vec![url.clone()]).await;
            assert_eq!(result.valid, valid, "{version:?}: {code} {result:?}");
            assert!(
                !result
                    .warnings
                    .iter()
                    .any(|w| w.expected == Some(json!(SERVICES)))
            );
            if !valid {
                assert_eq!(result.errors.len(), 1);
                let issue = &result.errors[0];
                assert_eq!(issue.error_type, "FS1012");
                assert_eq!(
                    issue.path,
                    [json!("ServiceRequest"), json!("code"), json!("concept")]
                );
                assert_eq!(issue.expected, Some(json!(SERVICES)));
            }
        }
    }
}

#[tokio::test]
async fn an_unavailable_r6_annunciator_value_set_warns_on_the_nested_coding() {
    let validator = FhirValidator::from_embedded(FhirVersion::R6, None).with_terminology_service(
        Arc::new(octofhir_fhirschema::InMemoryTerminologyService::new()),
    );
    let alert = json!({
        "resourceType":"DeviceAlert", "status":"active", "code":{"text":"Example"},
        "subject":{"reference":"Patient/1"}, "occurrence":{"start":"2026-01-01"},
        "signal":[{"activationState":{"text":"Example"},
            "annunciator":{"concept":{"coding":[{"code":"example"}]}}}]
    });
    let result = validator.validate(&alert, vec!["DeviceAlert".into()]).await;
    assert!(result.valid, "{result:?}");
    let value_set = "http://terminology.hl7.org/ValueSet/devicealert-annunciation|1.0.0";
    let warning = result
        .warnings
        .iter()
        .find(|w| w.expected == Some(json!(value_set)))
        .unwrap_or_else(|| panic!("{result:?}"));
    assert_eq!(warning.error_type, "VS1001");
    assert_eq!(
        json!(warning.path),
        json!([
            "DeviceAlert",
            "signal[0]",
            "annunciator",
            "concept",
            "coding[0]"
        ])
    );
}
