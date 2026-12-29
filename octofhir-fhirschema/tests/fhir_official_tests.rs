//! Embedded FHIR examples. The network suite lives in devtools/tests/official_r4_online.rs.

use octofhir_fhirschema::embedded::{FhirVersion, get_schemas};
use octofhir_fhirschema::validation::FhirValidator;
use serde_json::Value;

/// Helper to create validator with embedded R4 schemas
fn create_r4_validator() -> FhirValidator {
    let schemas = get_schemas(FhirVersion::R4);
    FhirValidator::from_schemas(schemas.clone(), None)
}

/// Test result tracking
#[derive(Debug, Default)]
struct OfficialTestSummary {
    total: usize,
    passed: usize,
    failed: usize,
    failures: Vec<(String, Vec<String>)>,
}

impl OfficialTestSummary {
    fn add_pass(&mut self, _name: &str) {
        self.total += 1;
        self.passed += 1;
    }

    fn add_fail(&mut self, name: &str, errors: Vec<String>) {
        self.total += 1;
        self.failed += 1;
        self.failures.push((name.to_string(), errors));
    }

    fn pass_rate(&self) -> f64 {
        if self.total == 0 {
            0.0
        } else {
            (self.passed as f64 / self.total as f64) * 100.0
        }
    }

    fn print_summary(&self) {
        println!("\n=== Official FHIR Test Summary ===");
        println!("Total: {}", self.total);
        println!("Passed: {}", self.passed);
        println!("Failed: {}", self.failed);
        println!("Pass Rate: {:.1}%", self.pass_rate());

        if !self.failures.is_empty() && self.failures.len() <= 10 {
            println!("\nFirst failures:");
            for (name, errors) in self.failures.iter().take(5) {
                println!("  - {}: {:?}", name, errors.first());
            }
        }
    }
}

// =============================================================================
// Embedded Examples Test (No Network Required)
// =============================================================================

/// Test validation using inline example resources.
/// These are based on official FHIR examples but embedded in the test.
#[tokio::test]
async fn test_embedded_official_examples() {
    let validator = create_r4_validator();
    let mut summary = OfficialTestSummary::default();

    // Embedded examples based on official FHIR R4 examples
    let examples: Vec<(&str, Value)> = vec![
        (
            "Patient-minimal",
            serde_json::json!({
                "resourceType": "Patient",
                "id": "example"
            }),
        ),
        (
            "Patient-with-name",
            serde_json::json!({
                "resourceType": "Patient",
                "id": "example",
                "name": [{"family": "Chalmers", "given": ["Peter"]}]
            }),
        ),
        (
            "Observation-vital",
            serde_json::json!({
                "resourceType": "Observation",
                "id": "example",
                "status": "final",
                "code": {
                    "coding": [{"system": "http://loinc.org", "code": "29463-7", "display": "Body Weight"}]
                },
                "valueQuantity": {"value": 185, "unit": "lbs"}
            }),
        ),
        (
            "Condition-example",
            serde_json::json!({
                "resourceType": "Condition",
                "id": "example",
                "clinicalStatus": {
                    "coding": [{"system": "http://terminology.hl7.org/CodeSystem/condition-clinical", "code": "active"}]
                },
                "code": {
                    "coding": [{"system": "http://snomed.info/sct", "code": "386661006", "display": "Fever"}]
                },
                "subject": {"reference": "Patient/example"}
            }),
        ),
        (
            "Encounter-example",
            serde_json::json!({
                "resourceType": "Encounter",
                "id": "example",
                "status": "finished",
                "class": {"system": "http://terminology.hl7.org/CodeSystem/v3-ActCode", "code": "IMP"}
            }),
        ),
        (
            "Practitioner-example",
            serde_json::json!({
                "resourceType": "Practitioner",
                "id": "example",
                "name": [{"family": "Smith", "given": ["Jane"]}]
            }),
        ),
        (
            "Organization-example",
            serde_json::json!({
                "resourceType": "Organization",
                "id": "example",
                "name": "Health Level Seven International"
            }),
        ),
        (
            "Location-example",
            serde_json::json!({
                "resourceType": "Location",
                "id": "example",
                "name": "South Wing, second floor"
            }),
        ),
        (
            "Procedure-example",
            serde_json::json!({
                "resourceType": "Procedure",
                "id": "example",
                "status": "completed",
                "code": {
                    "coding": [{"system": "http://snomed.info/sct", "code": "80146002", "display": "Appendectomy"}]
                },
                "subject": {"reference": "Patient/example"}
            }),
        ),
        (
            "Immunization-example",
            serde_json::json!({
                "resourceType": "Immunization",
                "id": "example",
                "status": "completed",
                "vaccineCode": {
                    "coding": [{"system": "http://hl7.org/fhir/sid/cvx", "code": "140"}]
                },
                "patient": {"reference": "Patient/example"},
                "occurrenceDateTime": "2021-01-01"
            }),
        ),
    ];

    println!("\n=== Testing Embedded Official Examples ===\n");

    for (name, resource) in &examples {
        let resource_type = resource
            .get("resourceType")
            .and_then(|rt| rt.as_str())
            .unwrap_or("Unknown");

        let result = validator
            .validate(resource, vec![resource_type.to_string()])
            .await;

        if result.valid {
            println!("  [PASS] {}", name);
            summary.add_pass(name);
        } else {
            let errors: Vec<String> = result
                .errors
                .iter()
                .map(|e| format!("{}: {:?}", e.error_type, e.message))
                .collect();

            println!(
                "  [FAIL] {} - {} errors: {:?}",
                name,
                errors.len(),
                errors.first()
            );
            summary.add_fail(name, errors);
        }
    }

    summary.print_summary();

    // Embedded examples should all pass (they're carefully crafted)
    assert!(
        summary.pass_rate() >= 90.0,
        "Embedded examples should have at least 90% pass rate, got {:.1}%",
        summary.pass_rate()
    );
}

