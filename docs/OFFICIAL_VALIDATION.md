# Reproducing the HL7 validator comparison

Use this report to find disagreements worth investigating. A match means that
OctoFHIR and the recorded Java result both accept the input or both reject it.
They can reject it for different reasons. The percentage measures agreement on
the compared subset. It does not measure FHIR conformance or server throughput.

## Run from the workspace root

```sh
just official-fhir-smoke
just official-fhir-runner
report=target/official-fhir-runner/official-fhir-runner-report.json
jq '{revision, manifest_cases, manifest_runs, excluded, totals, by_step, by_version}' "$report"
jq -r '.cases[] | select(.actual_valid != null and .actual_valid != .expected_valid)
  | [.version, .module, .step, .file, .expected_errors, .error_count] | @tsv' "$report"
```

The first command selects up to 25 runs. Both commands write the same report
path, so run the full suite last. The runner downloads the pinned
[HL7 corpus](https://github.com/FHIR/fhir-test-cases/tree/bde5d07950c72143c025919be776c4b2938649f4/validator)
once and caches the JSON files under `target/official-fhir-runner/fhir-test-cases`.
For an offline run, use a populated cache or pass `--archive` with a ZIP of that
revision. Use `--force-download` to refresh the cache.

```sh
target/release/official-fhir-runner --module questionnaire --verbose \
  --output target/official-fhir-runner/questionnaire
```

Use `--fail-on-mismatch` to fail on any disagreement or skipped selected check.
An empty selection or a run with no completed comparisons always fails.

## What gets counted

The manifest contains 1,340 cases. A test with a profile can have two separate
Java outcomes, producing 1,548 possible checks. The default library run excludes
20 disabled checks, 449 non-JSON inputs and 40 unsupported release checks.
Of the remaining 1,039, 151 could not run. The JSON records their reasons in
`skip_reason`, for example an unavailable schema, missing resource type,
unreadable supporting profile or an input that fails JSON parsing. These checks
have `actual_valid: null` and do not enter the denominator.

The runner uses the embedded model for each FHIR version, FHIRPath, the resource
type and profiles in `meta.profile`. Profile steps additionally apply the
manifest profile. Local StructureDefinitions and Questionnaires are scoped to
one check. Unrelated supporting resource types are ignored. The default run
does not install external IGs or call a terminology service. Java expectations
come from the manifest or stored OperationOutcomes, counting error and fatal
issues. No Java process is started. Evaluation failures reported as validation
errors count toward the OctoFHIR verdict.

## Results

With the library at [76edd22](https://github.com/octofhir/fhirschema-rs/commit/76edd22)
and the [pinned runner](https://github.com/octofhir/fhirschema-rs/commit/f6af4f7),
**634 of 888** compared checks agreed (71.40%). Error counts matched on 560.
“Java only” and “OctoFHIR only” identify which validator rejected the resource.

| Release | Compared | Agree | Java only | OctoFHIR only | Skipped |
| --- | ---: | ---: | ---: | ---: | ---: |
| R4 | 599 | 428 | 148 | 23 | 118 |
| R4B | 8 | 6 | 1 | 1 | 1 |
| R5 | 281 | 200 | 73 | 8 | 32 |
| Total | 888 | 634 | 222 | 32 | 151 |

The same checks broken down by validation step give the following results.

| Step | Compared | Agree | Java only | OctoFHIR only | Skipped |
| --- | ---: | ---: | ---: | ---: | ---: |
| Base | 831 | 595 | 209 | 27 | 113 |
| Profile | 57 | 39 | 13 | 5 | 38 |

## What changed

The first run on the original validation code at `b110b5a`
agreed on 623 of the same 888 checks. The first nine corrections covered
[R5 integer64 JSON strings](https://hl7.org/fhir/R5/json.html),
base64 padding and [Attachment size and hash](https://hl7.org/fhir/R5/datatypes-definitions.html#Attachment).
All 16 `base64-ws` checks now agree, including whitespace and bad padding.
The SHA-1 comparison uses decoded bytes as required by FHIR. Validation never
retrieves attachment URLs.

Two more corrections came from enforcing Questionnaire item limits for
[media type](https://hl7.org/fhir/R4/extension-mimetype.html) and
[maximum attachment size](https://hl7.org/fhir/R4/extension-maxsize.html).
Of the 11 changed verdicts, all 11 resolved disagreements. The selection and
all skip decisions stayed the same.

## Reading the remaining differences

The questionnaire suite still has 41 disagreements out of 100 comparisons.
Start with enableWhen launch context and answer constraints. The terminology
and profile suites are also useful sources of regression tests. The offline
run cannot reproduce every Java terminology or package resolution decision.
Check the individual issue paths before treating a disagreement as a library bug.

## Local performance

`just validation-lab` runs 5,000 iterations over 12 local fixtures with FHIRPath
enabled. A single in-process validator awaits each validation sequentially.
The benchmark excludes startup, downloads and report writing. See
[Validation Lab](VALIDATION_LAB.md) for separate live Java comparisons.

On an Apple M1 with macOS 26.5 and Rust 1.100.0, three release runs after
compilation finished measured 31,723, 36,069 and 33,949 validations per second.
The median was **33,949 validations/s** over 60,000 validations per run. The
fixtures are the R4 resources in `octofhir-fhirschema/tests/fixtures/r4`.
This is a baseline for this small workload. Concurrent builds affected earlier
measurements, so the samples cannot establish a speedup.
