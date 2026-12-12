# R4 validation fixtures

The 12 JSON examples in [r4](r4/) exercise the embedded validator and the
local validation benchmark. Run the fixture tests from the workspace root.

```sh
cargo test --locked -p octofhir-fhirschema --test fixture_validation_tests
```

- `base/valid` contains Patient, Encounter and Observation resources.
- `base/invalid` covers missing required fields, incorrect types, an array
  cardinality error and an unknown property.
- `constraints`, `profiles` and `slicing` provide additional example inputs.

Use synthetic data when adding fixtures. The [validation lab](../../../docs/VALIDATION_LAB.md)
uses these files for throughput measurements. The [official runner](../../../docs/OFFICIAL_VALIDATION.md)
uses the separate, versioned HL7 corpus and recorded Java outcomes.
