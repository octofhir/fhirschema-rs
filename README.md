<p align="center"><img src=".github/banner.png" alt="octo/fhirschema — FHIR validation, driven by FHIRSchema" width="100%"></p>

<p align="center"><b>FHIRSchema for Rust: convert StructureDefinitions and validate FHIR resources for R4, R4B, R5 and R6.</b></p>

<p align="center">
  <a href="https://github.com/octofhir/fhirschema-rs/actions/workflows/ci.yml"><img src="https://github.com/octofhir/fhirschema-rs/actions/workflows/ci.yml/badge.svg" alt="CI"></a>
  <a href="https://crates.io/crates/octofhir-fhirschema"><img src="https://img.shields.io/crates/v/octofhir-fhirschema.svg" alt="crates.io"></a>
  <a href="https://docs.rs/octofhir-fhirschema"><img src="https://docs.rs/octofhir-fhirschema/badge.svg" alt="docs.rs"></a>
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue.svg" alt="License: MIT OR Apache-2.0"></a>
</p>

Upgrading from 0.3? See the [migration guide](docs/MIGRATION_0_4.md) and [changelog](CHANGELOG.md).

## Overview

Validate FHIR JSON in Rust, convert StructureDefinitions and generate
precompiled schemas for R4 through R6. The local validator can run offline.
[Try an R4 resource in the browser](https://octofhir.com/try/#validate)
or use the [tested Rust examples](octofhir-fhirschema/README.md).

## Validate locally without a Rust build

Install the [standalone OctoFHIR CLI](https://github.com/octofhir/fhir-toolbox/tree/main/cli)
on macOS or Linux with Homebrew. Native archives also cover Windows.

```sh
brew install octofhir/tap/octofhir
printf '%s\n' '{"resourceType":"Patient","birthDate":"2000-01-01"}' | octofhir --offline validate - --fhir r4
```

The [shared R4 example](https://github.com/octofhir/.github/tree/main/examples/patient-r4)
checks the same Patient with the CLI and WebAssembly. Remove the birth date to
see why base R4 can succeed while a local profile fails. The
[conformance dashboard](https://github.com/octofhir/.github/tree/main/reports)
lists agreements, discrepancies and skipped checks separately.

For Rust applications that process many resources, see the
[streaming example on main](octofhir-fhirschema/README.md#validate-a-stream-against-a-fixed-model).
The prepared validation API is unreleased. Use an independent model for each
guide version and keep its providers fixed for the duration of the stream.

## Check the validator

Run `just official-fhir-runner` to compare JSON validation with the Java outcomes
recorded by HL7. The [validation report](docs/OFFICIAL_VALIDATION.md) breaks down
agreement and skipped checks by FHIR release. The corpus is pinned to
the [15 December 2026 HL7 revision](https://github.com/FHIR/fhir-test-cases/tree/c5875b72e3fdd4c9a80d6faebf8506849e33bce0/validator).
For a local throughput measurement,
run `just validation-lab` and see the [benchmark method](docs/VALIDATION_LAB.md).
The [report comparison command](docs/OFFICIAL_VALIDATION.md#detect-regressions)
identifies lost agreements and newly skipped checks.

### Offline core Coding checks

Call `validator.with_core_codings(FhirVersion::R4, false)` to check
`Coding.code` against the matching core package. Use `true` for the
second argument to also check display labels and designations, with
whitespace normalized. Leave it false for local translations and synonyms.
This option also checks primitive `code` fields with required bindings to
core ValueSets that explicitly list codes from one supported system.
Local definitions and configured terminology services take precedence
for these bindings. These checks are opt-in. They do not expand ValueSets or contact a server.

The tables cover nonexperimental, complete, case-sensitive systems with
published concepts under `http://hl7.org/fhir/`. Unknown versions are
skipped. A CodeSystem registered locally takes precedence. Each enabled
release shares one index across validators. Rebuild the tables from installed
packages with `python3 octofhir-fhirschema/scripts/core_codings.py`. Pass
additional cache roots as arguments if the packages are split across caches.

### Optional markup checks

In the current checkout, opt in to the policies independently. For example,
to reject tag-like text in FHIR strings and raw HTML in Markdown, enable the
`markdown` feature and configure the validator as follows.

```rust
use octofhir_fhirschema::{FhirValidator, FhirVersion};

let validator = FhirValidator::from_embedded(FhirVersion::R4, None)
    .with_no_html_in_strings(true)
    .with_no_html_in_markdown(true);
```

The string check alone needs no additional feature. The Markdown check uses
CommonMark parsing to distinguish raw HTML from literal code and autolinks.
Narrative XHTML has its own rules. Always escape or sanitize content for
the target renderer. These checks only report validation issues.

### Questionnaire answers

With a contained Questionnaire or a configured `QuestionnaireProvider`, the
validator checks nested answers, options, cardinality and value limits locally.
Enable the optional `ucum` feature to compare different UCUM codes in SDC
quantity bounds, such as a minimum of 0.5 g and an answer of 500 mg.

The `ucum` feature is available in this checkout and is pending release.
Exercise it from the workspace root with the boundary tests.

```sh
cargo test -p octofhir-fhirschema --features ucum --test questionnaire_answers
```

For external coded answers, configure `with_questionnaire_terminology` with
a trusted service. The [network smoke test](docs/OFFICIAL_VALIDATION.md#extension-slicing-and-optional-terminology)
uses synthetic inputs. See [the offline validation rules](docs/OFFICIAL_VALIDATION.md#questionnaire-answers)
for precision, scope and terminology limits.

### Supply a patient to an SDC questionnaire

In the current checkout, a trusted Questionnaire can declare a Patient as a
launch context named `patient`. Its FHIRPath expression `%patient.active = true`
can then control whether an item is enabled. Configure a FHIRPath evaluator and
a Questionnaire provider on the validator first, or use a contained form.

```rust
use octofhir_fhirschema::QrStrictness;
use std::{collections::HashMap, sync::Arc};

let validator = validator.with_questionnaire_strictness(QrStrictness {
    disabled_answered: true,
    ..Default::default()
});
let context = HashMap::from([("patient".to_owned(), Arc::new(patient))]);
let result = validator.validate_with_launch_context(
    &response, vec!["QuestionnaireResponse".to_owned()], &context,
).await;
```

The context belongs to this call. The ordinary `validate` method never reuses
the patient. See [scope and limits](docs/OFFICIAL_VALIDATION.md#questionnaire-answers)
for repeated questions and unavailable resources.

## Project Structure

- **`octofhir-fhirschema`** - Main library crate with core functionality
- **`octofhir-fhirschema-devtools`** - Development tools including schema generator

## Installation

Add this to your `Cargo.toml`:

```toml
[dependencies]
octofhir-fhirschema = "0.4"
```

For embedded or caller-supplied schemas without HTTP clients:

```toml
[dependencies]
octofhir-fhirschema = { version = "0.4", default-features = false }
```

`http-client` is enabled by default to preserve the `DefaultTerminologyProvider`
export. Disable default features when you only need local model information,
conversion or validation. Terminology traits, in-memory services and caching stay
available without HTTP. Another dependency enabling `fhir-model/http-client` can
still add the HTTP client to the final build through Cargo feature unification.

The library does not depend on `canonical-manager`. Package downloads and schema
generation belong to the separate `octofhir-fhirschema-devtools` crate. Embedded
R4, R4B, R5 and R6 schemas are already generated and need no network access.

## Usage

### Reuse a validator

With version 0.4.2 or later, construct a validator once from the embedded
catalog and share it across requests.
It retains compiled schemas and evaluates each new resource independently.
The optional second argument takes a FHIRPath evaluator.

```rust
use octofhir_fhirschema::{FhirValidator, FhirVersion};

#[tokio::main]
async fn main() {
    let validator = FhirValidator::from_embedded(FhirVersion::R4, None);
    let patient = serde_json::json!({"resourceType": "Patient", "active": true});
    let result = validator.validate(&patient, vec!["Patient".into()]).await;
    assert!(result.valid);
}
```

Use `serde_json = "1"` and Tokio with `macros` and `rt-multi-thread` for this
example. For the crates.io API, see the [embedded provider example](octofhir-fhirschema/README.md#check-a-resource).
For custom profiles, [translate a differential](octofhir-fhirschema/README.md#apply-a-local-profile)
and load the result into your application’s schema collection.
The [provider benchmark](docs/VALIDATION_LAB.md#warm-structural-validation-through-public-providers)
shows the overhead of reconstructing a validator per request.

### Validate a batch with FHIRPath

The [standalone Rust example](docs/examples/validate-batch/src/main.rs) uses
published crates and embedded R4 definitions. Run it from the repository root.

```sh
cargo run --manifest-path docs/examples/validate-batch/Cargo.toml
```

It prepares the Observation schema once and passes each shared JSON record
to `validate_shared`. The middle record supplies both a measurement and a
reason for its absence. The validator reports `obs-6` on that record and
accepts the two valid records around it. Supply a FHIRPath evaluator to
enforce these expressions. The example makes no external terminology calls.

### Schema Generator CLI

Generate precompiled schemas for different FHIR versions:

```bash
# Generate R4 schemas
cargo run --bin schema-generator -- --version r4 --output ./schemas

# Generate R4B schemas  
cargo run --bin schema-generator -- --version r4b --output ./schemas

# Generate R5 schemas
cargo run --bin schema-generator -- --version r5 --output ./schemas

# Generate R6 schemas
cargo run --bin schema-generator -- --version r6 --output ./schemas
```

## Core Types

### FhirSchema
The target schema format with elements, constraints, and metadata.

### StructureDefinition  
Input FHIR StructureDefinition with differential elements.

### ValidationContext
Contains schemas for validation lookup.

### ValidationResult
Results of validation with errors and success flag.

## Features

- **Clean Architecture**: Simple, maintainable code without over-engineering
- **Type Safety**: Leverages Rust's type system for compile-time safety
- **Performance**: Efficient algorithms and minimal allocations
- **Multi-Version Support**: R4, R4B, R5, R6 FHIR versions
- **Embedded Schemas**: precompiled core schemas (JSON) for each version are bundled in the crate

## Development

### Running Tests

Run the library tests without HTTP dependencies and exercise an independent
consumer with default features disabled.

```bash
cargo test -p octofhir-fhirschema --no-default-features
cargo run --manifest-path octofhir-fhirschema/tests/offline-consumer/Cargo.toml
```

Use `cargo test` for the default workspace suite. The optional HL7 example
download runs separately in devtools, which already depends on an HTTP client.

```bash
cargo test -p octofhir-fhirschema-devtools --test official_r4_online -- --ignored
```

### Building

```bash
cargo build --release
```

### Generating Documentation

```bash
cargo doc --open
```

## Testing

The implementation includes comprehensive tests:

- **Unit Tests**: Test individual components (converter, validator, path processing)
- **Integration Tests**: Test full conversion and validation workflows
- **Performance Tests**: Ensure efficient processing of large schemas

## API Reference

### Main Functions

- `translate(structure_definition, context)` - Convert StructureDefinition to FHIRSchema
- `get_schemas(version)` / `get_schema(version, name)` - Embedded precompiled schemas
- `FhirValidator::from_schemas(schemas, fhirpath_evaluator)` - Build a validator
- `FhirValidator::validate(&resource, schema_names)` (async) - Validate a FHIR resource

### Core Types

- `FhirSchema` - Target schema format
- `StructureDefinition` - Input FHIR structure definition  
- `FhirValidator` - Schema-driven validator
- `ValidationResult` - Validation results with errors and warnings

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE) or <http://www.apache.org/licenses/LICENSE-2.0>)
- MIT license ([LICENSE-MIT](LICENSE-MIT) or <http://opensource.org/licenses/MIT>)

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in this project by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any additional terms or conditions.

## Contributing

1. Fork the repository
2. Create a feature branch
3. Make your changes with tests
4. Run the test suite
5. Submit a pull request

## References

- [FHIR StructureDefinition Specification](http://hl7.org/fhir/structuredefinition.html)
- [FHIRSchema Format Documentation](https://github.com/fhir-schema/fhirschema)