# Changelog

## 0.4.5 — 2026-12-29

- Trim the dependencies for UTC bounds and attachment validation. Offline consumer tests cover invalid primitive types and attachment digest mismatches.
- Support standalone browser builds by selecting the JavaScript randomness source for the schema cache.
- Move the opt-in HL7 R4 example download to devtools so local library tests no longer require an HTTP client.

## 0.4.4 — 2026-12-27

- Update the optional UCUM dependency to 0.9.5 for quantity bounds.
- Reuse the same schema traversal for nested backbone lookups and field completion. Inherited fields keep the local definition when names overlap.
- Return completion details for nested backbone paths and resolve repeated questionnaire items through their original declaration.
- Skip path formatting when collecting references for a batch lookup. Missing targets still report every occurrence in document order.

## 0.4.3 — 2026-12-27

- Reuse temporary buffers for consecutive FHIRPath checks on nested elements. Results stay local to each element and diagnostics follow rule order.
- Reduce allocations when checking fields and preparing constraints. The batch validation example shows how to reuse a validator with shared JSON resources.

## 0.4.2 — 2026-12-27

- Call `FhirValidator::prepare_validation` to compile a fixed list of root schemas before processing a batch. An empty list or an unresolved root fails preparation. Existing single-resource methods keep their diagnostic behavior.
- Use `PreparedValidation::validate_stream` for ordered, one-at-a-time validation of owned or shared JSON resources. Each result has independent diagnostics. Keep a separate validator and provider for each guide version.
- Prepare the FHIRPath tree only when an enforced constraint runs. Reuse compiled plans across resources while keeping results and preparation failures local to each validation. With an existing `Arc<Value>`, use `validate_shared` to avoid cloning the JSON root.
- Reuse traversal paths, index canonical schema URLs and batch reference checks. Mutable providers can still resolve profiles added after an earlier miss.

## 0.4.1 — 2026-12-15

- R5 resources such as a Patient with only a valid `id` no longer receive an erroneous `ele-1` violation. The compiler now corrects the misplaced Element constraint on the core Base snapshot, including when loading previously stored schemas.
- Content checks still apply to complex elements such as `Patient.name`. Independent profile rules and identifier format checks remain in effect.

No Rust API or feature changes from 0.4.0.

## 0.4.0

Read the [migration guide](docs/MIGRATION_0_4.md) before upgrading. This release changes public Rust structures and exhaustive enum matches.

- Share compiled plans when reusing an embedded provider. Validate JSON text with duplicate key and numeric precision diagnostics using `parse_resource_json`.
- Preserve bounds, fixed values, resource type alternatives, reference aggregation and inherited constraints during conversion. Check embedded resources, extension contexts and composite slices.
- Check required primitive codes against explicit core lists offline. Register local terminology, Measures, global profiles and structure interfaces when the corresponding definitions are available.
- Validate Questionnaire answers against coded options, optional terminology and declared launch resources. Trusted providers can opt into FHIRPath target constraints on completed and amended responses.
- Select HTML and publication checks explicitly. The default feature remains `http-client`. The independent offline consumer exercises a build without it.

See the [official suite report](docs/OFFICIAL_VALIDATION.md) for coverage and exclusions.