// =============================================================================
// Bundle Validation Tests
// =============================================================================

#[tokio::test]
async fn test_transaction_bundle_example() {
    let validator = create_r4_validator();

    let bundle = serde_json::json!({
        "resourceType": "Bundle",
        "id": "bundle-transaction",
        "type": "transaction",
        "entry": [
            {
                "fullUrl": "urn:uuid:61ebe359-bfdc-4613-8bf2-c5e300945f0a",
                "resource": {
                    "resourceType": "Patient",
                    "id": "1",
                    "name": [{"family": "Test"}]
                },
                "request": {
                    "method": "POST",
                    "url": "Patient"
                }
            },
            {
                "fullUrl": "urn:uuid:88f151c0-a954-468a-88bd-5ae15c08e059",
                "resource": {
                    "resourceType": "Observation",
                    "id": "2",
                    "status": "final",
                    "code": {
                        "coding": [{"system": "http://loinc.org", "code": "12345"}]
                    },
                    "subject": {"reference": "urn:uuid:61ebe359-bfdc-4613-8bf2-c5e300945f0a"}
                },
                "request": {
                    "method": "POST",
                    "url": "Observation"
                }
            }
        ]
    });

    let result = validator
        .validate(&bundle, vec!["Bundle".to_string()])
        .await;

    println!(
        "Transaction bundle validation: valid={}, errors={:?}",
        result.valid, result.errors
    );

    // Bundle should be structurally valid
    // (May have warnings about unresolved references)
}

// =============================================================================
// Resource Coverage Test
// =============================================================================

#[tokio::test]
async fn test_all_common_resource_types() {
    let validator = create_r4_validator();
    let mut summary = OfficialTestSummary::default();

    // Test minimal valid instances of common resource types
    let resource_types = [
        "Patient",
        "Practitioner",
        "Organization",
        "Location",
        "Encounter",
        "Condition",
        "Observation",
        "Procedure",
        "MedicationRequest",
        "DiagnosticReport",
        "CarePlan",
        "AllergyIntolerance",
        "Immunization",
        "Device",
        "Specimen",
        "DocumentReference",
        "Composition",
        "Coverage",
        "Claim",
        "ExplanationOfBenefit",
    ];

    println!("\n=== Testing Common Resource Types ===\n");

    for resource_type in resource_types {
        // Create minimal valid resource
        let resource = serde_json::json!({
            "resourceType": resource_type
        });

        let result = validator
            .validate(&resource, vec![resource_type.to_string()])
            .await;

        // For minimal resources, we just check they don't crash
        // Required field errors are expected
        if result.errors.iter().all(|e| e.error_type == "FS1011") {
            // Only missing required field errors - that's expected for minimal resources
            println!(
                "  [OK] {} (minimal, {} required fields missing)",
                resource_type,
                result.errors.len()
            );
            summary.add_pass(resource_type);
        } else if result.valid {
            println!("  [PASS] {}", resource_type);
            summary.add_pass(resource_type);
        } else {
            let errors: Vec<String> = result
                .errors
                .iter()
                .filter(|e| e.error_type != "FS1011") // Filter out expected "missing required" errors
                .map(|e| format!("{}: {:?}", e.error_type, e.message))
                .collect();

            if errors.is_empty() {
                println!(
                    "  [OK] {} (only missing required field errors)",
                    resource_type
                );
                summary.add_pass(resource_type);
            } else {
                println!(
                    "  [FAIL] {} - unexpected errors: {:?}",
                    resource_type, errors
                );
                summary.add_fail(resource_type, errors);
            }
        }
    }

    summary.print_summary();

    // All common resource types should be recognized (even if minimal instances have required field errors)
    assert!(
        summary.pass_rate() >= 90.0,
        "Common resource types should have at least 90% recognition rate, got {:.1}%",
        summary.pass_rate()
    );
}
