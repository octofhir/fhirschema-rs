//! FHIR resource validation benchmarks
//!
//! Run:
//!   cargo bench --bench validation_bench
//!
//! Profiling with flamegraph:
//!   cargo flamegraph --bench validation_bench -- --bench validate_bundle

use criterion::{BenchmarkId, Criterion, Throughput, criterion_group, criterion_main};
use octofhir_fhirschema::{FhirValidator, FhirVersion, get_schemas};
use serde_json::{Value as JsonValue, json};
use std::hint::black_box;
use tokio::runtime::Runtime;

/// Create runtime for async benchmarks
fn create_runtime() -> Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

/// Minimal Patient resource
fn patient_minimal() -> JsonValue {
    json!({
        "resourceType": "Patient",
        "id": "example"
    })
}

/// Simple Patient resource
fn patient_simple() -> JsonValue {
    json!({
        "resourceType": "Patient",
        "id": "example",
        "active": true,
        "name": [{
            "use": "official",
            "family": "Chalmers",
            "given": ["Peter", "James"]
        }],
        "gender": "male",
        "birthDate": "1974-12-25"
    })
}

/// Patient with all typical fields
fn patient_full() -> JsonValue {
    json!({
        "resourceType": "Patient",
        "id": "example-full",
        "meta": {
            "versionId": "1",
            "lastUpdated": "2024-01-01T00:00:00Z"
        },
        "identifier": [{
            "system": "http://hospital.example.org/patients",
            "value": "12345"
        }],
        "active": true,
        "name": [
            {
                "use": "official",
                "family": "Chalmers",
                "given": ["Peter", "James"],
                "prefix": ["Mr."]
            },
            {
                "use": "nickname",
                "given": ["Pete"]
            }
        ],
        "telecom": [
            {"system": "phone", "value": "+1-555-555-5555", "use": "home"},
            {"system": "email", "value": "peter@example.com"}
        ],
        "gender": "male",
        "birthDate": "1974-12-25",
        "deceasedBoolean": false,
        "address": [{
            "use": "home",
            "type": "both",
            "line": ["123 Main St"],
            "city": "Anytown",
            "state": "CA",
            "postalCode": "12345",
            "country": "USA"
        }],
        "maritalStatus": {
            "coding": [{
                "system": "http://terminology.hl7.org/CodeSystem/v3-MaritalStatus",
                "code": "M",
                "display": "Married"
            }]
        },
        "contact": [{
            "relationship": [{
                "coding": [{
                    "system": "http://terminology.hl7.org/CodeSystem/v2-0131",
                    "code": "N"
                }]
            }],
            "name": {"family": "du Marché", "given": ["Bénédicte"]},
            "telecom": [{"system": "phone", "value": "+33 (237) 998327"}]
        }],
        "communication": [{
            "language": {
                "coding": [{
                    "system": "urn:ietf:bcp:47",
                    "code": "en"
                }]
            },
            "preferred": true
        }]
    })
}

/// Observation resource
fn observation_simple() -> JsonValue {
    json!({
        "resourceType": "Observation",
        "id": "example",
        "status": "final",
        "code": {
            "coding": [{
                "system": "http://loinc.org",
                "code": "29463-7",
                "display": "Body Weight"
            }]
        },
        "subject": {
            "reference": "Patient/example"
        },
        "effectiveDateTime": "2024-01-01T00:00:00Z",
        "valueQuantity": {
            "value": 70.0,
            "unit": "kg",
            "system": "http://unitsofmeasure.org",
            "code": "kg"
        }
    })
}

