//! A primitive with only its `_name` sibling (extensions, no value) is present: FHIR JSON,
//! "Representations of primitive values".

use std::collections::HashMap;

use octofhir_fhirschema::embedded::{FhirVersion, get_schemas};
use octofhir_fhirschema::validation::FhirValidator;
use serde_json::json;

#[tokio::test]
async fn a_required_choice_with_only_extensions_is_present() {
    let schemas: HashMap<_, _> = get_schemas(FhirVersion::R4)
        .iter()
        .map(|(name, schema)| (name.clone(), schema.clone()))
        .collect();
    let validator = FhirValidator::from_schemas(schemas, None);
    let immunization = json!({
        "resourceType": "Immunization",
        "status": "completed",
        "vaccineCode": { "coding": [{ "system": "http://hl7.org/fhir/sid/cvx", "code": "140" }] },
        "patient": { "reference": "Patient/1" },
        "_occurrenceDateTime": { "extension": [{
            "url": "http://hl7.org/fhir/StructureDefinition/data-absent-reason",
            "valueCode": "unknown"
        }] }
    });
    let result = validator
        .validate(&immunization, vec!["Immunization".to_owned()])
        .await;
    let missing: Vec<_> = result
        .errors
        .iter()
        .filter(|e| {
            e.message
                .as_deref()
                .is_some_and(|m| m.contains("occurrence"))
        })
        .collect();
    assert!(missing.is_empty(), "{missing:#?}");
    // Without it, occurrence is missing.
    let mut without = immunization.clone();
    without
        .as_object_mut()
        .unwrap()
        .remove("_occurrenceDateTime");
    let result = validator
        .validate(&without, vec!["Immunization".to_owned()])
        .await;
    assert!(
        result
            .errors
            .iter()
            .any(|e| e.message.as_deref() == Some("Required element 'occurrence' is missing"))
    );
}

#[tokio::test]
async fn a_reference_with_only_an_extension_is_present() {
    let schemas: HashMap<_, _> = get_schemas(FhirVersion::R4)
        .iter()
        .map(|(name, schema)| (name.clone(), schema.clone()))
        .collect();
    let validator = FhirValidator::from_schemas(schemas, None);
    let observation = |performer: serde_json::Value| {
        json!({
            "resourceType": "Observation",
            "status": "final",
            "code": { "text": "x" },
            "performer": [performer]
        })
    };
    let reference_errors = |result: &octofhir_fhirschema::types::ValidationResult| {
        result
            .errors
            .iter()
            .filter(|e| {
                e.message
                    .as_deref()
                    .is_some_and(|m| m.contains("Reference must have"))
            })
            .count()
    };
    let absent = observation(json!({ "extension": [{
        "url": "http://hl7.org/fhir/StructureDefinition/data-absent-reason",
        "valueCode": "unknown"
    }] }));
    let result = validator
        .validate(&absent, vec!["Observation".to_owned()])
        .await;
    assert_eq!(reference_errors(&result), 0, "{:#?}", result.errors);
    // With nothing at all, it is still an empty reference.
    let result = validator
        .validate(&observation(json!({})), vec!["Observation".to_owned()])
        .await;
    assert_eq!(reference_errors(&result), 1, "{:#?}", result.errors);
}

// Mirrors the R4 patient-id-extensions and patient-meta-profile-no-value cases.
#[tokio::test]
async fn only_resource_ids_prohibit_primitive_extensions() {
    let validator = FhirValidator::from_embedded(FhirVersion::R4, None);
    let metadata = json!({"extension": [{
        "url": "http://hl7.org/fhir/StructureDefinition/data-absent-reason",
        "valueCode": "masked"
    }]});
    for patient in [
        json!({"resourceType":"Patient", "id":"pat-good", "_id":metadata}),
        json!({"resourceType":"Patient", "_id":metadata}),
    ] {
        let result = validator.validate(&patient, vec!["Patient".into()]).await;
        assert!(!result.valid, "{result:?}");
        assert!(
            result
                .errors
                .iter()
                .any(|e| { e.error_type == "FS1014" && e.path == [json!("Patient"), json!("id")] }),
            "{result:?}"
        );
    }

    // Element.id on a datatype differs from the logical id on the resource.
    // An element id alone in the resource's metadata is not an extension either.
    let allowed = json!({
        "resourceType":"Patient",
        "id":"p1", "_id":{"id":"sub"},
        "name":[{"id":"n1", "_id":metadata, "family":"Doe"}],
        "_active":metadata,
        "meta":{
            "profile":["http://hl7.org/fhir/StructureDefinition/Patient", null],
            "_profile":[null, metadata],
            "versionId":"42", "_versionId":metadata
        }
    });
    let result = validator.validate(&allowed, vec!["Patient".into()]).await;
    assert!(result.valid, "{result:?}");
}

#[tokio::test]
async fn contained_resource_id_extension_reports_the_nested_logical_id() {
    let validator = FhirValidator::from_embedded(FhirVersion::R4, None);
    let patient = json!({
        "resourceType": "Patient",
        "contained": [{
            "resourceType": "Organization", "id": "org1", "name":"Test",
            "_id": {"extension": [{
                "url":"http://hl7.org/fhir/StructureDefinition/data-absent-reason",
                "valueCode":"masked"
            }]}
        }],
        "managingOrganization": {"reference":"#org1"}
    });
    let result = validator.validate(&patient, vec!["Patient".into()]).await;
    assert!(!result.valid, "{result:?}");
    assert_eq!(result.errors.len(), 1, "{result:?}");
    assert_eq!(
        result.errors[0].path,
        [json!("Patient"), json!("contained[0]"), json!("id")]
    );
}

#[tokio::test]
async fn nested_array_errors_keep_independent_paths_after_primitive_fill() {
    let validator = FhirValidator::from_embedded(FhirVersion::R4, None);
    let patient = json!({
        "resourceType": "Patient",
        "name": [
            {
                "given": [null, "Ada", null, false],
                "_given": [{"extension": [{
                    "url": "http://hl7.org/fhir/StructureDefinition/data-absent-reason",
                    "valueCode": "masked"
                }]}],
                "suffix": [5]
            },
            {"given": ["Bob"], "family": 42},
            {"given": [], "suffix": ["Jr."]}
        ],
        "telecom": [{"value": false}]
    });
    let result = validator.validate(&patient, vec!["Patient".into()]).await;
    let mut paths: Vec<_> = result
        .errors
        .iter()
        .map(|e| {
            e.path
                .iter()
                .map(|segment| segment.as_str().unwrap())
                .collect::<Vec<_>>()
                .join(".")
        })
        .collect();
    paths.sort();
    assert_eq!(
        paths,
        [
            "Patient.name[0].given[2]",
            "Patient.name[0].given[3]",
            "Patient.name[0].suffix[0]",
            "Patient.name[1].family",
            "Patient.name[2].given",
            "Patient.telecom[0].value",
        ],
        "{:?}",
        result.errors
    );
}
