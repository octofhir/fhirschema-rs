# octofhir-fhirschema

Validate FHIR JSON and convert StructureDefinitions to FHIRSchema in Rust.
The crate includes R4, R4B, R5 and R6 schemas. Local structural validation
works offline without an HTTP client.

Upgrading from 0.3? See the [migration guide](https://github.com/octofhir/fhirschema-rs/blob/v0.4.0/docs/MIGRATION_0_4.md) and [changelog](https://github.com/octofhir/fhirschema-rs/blob/v0.4.5/CHANGELOG.md).

## Install

```toml
[dependencies]
octofhir-fhirschema = { version = "0.4", default-features = false }
serde_json = "1"
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

Disabling default features keeps local validation, including relative date
bounds and attachment size and SHA-1 checks. Select integrations individually
with Cargo's `features` list.

| Feature | Default | Adds |
| --- | --- | --- |
| `http-client` | Yes | HTTP model provider integrations |
| `ucum` | No | Unit conversion for coded Questionnaire quantity bounds |
| `markdown` | No | HTML detection when `with_no_html_in_markdown(true)` is configured |

To embed only selected releases, set `OCTOFHIR_FHIR_VERSIONS=R4,R5` when building the
crate. A release left out of the build has an empty schema catalog.

## Check a resource

Create the provider once and reuse it across requests. A missing schema
returns an error. A resource that violates a known schema returns a
`ValidationResult` with diagnostics.

```rust
use octofhir_fhirschema::EmbeddedSchemaProvider;
use serde_json::json;

#[tokio::main]
async fn main() {
    let provider = EmbeddedSchemaProvider::r4();
    for active in [json!(true), json!("yes")] {
        let patient = json!({"resourceType": "Patient", "active": active});
        let result = provider
            .validate_resource_against_resource_type(&patient, "Patient")
            .await
            .expect("Patient is included in the R4 model");
        assert_eq!(result.valid, active.is_boolean());
        for issue in &result.errors {
            println!("{} {:?} {:?}", issue.error_type, issue.path, issue.message);
        }
    }
}
```

This example checks structure. Use a configured FHIRPath evaluator to check
invariants and a terminology service for required ValueSet membership.
See the [validation report](https://github.com/octofhir/fhirschema-rs/blob/main/docs/OFFICIAL_VALIDATION.md)
for the tested cases, skipped checks and current limitations.

## Apply a local profile

Translate a differential and add it to the selected core model when setting up
your application. The example requires a Patient to have an active flag.

```rust
use octofhir_fhirschema::{FhirValidator, FhirVersion, get_schemas, translate};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let definition = serde_json::from_value(json!({
        "resourceType": "StructureDefinition",
        "url": "https://example.org/StructureDefinition/LocalPatient",
        "name": "LocalPatient", "status": "active", "kind": "resource",
        "type": "Patient", "abstract": false, "derivation": "constraint",
        "baseDefinition": "http://hl7.org/fhir/StructureDefinition/Patient",
        "differential": {"element": [
            {"id": "Patient", "path": "Patient"},
            {"id": "Patient.active", "path": "Patient.active", "min": 1}
        ]}
    }))?;
    let profile = translate(definition, None)?;
    let url = profile.url.clone();
    let mut schemas = get_schemas(FhirVersion::R4).clone();
    schemas.insert(url.clone(), profile);
    let validator = FhirValidator::from_schemas(schemas, None);

    let mut patient = json!({"resourceType": "Patient", "id": "example"});
    assert!(!validator.validate(&patient, vec![url.clone()]).await.valid);
    patient["active"] = json!(false);
    assert!(validator.validate(&patient, vec![url]).await.valid);
    Ok(())
}
```

## Validate a stream against a fixed model

In this checkout, load your guide version once and keep its provider fixed.
Pass the profile URL from the example above to `prepare_validation`, or use
a core resource name as shown below. Preparation fails if any requested root
cannot compile or if the list is empty. The plan retains these compiled roots
across calls. Rebuild it when changing models. Extension, reference and
terminology lookups still use the validator's configured providers.

Add `futures = "0.3"` for this example. The stream accepts JSON values or
shared `Arc<Value>` instances. It reads one resource at a time, preserving
order and continuing after invalid resources. For a borrowed input in an
existing read loop, call `plan.validate(&resource).await` instead.

```rust
use futures::{StreamExt, pin_mut, stream};
use octofhir_fhirschema::{FhirValidator, FhirVersion};
use serde_json::json;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let validator = FhirValidator::from_embedded(FhirVersion::R4, None);
    let plan = validator.prepare_validation(vec!["Patient".into()]).await?;
    let patients = stream::iter([
        json!({"resourceType": "Patient", "active": "yes"}),
        json!({"resourceType": "Patient", "active": true}),
    ]);
    let results = plan.validate_stream(patients);
    pin_mut!(results);
    assert!(!results.next().await.unwrap().valid);
    assert!(results.next().await.unwrap().valid);
    Ok(())
}
```

## Check FHIRPath invariants

The [standalone batch example](https://github.com/octofhir/fhirschema-rs/tree/main/docs/examples/validate-batch)
pairs the embedded R4 model with `octofhir-fhirpath`. It reuses one validation
plan and checks the `obs-6` error for an Observation that includes both a value
and a data absence reason.

## Further reading

- [Rust API](https://docs.rs/octofhir-fhirschema/)
- [Run an R4 example in the browser](https://octofhir.com/try/#validate)
- [Reproduce the provider benchmarks](https://github.com/octofhir/fhirschema-rs/blob/main/docs/VALIDATION_LAB.md)
- [Source and development builds](https://github.com/octofhir/fhirschema-rs)

Dual-licensed under [Apache 2.0](https://github.com/octofhir/fhirschema-rs/blob/main/LICENSE-APACHE)
or [MIT](https://github.com/octofhir/fhirschema-rs/blob/main/LICENSE-MIT).