/// Bundle with N resources
fn bundle_with_resources(count: usize) -> JsonValue {
    let entries: Vec<JsonValue> = (0..count)
        .map(|i| {
            json!({
                "fullUrl": format!("urn:uuid:patient-{}", i),
                "resource": {
                    "resourceType": "Patient",
                    "id": format!("patient-{}", i),
                    "active": true,
                    "name": [{
                        "family": format!("Family{}", i),
                        "given": [format!("Given{}", i)]
                    }],
                    "gender": if i % 2 == 0 { "male" } else { "female" },
                    "birthDate": "1990-01-01"
                }
            })
        })
        .collect();

    json!({
        "resourceType": "Bundle",
        "id": "bundle-example",
        "type": "collection",
        "entry": entries
    })
}

/// Benchmark: schema lookup (isolated)
fn bench_schema_lookup(c: &mut Criterion) {
    let schemas = get_schemas(FhirVersion::R4);

    c.bench_function("schema_lookup_by_name", |b| {
        b.iter(|| {
            let _ = black_box(schemas.get("Patient"));
        });
    });

    c.bench_function("schema_lookup_miss", |b| {
        b.iter(|| {
            let _ = black_box(schemas.get("NonExistentType"));
        });
    });
}

/// Benchmark: Patient validation
fn bench_validate_patient(c: &mut Criterion) {
    let rt = create_runtime();
    let schemas = get_schemas(FhirVersion::R4).clone();
    let validator = FhirValidator::from_schemas(schemas, None);

    let patient_min = patient_minimal();
    let patient_simple = patient_simple();
    let patient_full = patient_full();

    let mut group = c.benchmark_group("validate_patient");

    group.bench_function("minimal", |b| {
        b.iter(|| {
            rt.block_on(async {
                validator
                    .validate(black_box(&patient_min), vec!["Patient".to_string()])
                    .await
            })
        });
    });

    group.bench_function("simple", |b| {
        b.iter(|| {
            rt.block_on(async {
                validator
                    .validate(black_box(&patient_simple), vec!["Patient".to_string()])
                    .await
            })
        });
    });

    group.bench_function("full", |b| {
        b.iter(|| {
            rt.block_on(async {
                validator
                    .validate(black_box(&patient_full), vec!["Patient".to_string()])
                    .await
            })
        });
    });

    group.finish();
}

/// Benchmark: Observation validation
fn bench_validate_observation(c: &mut Criterion) {
    let rt = create_runtime();
    let schemas = get_schemas(FhirVersion::R4).clone();
    let validator = FhirValidator::from_schemas(schemas, None);

    let observation = observation_simple();

    c.bench_function("validate_observation", |b| {
        b.iter(|| {
            rt.block_on(async {
                validator
                    .validate(black_box(&observation), vec!["Observation".to_string()])
                    .await
            })
        });
    });
}

/// Benchmark: Bundle validation with varying sizes
fn bench_validate_bundle(c: &mut Criterion) {
    let rt = create_runtime();
    let schemas = get_schemas(FhirVersion::R4).clone();
    let validator = FhirValidator::from_schemas(schemas, None);

    let mut group = c.benchmark_group("validate_bundle");

    for count in [1, 10, 50, 100].iter() {
        let bundle = bundle_with_resources(*count);

        group.throughput(Throughput::Elements(*count as u64));
        group.bench_with_input(BenchmarkId::from_parameter(count), &bundle, |b, bundle| {
            b.iter(|| {
                rt.block_on(async {
                    validator
                        .validate(black_box(bundle), vec!["Bundle".to_string()])
                        .await
                })
            });
        });
    }

    group.finish();
}

/// Benchmark: throughput (resources per second)
fn bench_throughput(c: &mut Criterion) {
    let rt = create_runtime();
    let schemas = get_schemas(FhirVersion::R4).clone();
    let validator = FhirValidator::from_schemas(schemas, None);

    // Подготовим batch разных ресурсов
    let resources: Vec<JsonValue> = (0..100)
        .map(|i| {
            if i % 3 == 0 {
                patient_simple()
            } else if i % 3 == 1 {
                observation_simple()
            } else {
                patient_full()
            }
        })
        .collect();

    let mut group = c.benchmark_group("throughput");
    group.throughput(Throughput::Elements(100));

    group.bench_function("mixed_100_resources", |b| {
        b.iter(|| {
            rt.block_on(async {
                for resource in &resources {
                    let resource_type = resource
                        .get("resourceType")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Patient");
                    let _ = validator
                        .validate(black_box(resource), vec![resource_type.to_string()])
                        .await;
                }
            })
        });
    });

    group.finish();
}

