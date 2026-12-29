//! Run with cargo test -p octofhir-fhirschema-devtools --test official_r4_online -- --ignored

use octofhir_fhirschema::embedded::{FhirVersion, get_schemas};
use octofhir_fhirschema::validation::FhirValidator;
use serde_json::Value;
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

/// Helper to create validator with embedded R4 schemas
fn create_r4_validator() -> FhirValidator {
    let schemas = get_schemas(FhirVersion::R4);
    FhirValidator::from_schemas(schemas.clone(), None)
}

/// Download a file from URL with caching
async fn fetch_with_cache(url: &str, cache_name: &str) -> Result<String, String> {
    let cache_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../octofhir-fhirschema/tests")
        .join("fixtures")
        .join("official_fhir_cache");

    fs::create_dir_all(&cache_dir).map_err(|e| e.to_string())?;

    let cache_path = cache_dir.join(cache_name);

    // Check if cache exists and is recent (within 7 days)
    if let Ok(metadata) = fs::metadata(&cache_path)
        && let Ok(modified) = metadata.modified()
        && modified.elapsed().unwrap_or(Duration::MAX) < Duration::from_secs(7 * 24 * 60 * 60)
        && let Ok(content) = fs::read_to_string(&cache_path)
    {
        return Ok(content);
    }

    // Fetch from URL
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| e.to_string())?;

    let response = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("Failed to fetch {}: {}", url, e))?;

    if !response.status().is_success() {
        return Err(format!("HTTP {} for {}", response.status(), url));
    }

    let content = response
        .text()
        .await
        .map_err(|e| format!("Failed to read response: {}", e))?;

    // Cache the result
    let _ = fs::write(&cache_path, &content);

    Ok(content)
}

/// Parse JSON safely
fn parse_json(content: &str) -> Result<Value, String> {
    serde_json::from_str(content).map_err(|e| format!("JSON parse error: {}", e))
}

// =============================================================================
// Official FHIR R4 Example Tests
// =============================================================================

/// List of official FHIR R4 example resource URLs
const FHIR_R4_EXAMPLES: &[(&str, &str)] = &[
    ("Patient", "https://hl7.org/fhir/R4/patient-example.json"),
    (
        "Patient-genetics",
        "https://hl7.org/fhir/R4/patient-example-a.json",
    ),
    (
        "Observation-bp",
        "https://hl7.org/fhir/R4/observation-example-bloodpressure.json",
    ),
    (
        "Observation-weight",
        "https://hl7.org/fhir/R4/observation-example.json",
    ),
    (
        "Condition",
        "https://hl7.org/fhir/R4/condition-example.json",
    ),
    (
        "MedicationRequest",
        "https://hl7.org/fhir/R4/medicationrequest0301.json",
    ),
    (
        "Encounter",
        "https://hl7.org/fhir/R4/encounter-example.json",
    ),
    (
        "Practitioner",
        "https://hl7.org/fhir/R4/practitioner-example.json",
    ),
    (
        "Organization",
        "https://hl7.org/fhir/R4/organization-example.json",
    ),
    ("Location", "https://hl7.org/fhir/R4/location-example.json"),
    (
        "DiagnosticReport",
        "https://hl7.org/fhir/R4/diagnosticreport-example.json",
    ),
    (
        "Procedure",
        "https://hl7.org/fhir/R4/procedure-example.json",
    ),
    (
        "Immunization",
        "https://hl7.org/fhir/R4/immunization-example.json",
    ),
    (
        "AllergyIntolerance",
        "https://hl7.org/fhir/R4/allergyintolerance-example.json",
    ),
    ("CarePlan", "https://hl7.org/fhir/R4/careplan-example.json"),
];

/// Test validation against official FHIR R4 examples.
///
/// This test downloads official HL7 FHIR examples and validates them.
#[tokio::test]
#[ignore] // Requires network access - run with --ignored flag
async fn test_official_fhir_r4_examples() {
    let validator = create_r4_validator();
    let mut passed = 0usize;
    let mut failed = 0usize;

    println!("\n=== Testing Official FHIR R4 Examples ===\n");

    for (name, url) in FHIR_R4_EXAMPLES {
        let cache_name = format!("r4_{}.json", name.to_lowercase().replace('-', "_"));

        match fetch_with_cache(url, &cache_name).await {
            Ok(content) => match parse_json(&content) {
                Ok(resource) => {
                    let resource_type = resource
                        .get("resourceType")
                        .and_then(|rt| rt.as_str())
                        .unwrap_or("Unknown");

                    let result = validator
                        .validate(&resource, vec![resource_type.to_string()])
                        .await;

                    if result.valid {
                        println!("  [PASS] {}", name);
                        passed += 1;
                    } else {
                        let errors: Vec<String> = result
                            .errors
                            .iter()
                            .map(|e| format!("{}: {:?}", e.error_type, e.message))
                            .collect();

                        println!("  [FAIL] {} - {} errors", name, errors.len());
                        failed += 1;
                        println!("    {:?}", errors.first());
                    }
                }
                Err(e) => {
                    println!("  [SKIP] {} - Parse error: {}", name, e);
                }
            },
            Err(e) => {
                println!("  [SKIP] {} - Fetch error: {}", name, e);
            }
        }
    }

    let total = passed + failed;
    assert!(total > 0, "Could not load any official examples");
    let pass_rate = 100.0 * passed as f64 / total as f64;
    println!(
        "Passed {passed}/{total}, skipped {}",
        FHIR_R4_EXAMPLES.len() - total
    );

    // Target: at least 80% pass rate for official examples
    // (Some may fail due to extensions or features not yet implemented)
    assert!(
        pass_rate >= 80.0,
        "Official FHIR examples should have at least 80% pass rate, got {:.1}%",
        pass_rate
    );
}
