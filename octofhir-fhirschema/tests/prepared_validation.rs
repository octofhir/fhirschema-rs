use async_trait::async_trait;
use futures::{StreamExt, pin_mut, stream};
use octofhir_fhirschema::{
    FhirSchema, FhirValidator, FhirVersion, SchemaProvider, get_schemas, translate,
};
use serde_json::json;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

const PROFILE: &str = "https://example.org/StructureDefinition/LocalPatient";

fn local_guide(version: &str, minimum: u32) -> FhirValidator {
    let profile = translate(
        serde_json::from_value(json!({
            "resourceType": "StructureDefinition",
            "url": PROFILE, "version": version,
            "name": "LocalPatient", "status": "active", "kind": "resource",
            "type": "Patient", "abstract": false, "derivation": "constraint",
            "baseDefinition": "http://hl7.org/fhir/StructureDefinition/Patient",
            "differential": {"element": [
                {"id": "Patient", "path": "Patient"},
                {"id": "Patient.active", "path": "Patient.active", "min": minimum}
            ]}
        }))
        .unwrap(),
        None,
    )
    .unwrap();
    let mut schemas = get_schemas(FhirVersion::R4).clone();
    schemas.insert(PROFILE.to_owned(), profile);
    FhirValidator::from_schemas(schemas, None)
}

#[tokio::test]
async fn same_canonical_in_two_guide_versions_keeps_separate_rules() {
    let old = local_guide("1.0.0", 0);
    let new = local_guide("2.0.0", 1);
    let old_plan = old.prepare_validation(vec![PROFILE.into()]).await.unwrap();
    let new_plan = new.prepare_validation(vec![PROFILE.into()]).await.unwrap();
    let patient = Arc::new(json!({"resourceType":"Patient"}));
    let (before, after) = futures::join!(
        old_plan.validate_shared(&patient),
        new_plan.validate_shared(&patient)
    );
    assert!(before.valid);
    assert!(!after.valid);
    assert!(after.errors.iter().any(|e| {
        e.message
            .as_deref()
            .is_some_and(|text| text.contains("active"))
    }));
    assert!(old_plan.validate_shared(&patient).await.valid);
}

#[tokio::test]
async fn stream_preserves_single_call_diagnostics_order_and_duplicate_roots() {
    let validator = local_guide("2.0.0", 1);
    let names = vec!["Patient".to_owned(), PROFILE.to_owned(), PROFILE.to_owned()];
    let plan = validator.prepare_validation(names.clone()).await.unwrap();
    let input = [
        json!({"resourceType":"Patient", "active":false}),
        json!({"resourceType":"Patient"}),
        json!({"resourceType":"Patient", "active":"no"}),
        json!({"resourceType":"Patient", "active":true}),
    ]
    .map(Arc::new);
    let results = plan
        .validate_stream(stream::iter(input.iter().cloned()))
        .collect::<Vec<_>>()
        .await;
    assert_eq!(
        results.iter().map(|r| r.valid).collect::<Vec<_>>(),
        [true, false, false, true]
    );
    assert_eq!(results[1].errors.len(), 2);
    for (patient, result) in input.iter().zip(results) {
        let expected = validator.validate_shared(patient, names.clone()).await;
        assert_eq!(json!(result), json!(expected));
        assert_eq!(json!(plan.validate(patient).await), json!(expected));
    }
}

#[tokio::test]
async fn preparation_rejects_missing_roots_without_changing_single_resource_warnings() {
    let validator = FhirValidator::from_embedded(FhirVersion::R4, None);
    assert!(validator.prepare_validation(vec![]).await.is_err());
    let names = vec!["Patient".to_owned(), PROFILE.to_owned()];
    let err = validator
        .prepare_validation(names.clone())
        .await
        .err()
        .unwrap();
    assert_eq!(err.schema_name.as_deref(), Some(PROFILE));
    let single = validator
        .validate(&json!({"resourceType":"Patient"}), names)
        .await;
    assert!(single.valid);
    assert_eq!(single.warnings.len(), 1);
}

struct CountingProvider(AtomicUsize);

#[async_trait]
impl SchemaProvider for CountingProvider {
    async fn get_schema(&self, name: &str) -> Option<Arc<FhirSchema>> {
        if name != PROFILE {
            return None;
        }
        self.0.fetch_add(1, Ordering::Relaxed);
        Some(Arc::new(FhirSchema {
            url: PROFILE.into(),
            name: "LocalPatient".into(),
            type_name: "Patient".into(),
            kind: "resource".into(),
            ..Default::default()
        }))
    }
}

#[tokio::test]
async fn roots_stay_pinned_and_cancelling_a_stream_stops_pulling_input() {
    let provider = Arc::new(CountingProvider(AtomicUsize::new(0)));
    let validator = FhirValidator::new(provider.clone());
    let plan = validator
        .prepare_validation(vec![PROFILE.to_owned()])
        .await
        .unwrap();
    assert_eq!(provider.0.load(Ordering::Relaxed), 1);
    validator.invalidate_caches();
    let pulls = AtomicUsize::new(0);
    let inputs = stream::iter((0..100).map(|_| {
        pulls.fetch_add(1, Ordering::Relaxed);
        json!({"resourceType":"Patient"})
    }));
    {
        let output = plan.validate_stream(inputs);
        pin_mut!(output);
        assert_eq!(pulls.load(Ordering::Relaxed), 0);
        assert!(output.next().await.unwrap().valid);
        assert_eq!(pulls.load(Ordering::Relaxed), 1);
        assert!(output.next().await.unwrap().valid);
    }
    assert_eq!(pulls.load(Ordering::Relaxed), 2);
    assert_eq!(provider.0.load(Ordering::Relaxed), 1);
    assert_eq!(
        plan.validate_stream(stream::empty::<serde_json::Value>())
            .count()
            .await,
        0
    );
    let _fresh = validator
        .prepare_validation(vec![PROFILE.to_owned()])
        .await
        .unwrap();
    assert_eq!(provider.0.load(Ordering::Relaxed), 2);
}