/// Benchmark: validator creation
fn bench_validator_creation(c: &mut Criterion) {
    let schemas = get_schemas(FhirVersion::R4).clone();

    c.bench_function("validator_creation", |b| {
        b.iter(|| {
            let _ = black_box(FhirValidator::from_schemas(schemas.clone(), None));
        });
    });
}

/// Warm validation through the same public entry points that consumers use.
/// Keep the provider, input, async runtime and compiled schema alive across calls.
fn bench_provider_reuse(c: &mut Criterion) {
    use octofhir_fhir_model::ValidationProvider;
    use octofhir_fhirschema::{EmbeddedSchemaProvider, ValidationProviderBuilder};
    let runtime = create_runtime();
    let embedded = EmbeddedSchemaProvider::r4();
    let provider = ValidationProviderBuilder::new(FhirVersion::R4)
        .with_embedded_schemas()
        .build()
        .unwrap();
    let patient = patient_simple();
    let url = "http://hl7.org/fhir/StructureDefinition/Patient";
    let mut group = c.benchmark_group("provider_reuse");
    let by_type = || {
        runtime
            .block_on(
                embedded.validate_resource_against_resource_type(black_box(&patient), "Patient"),
            )
            .unwrap()
            .valid
    };
    let by_profile = || {
        runtime
            .block_on(embedded.validate_resource_against_profile(black_box(&patient), url))
            .unwrap()
            .valid
    };
    let validate = || {
        runtime
            .block_on(provider.validate(black_box(&patient), url))
            .unwrap()
    };
    assert!(by_type() && by_profile() && validate());
    group.bench_function("embedded_type", |b| b.iter(by_type));
    group.bench_function("embedded_profile", |b| b.iter(by_profile));
    group.bench_function("validation_provider", |b| b.iter(validate));
    group.finish();
}

/// Compare only accepted inputs, with a warm compiled profile and a local ValueSet.
/// Repeating an accepted coding isolates lookup costs from error construction.
fn bench_required_binding(c: &mut Criterion) {
    use octofhir_fhirschema::InMemoryTerminologyService;
    use std::sync::Arc;
    let runtime = create_runtime();
    let mut terminology = InMemoryTerminologyService::new();
    let value_set = "http://hl7.org/fhir/ValueSet/condition-clinical|4.0.1";
    let system = "http://terminology.hl7.org/CodeSystem/condition-clinical";
    terminology.add_code(value_set, "active", Some(system), None);
    let validator = FhirValidator::from_schemas(get_schemas(FhirVersion::R4).clone(), None)
        .with_terminology_service(Arc::new(terminology));
    let mut group = c.benchmark_group("required_binding");
    for count in [1, 8] {
        let coding = json!({"system": system, "code": "active"});
        let condition = json!({
            "resourceType": "Condition",
            "subject": {"reference": "Patient/1"},
            "clinicalStatus": {"coding": vec![coding; count]},
        });
        let validate = || {
            runtime
                .block_on(validator.validate(black_box(&condition), vec!["Condition".to_string()]))
        };
        let result = validate();
        assert!(result.valid && result.warnings.is_empty(), "{result:?}");
        group.bench_function(BenchmarkId::from_parameter(count), |b| b.iter(validate));
    }
    group.finish();
}

criterion_group!(
    benches,
    bench_required_binding,
    bench_provider_reuse,
    bench_schema_lookup,
    bench_validate_patient,
    bench_validate_observation,
    bench_validate_bundle,
    bench_throughput,
    bench_validator_creation,
);

criterion_main!(benches);
