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
[HL7 corpus](https://github.com/FHIR/fhir-test-cases/tree/c5875b72e3fdd4c9a80d6faebf8506849e33bce0/validator)
once and caches the JSON files under `target/official-fhir-runner/fhir-test-cases`.
For an offline run, use a populated cache or pass `--archive` with a ZIP of that
revision. Use `--force-download` to refresh the cache.

```sh
target/release/official-fhir-runner --module questionnaire --verbose \
  --output target/official-fhir-runner/questionnaire
```

Use `--fail-on-mismatch` to fail on any disagreement or skipped selected check.
An empty selection or a run with no completed comparisons always fails.

## Detect regressions

Preserve the full report before changing the validator. Run the same command
again after the change, then compare the two files offline.

```sh
just official-fhir-runner
dir=target/official-fhir-runner
cp "$dir/official-fhir-runner-report.json" "$dir/before.json"
# Apply the change and run the same suite.
just official-fhir-runner
target/release/official-fhir-runner compare "$dir/before.json" \
  "$dir/official-fhir-runner-report.json" --json --fail-on-regression
```

Omit `--json` for a readable list of changed checks. The comparison pairs by
release, suite, step, name and fixture path. It rejects duplicate or missing
checks, inconsistent totals, a different corpus revision or changed Java
expectations, filters or runner settings. Row order and timing do not matter.

The gate fails when a previous agreement turns into a disagreement or a
previously executed check is skipped, even if the overall score improves.
Newly executable checks have their own list. It compares verdicts only.
For example, a changed diagnostic on an already invalid input will not fail
the gate. Keep the same local corpus and terminology service across runs.
The report records whether terminology was enabled, without its URL.

## What gets counted

The manifest contains 1,381 cases. A test with a profile can have two separate
Java outcomes, producing 1,589 possible checks. The default library run excludes
20 disabled checks, 449 non-JSON inputs, 40 unsupported release checks and
two checks with no recorded Java outcome.
Of the remaining 1,078, 151 could not run. The JSON records their reasons in
`skip_reason`, for example an unavailable schema, missing resource type,
unreadable supporting profile or an input that fails JSON parsing. These checks
have `actual_valid: null` and do not enter the denominator.

The runner uses the embedded model for each FHIR version, FHIRPath, the resource
type and profiles in `meta.profile`. Profile steps additionally apply the
manifest profile. Local StructureDefinitions, Questionnaires, CodeSystems,
ValueSets and ImplementationGuide global profiles are scoped to one check.
Unrelated supporting resource types are ignored. The default run
does not install external IGs or call a terminology service. Java expectations
come from the manifest or stored OperationOutcomes, counting error and fatal
issues. No Java process is started. Evaluation failures reported as validation
errors count toward the OctoFHIR verdict.

## Results

The default run agreed with the pinned HL7 expectations on **847 of 927**
checks (91.37%). Error counts matched on 739 checks.
“Java only” and “OctoFHIR only” identify which validator rejected the resource.

| Release | Compared | Agree | Java only | OctoFHIR only | Skipped |
| --- | ---: | ---: | ---: | ---: | ---: |
| R4 | 608 | 562 | 37 | 9 | 118 |
| R4B | 8 | 7 | 1 | 0 | 1 |
| R5 | 311 | 278 | 32 | 1 | 32 |
| Total | 927 | 847 | 70 | 10 | 151 |

The same checks broken down by validation step give the following results.

| Step | Compared | Agree | Java only | OctoFHIR only | Skipped |
| --- | ---: | ---: | ---: | ---: | ---: |
| Base | 870 | 793 | 67 | 10 | 113 |
| Profile | 57 | 54 | 3 | 0 | 38 |

## Release candidate comparison on 15 December

Against 4f41a9d the regression gate reported two improvements, no losses and
no coverage changes. The two R4 targetConstraint cases now have three and
two errors respectively. A draft, a passing response and a response without
the constrained item remain valid. The runner opts into the
[HL7 target constraint extension](https://hl7.org/fhir/extensions/StructureDefinition-targetConstraint.html)
for provider-supplied forms.

We ran [Java 7.0.10](https://github.com/hapifhir/org.hl7.fhir.core/releases/tag/7.0.10)
(build a483447cc40f, JDK 26.0.2) with HTTP disabled, terminology set to
`n/a` and example URLs allowed unless overridden by the case. Each release
used its own core version (4.0.1, 4.3.0 or 5.0.0). The contextual run
loaded local definitions and supported manifest flags in a copied engine
when required. It excluded 116 unsupported configurations and one missing
outcome for a circular extension. Java also loaded cached extension and
terminology packages that differ from the embedded tables. These results
describe offline agreement with those differences.

| Release | Compared | Same verdict | Same error count | Java alone rejected | OctoFHIR alone rejected |
| --- | ---: | ---: | ---: | ---: | ---: |
| R4 | 523 | 504 | 453 | 19 | 0 |
| R4B | 6 | 6 | 6 | 0 | 0 |
| R5 | 281 | 264 | 227 | 17 | 0 |
| Total | 810 | 774 | 686 | 36 | 0 |

Reusing these Java outcomes, the candidate gained two matches from 772.
All 55 compared profile verdicts agreed. The isolated comparison stayed
at 632/790, with 542 equal error counts. That run deliberately omits
supporting forms. Different denominators preclude direct trend comparisons
with the earlier run. See [remaining cases](JAVA_GAPS_2026_12_15.md).

## Earlier Java comparison on 15 December

We ran Java validator 7.0.4 (`26ac5363b325`, JDK 22.0.1) offline with
`-no-http-access -tx n/a -allow-example-urls=true` on R4, R4B and R5.
The contextual comparison uses local profiles, supporting resources and
supported manifest flags. Of 927 checks, 116 needed unsupported settings
and 10 produced no usable Java outcome. Java error counts stayed the same
on all 794 previously compared checks. Seven new checks were comparable.

| Release | Compared | Same verdict | Same error count | Java alone rejected | OctoFHIR alone rejected |
| --- | ---: | ---: | ---: | ---: | ---: |
| R4 | 517 | 485 | 436 | 28 | 4 |
| R4B | 6 | 5 | 5 | 0 | 1 |
| R5 | 278 | 248 | 212 | 25 | 5 |
| Total | 801 | 738 | 653 | 53 | 10 |

Agreement rose from 730 to 731 after the workgroup check, to 734 after
the core Coding checks, to 737 after extension and type slice checks and
to **738 of 801 (92.13%)** after primitive binding checks.
The isolated run rose from 593 to 596, then 599 and finally **600 of 780**
unique inputs. Neither comparison lost agreement. Offline Java rejected
all four new signed patient notes inputs, including two accepted by the
pinned outcomes. Its errors include unresolved references and terminology
issues. These verdicts alone cannot measure signature verification.

### Required primitive codes

The R4 Bundle in `shc-bad-1` contains two incorrectly capitalized
`Immunization.status` codes. The validator now flags both. The pinned
outcome and offline Java each report four errors, so only the verdict
matches. The offline check uses explicit lists from a single core system
and defers to local definitions and configured terminology services.

### Extension placement and type slices

Three R4 verdicts gained agreement with HL7 and with both offline Java
comparisons. No verdict regressed and no additional checks were skipped.

- `maiden-name-extension` places a family-name extension directly on a
  HumanName. Its context requires the family primitive (`_family` in JSON).
- `ext-xver-modifier-2` reverses two extension slots. Both errors are
  reported. The registered definition supplies one modifier flag and the
  embedded R5 DeviceRequest field supplies the other.
- `sd-tslice-stated` declares a binding on a boolean choice slice.
  OctoFHIR reports the offending differential binding once. The pinned
  outcome reports three errors and offline Java reports twelve. A copied
  snapshot binding alone does not cause rejection.

With an embedded core release the validator uses R4 and R4B extension
metadata from the corresponding HL7 core packages. Regenerate the tables
with `python3 octofhir-fhirschema/scripts/extension_contexts.py`, optionally
passing local package cache roots. Explicitly registered extension definitions
take precedence. The validator follows local content references such as
`OperationDefinition.parameter.part` back to the declaring element.
Cross-version modifier inference is limited to direct fields with explicit
metadata in an available embedded source release. Unresolved contexts and
missing modifier flags on derived profiles are left undecided.

### Core Coding checks

The library runner enables `with_core_codings(release, true)` on both the
shared validator and per-case overlays. The library itself defaults to off.
Two R4 QuestionnaireResponses now report an incorrect display for the
`string` item type. Java additionally reports a ValueSet failure for each.
All four invalid codes in the R4 Contract now have separate diagnostics.

The [case-by-case audit](JAVA_GAPS_2026_12_15.md) pairs results with the
same 801 Java outcomes. No checks regressed or became unavailable.
Of the 63 remaining mismatches, 19 also disagree with the pinned HL7
verdict. The other 44 need investigation of the differing expectations
before changing the validator.

### Publication workgroups

The runner reads `for-publication` as a boolean or its string form. This
enables `validator.with_hl7_publication_workgroup(true)` for that entry.
The library defaults to off. For supported canonical resource types under
`http://hl7.org/fhir/`, this checks the presence of a root workgroup
extension. It does not validate workgroup codes or all publication rules.
ImplementationGuide metadata remains a separate policy.

The same CodeSystem passes ordinary validation and fails publication
validation without a workgroup. This gained one pinned verdict without
regressions or changes to skips. In a separate set of 104 synthetic R4
probes across 13 resource types, all matched Java on the presence or
absence of the specific `VALIDATION_HL7_WG_NEEDED` error. These probes
are outside both totals.

## Moving to the 15 December corpus

The [13 December baseline](https://github.com/octofhir/fhirschema-rs/commit/8056a9133ae196d02e6a548db8da76617019019f)
agreed on 832 of 920 checks (90.43%). We paired checks across the two
revisions by release, suite, step, name and file. All 920 OctoFHIR verdicts
and error counts stayed unchanged. All 151 skips remained. HL7 reduced the
expected error count for R4 `contract-binding-test` from five to four without
changing its rejection. No common expected verdict changed.

Five of seven new R5 verdicts agree. All three contained ValueSet imports
match on verdict and error count. An unknown local import now reports the
missing target at the import path in addition to the independent `dom-3`
failure. A contained ValueSet can reference a sibling in the same resource.
The check verifies existence only. Java also warns on a CodeSystem target.

Two of four new signature scenarios agree. OctoFHIR accepts both the
changed-title and nested patient notes examples that Java rejects. The
structural validator does not verify signatures.

The [historical Java comparisons](#separate-offline-java-comparison) below use
the 13 December inputs. Their 727 of 794 contextual and 590 of 773 isolated
results exclude the seven new checks. The fresh run above includes all seven.

## Boolean ValueSet filters

In both `compose.include` and `compose.exclude`, the `exists` operator and
equality on boolean properties require a literal `true` or `false`.
The validator recognizes the standard `inactive` and `notSelectable`
properties without a terminology service. A local CodeSystem property
declaration takes precedence when its version resolves unambiguously.

The R4 case `vs-bad-props.json` now fails for the invalid boolean literal
`1` on `notSelectable`. This matches the rejection in all three comparisons.
OctoFHIR reports one error, the pinned outcome reports three and the saved
Java run reports four. The remaining diagnostics involve SNOMED CT filters.
Contextual agreement rose to **727 of 794** and isolated agreement to
**590 of 773**, with no regressions or new skips.

## HL7 guide metadata

The runner enables `validator.with_hl7_guide_metadata_checks(true)`. The library
leaves this publication policy off by default. For ImplementationGuide URLs
under `http://hl7.org/fhir/` or `https://hl7.org/fhir/`, it checks for the
standards status and owning workgroup extensions at the resource root.
The policy checks presence only. It does not validate the codes.

The R4 guide in `ig-spdx.json` now agrees on rejection in all three comparisons.
Both R4 and R5 match the pinned error counts. The saved R4 Java result reports
an additional unresolved URL. Contextual agreement reached **726 of 794** and
isolated agreement **589 of 773**, with no regressions or new skips.

## SDC launch context

The four newly matching checks use the same R4 QuestionnaireResponse with
different launch inputs. A supplied Patient can disable an answered item.
A missing named file, a non-resource and a resource of the wrong type each
produce a context issue. All seven launch scenarios now match the pinned
verdicts and error counts. No check lost agreement or coverage.

The separate contextual Java run excludes these cases because of unsupported
package and launch settings. At that step agreement stayed at 725 of 794. The isolated run
without launch resources stayed at 588 of 773. Neither comparison starts
a new JVM.

## Extension contexts, contained bindings and supplements

Four R5 verdicts gained agreement with the pinned expectations. No previously
matching verdict changed in this run and there were no new skips.

Register original StructureDefinitions with `StructureInterfaces::register`
before conversion and pass the registry to `with_structure_interfaces`.
The runner does this for supporting profiles. The following checks use that
metadata without a terminology server.

- Resource-relative element contexts such as `Encounter.meta` constrain
  extension placement. `Resource.meta` permits Patient metadata. Paths reset
  at embedded resources and ignore array indexes and primitive underscores.
  A FHIRPath context or unresolved alternative leaves the result undecided.
- For a compliance claim, required bindings to explicit contained ValueSets
  are compared in their respective profile scopes. An extra code in the same
  system and version can disprove the claim. Filters, imports, exclusions,
  case-only differences and unresolved versions do not establish a conflict.

The supplement check always compares canonical URLs independently of version.
Both same-URL inputs match the pinned results and the isolated Java outcomes,
bringing isolated agreement to **588 of 773**. The saved contextual Java run
accepts `supplement-same-url.json` when the target includes a version. This
one lost match is intentional. The pinned test explicitly requires a distinct
canonical even when the supplement and its base have different versions.

## Inherited extension types and cohort summary reports

The FHIRPath model provider follows the base chain when looking up fields.
Five R4 Measures use `extension.valueCanonical` to reference a contained
Library. With `DomainResource.extension` visible, `dom-3` now recognizes
those references. All five resources pass as expected by the pinned suite.

The isolated Java comparison fell from 591 to **586 of 773**. Those same
five Measures had matched for different reasons. Without the supporting
packages, Java reports unresolved definitions and missing CQL libraries.
It reports no `dom-3` errors on these inputs. The contextual comparison
excludes the five checks because their package configuration is unsupported.

Use `validator.with_measure(measure_json)` to register a trusted Measure.
The runner registers only supporting Measures declared for the current case.
For pending or complete summary reports the validator checks for a score in
cohort groups. It respects group scoring overrides and skips unresolved
versions or ambiguous groups. This check does not evaluate CQL or calculate
scores. It gained two verdicts in both the pinned and contextual runs
(`measure-report-ihe.json` and `measure-report-ihe-r5.json`). No previously
matching verdict changed in either of those runs. Coverage stayed the same.

## Example URLs

The runner respects the manifest's `examples: false` option. Applications can
enable the same check with `validator.with_example_urls_allowed(false)`.
It flags HTTP(S) hosts under example.org, example.net, example.com and acme.com
in URI, URL and canonical primitives, Reference.reference and extension URLs.
It ignores ordinary text and domain names appearing only in a query or path.
The default remains permissive.

Two R4 verdicts gained agreement with no regressions or new skips. The
DocumentReference attachment now produces one error. The primitive extension
case produces one example URL error. Java also reports an unresolved extension.
At this stage the isolated run without case options stayed at 591 of 773.

## Typed embedded resources

A differential that restricts a resource slot to one concrete type can
constrain its children without repeating their definitions. For example,
`Patient.contained.name` inherits the array shape and HumanName type from
Practitioner. The embedded resource keeps its own structural checks, and
the evaluator receives the declared complex type for element invariants.

The R4 `contained-invariant-instance.json` check now passes with zero errors
in both the pinned and contextual comparisons. No other verdict changed.
The isolated comparison stayed at 591 of 773 at this stage.

## String and Markdown policies

The runner maps `security-checks` to the string tag check and
`noHtmlInMarkdown` to the optional CommonMark check. Each policy applies
only to its declared primitive type and defaults to off. The string check
covers only the tag-like text portion of the security option.

Three R4 verdicts gained agreement without regressions or new skips. The
strict CommonMark example produces six errors, matching the pinned HL7
count. The saved contextual Java run reports seven. The isolated comparison
did not supply the manifest policy flags and stayed at 591 of 773.

## Active-only ValueSets

With `LocalTerminology`, a simple ValueSet can include a complete CodeSystem
without enumerating its concepts. Set `compose.inactive` to `false` to exclude
concepts marked `inactive=true` or with status `retired` or `inactive`.
This also applies to explicit lists and ConceptMap scopes. Without a complete,
unambiguously resolved CodeSystem the validator does not infer inactivity.
A configured terminology service still takes precedence for required bindings.

Two R5 profile checks gained agreement (`inactive-ex-inactive.json` and
`inactive-ex-retired.json`). Each now produces one binding error. Java
reports two errors in each case. The isolated run stayed at 591 of 773.
No verdict lost agreement and no new checks were skipped.

## Global profiles, resource snapshots and search declarations

Four verdicts gained agreement with both the pinned expectations and the
saved contextual Java outcomes. No check lost agreement or coverage.
The isolated comparison gained one match (`capstmt.json`), reaching 591 of
773 with 506 matching error counts.

- `FhirValidator::with_implementation_guide` registers structural profiles
  from an explicitly supplied guide's `global` entries. Both checks for
  `conformsto-ig-bundle.json` now detect the missing Patient birth date.
  These results do not establish full FHIRPath `conformsTo()` support for
  guides. Profiles must be available locally through the schema provider.
- Resource specializations without a differential use their snapshot.
  The R5 `custom-resource.json` check now accepts the declared fields.
- With a core release selected, the validator compares system and resource
  search declarations against known core SearchParameter types. This catches
  the inconsistent declaration in `capstmt.json`.

## JSON source checks

Compared with [fe74203](https://github.com/octofhir/fhirschema-rs/commit/fe742039437939176640c278856d503f9b40b7f3),
`patient-duplicate.json` and `obs-decimal.json` now agree with the recorded
and contextual verdicts and error counts. Isolated agreement reached 590
of 773. No verdict regressed or changed skip status.

The library runner calls `validation::parse_resource_json(source, release)`
before model validation. It checks [unique object keys](https://hl7.org/fhir/R5/json.html)
after decoding escapes and counts digits in the original numeric tokens
for [R5](https://hl7.org/fhir/R5/datatypes.html#decimal) and R6. Source
errors report byte offsets. Passing an already parsed JSON value directly
to the validator cannot recover duplicate keys or discarded trailing zeros.
The external CLI mode still uses the external validator's own parser.

## Extension slicing and optional terminology

Compared with [f59a88f](https://github.com/octofhir/fhirschema-rs/commit/f59a88f13578b8c236365433aa497bedb15ad9a7),
the original Slice23 profile now fails on unknown direct fields in Extension
discriminators. Java also reports a slicing redefinition. Agreement improved
by one verdict on all three offline comparisons, reaching 588 of 773 on the
isolated set. No matching verdict regressed and no skip changed.

The offline reports above exclude external calls. To exercise the R4 adapter
separately, run the following test with fixed synthetic codes. Set `FHIR_TX_R4`
to override the default `https://tx.fhir.org/r4` endpoint.

```sh
cargo test -p octofhir-fhirschema --test questionnaire_terminology public_r4_answer_membership -- --ignored
```

In the library, enable coded answer checks with
`validator.with_questionnaire_terminology(service)`. The official runner's
`--terminology` flag enables both required bindings and answer checks.
With this flag the runner uses `https://tx.fhir.org/r4` for R4 and R4B and
`https://tx.fhir.org/r5` for R5 and R6. R4B and R6 use the nearest available
endpoint as a fallback. Supply `--terminology-server` to override the endpoint
for every release. Each release shares a client and cache across its cases.
The service sees
the ValueSet canonical, code and optional system. These can themselves be
sensitive. Use public servers only for data suitable for public disclosure.

The validator shares duplicate lookups within one response and preserves
each answer's location. Service failures produce warnings. Local fragments,
free text, unrestricted answers and codings with a system version stay local.
The current service interface cannot convey a separate code system version.
Membership does not verify the display label.

## Search parameters and reference answers

Compared with [75029f8](https://github.com/octofhir/fhirschema-rs/commit/75029f88b2e030be866c6fd5449c9562a19a7986),
agreement increased by 5 recorded verdicts and 5 contextual verdicts.
Isolated agreement reached 587 of 773. No previously matching verdict
regressed and skip counts stayed the same.

`FhirValidator::from_embedded` enables release-specific checks. For a
custom provider with a matching core model, use `.with_core_release(version)`.

- The validator checks `derivedFrom` type and base constraints for indexed
  core SearchParameters. Unknown parents and other versions are inconclusive.
  The index loads on first use. To regenerate the tables from HL7 core
  packages, run `python3 octofhir-fhirschema/scripts/search_parameters.py`.
- Active bases respect `version-specific-use` on each primitive. Expression
  checks cover direct fields and unions of those fields, including inherited
  elements. More complex FHIRPath expressions are left to an evaluator.
- A resolved Questionnaire allows the validator to flag unknown resource
  types in literal REST reference answers without fetching the target.

## Version-specific extension targets

Compared with [200ea69](https://github.com/octofhir/fhirschema-rs/commit/200ea6978e97ecf4a5a3684957f75686d5d60cd5),
the R4 and R5 DocumentReference examples under `version-specific-target/`
now agree with both recorded and contextual Java outcomes. All seven checks
in that group agree. Isolated agreement stayed at 583 of 773. No verdict regressed or changed skip status.

Use `StructureDefinition::from_json_for_version(value, release)` before
`translate` to apply [version-specific-use](https://hl7.org/fhir/extensions/StructureDefinition-version-specific-use.html)
to `targetProfile`. This preserves array positions while reading the parallel
primitive metadata. Plain Serde decoding discards that metadata. Both snapshot
and differential use the consuming model's major and minor release.

An extension's `valueReference.reference` can establish a type mismatch
without fetching the resource. The check requires a known resource type and
resolvable target profiles. Unknown targets and references without an
identifiable type remain inconclusive. This check alone cannot establish
conformance to the target profile's contents.

Development tools use [FHIRPath 0.5.13](https://crates.io/crates/octofhir-fhirpath/0.5.13)
for Bundle history and relative references scoped to the source REST base.

## Inherited constraints and slice identity

Compared with [f0e4e50](https://github.com/octofhir/fhirschema-rs/commit/f0e4e50c7df7670067da797436b1efd8a253fb49),
four more verdicts agree with the recorded expectations and saved contextual
Java outcomes. Isolated agreement rose from 580 to 583 of 773. The isolated
run lacks the base profile for `ext-derived.json`. No verdict regressed or
changed skip status.

- A direct Extension constraint fixes its root URL to its canonical URL.
  A derived profile keeps the inherited fixed URL. This catches
  `ext-derived.json` and both `ext-stds-status-{deprecated,normative}.json`
  cases. Java reports additional errors in these examples.
- In `obs-mz.json`, the element ID identifies a known choice variant but
  the path names a different field. These inherited checks cover top-level
  fields with a resolvable base.
- Separate regression tests exercise profile claims with multiple value or
  pattern discriminators. The comparison uses the full tuple of string
  values in path order. Partial and ambiguous keys remain inconclusive.

## Offline ValueSet filters and required bindings

Compared with [bff02ed](https://github.com/octofhir/fhirschema-rs/commit/bff02ed83e8369caa3d888db35f07a4212daae49),
three additional R4 verdicts agree with both the recorded expectations and
the contextual Java outcomes. The cases are `vs-filter-property-bad.json`,
`vs-filter-property-bad2.json` and `capstmt-format-profile.json`. No verdict
regressed or changed skip status. The isolated result remains 580 of 773.

Register the relevant CodeSystems and ValueSets with `LocalTerminology`.
No network requests or FHIRPath evaluator are required for these checks.

- In `compose.include` and `compose.exclude`, literal equality filters on
  properties declared as `Coding` accept `system#code` and
  `system|version#code`. The R4 compatibility form `system|code` also
  passes. Java warns about this legacy spelling in `fr-regulee-finess.json`.
  This check does not emit that warning. A registered complete target system
  can reject an unknown code. A fragment cannot prove absence.
- Without a configured terminology service, required bindings to explicitly
  enumerated code lists check primitive values, Coding, CodeableConcept and
  the concept in a CodeableReference. One matching coding suffices. A
  configured service keeps precedence. This does not expand filtered,
  imported or excluded sets and does not evaluate Quantity unit bindings.
- The local index is opt-in. The runner uses only the supporting resources
  declared for each test. An unmatched version leaves the lookup undecided.

## FHIRPath resource scope in Bundles

This comparison used [FHIRPath 613f25d](https://github.com/octofhir/fhirpath-rs/commit/613f25ddfccc862794c7590d2e560f8c10e81a3a).
The library continues to accept an evaluator from the host. Compared with
[63486f4](https://github.com/octofhir/fhirschema-rs/commit/63486f451910ec65d00219d65a90b48869807efc),
two more R4 inputs agree on both the pinned and contextual comparisons.
There were no lost verdicts or changed skips.

- `bundle-resolve-deep.json` resolves the Observation's fragment inside the
  entry containing the device. Another entry can reuse the same local ID.
- `bundle-invariant-instance.json` evaluates the invariant on the entry
  resource with the Bundle as its owner. Child constraints enter the nested
  resource scope while keeping the original root.
- `contained-invariant-instance.json` still fails. Its error count fell
  from five to four. Complex child types and profile overlays remain a gap.
- The wrong XHTML namespace in `list-xhtml-wrongns1.json` still fails.
  The evaluator additionally reports `txt-1` and `txt-2`, increasing the
  error count from three to five. On the isolated comparison verdicts
  remain at 580 of 773 while exact error counts fell from 499 to 498.

## Local code systems and mapping scopes

Compared with [e2eb796](https://github.com/octofhir/fhirschema-rs/commit/e2eb7965d8e5f657055da46a8982c3ae5cba970f),
six additional verdicts agree with both the recorded expectations and the
saved Java outcomes with supporting resources. No agreement was lost or
skip status changed. Without supporting files the separate isolated comparison
remains at 580 of 773. The six changes are the three R4 supplement examples,
an unknown code in `cs-filter-bad.json` and scope violations in `cm.json` and
`cm-target-scope.json`.

To opt in outside the runner, create a `LocalTerminology` per release,
call `register(&definition)` for each trusted CodeSystem and ValueSet, and
pass the shared index to `validator.with_local_terminology(Arc::new(index))`.
The compiler now distinguishes `CompiledTypeInfo::Coding` from other complex
types. Downstream exhaustive matches must handle that variant.

- A Coding cannot use a supplement as its system. Only complete local systems
  without reserved code spaces can establish that a code is missing. The
  index includes nested codes and honors explicit case sensitivity.
- R4 and R5 mapping groups resolve source and target scopes independently.
  Checks use direct concept lists only. Filters, imports, expansions,
  exclusions and unresolved versions leave membership undecided.
- An unversioned URL with multiple registered versions remains ambiguous.
  These checks run offline. The report's `terminology` flag controls the
  separate remote binding service.

## Canonical targets in StructureDefinitions

Compared with [c65c11f](https://github.com/octofhir/fhirschema-rs/commit/c65c11f1d3d335a0115c2da4279bd492d5278529),
three additional R5 checks agreed without losing any agreements or changing
skip status. All five pinned interface cases now agree. Four have comparable
local Java outcomes. The fifth depends on an external package, so its target
remains unresolved in the default run.

The validator checks each `targetProfile` declared on a `canonical` type.
It follows constraints to their base and examines all declared interfaces.
One path to `CanonicalResource` is enough. A closed cycle without such a
path fails. An unavailable definition or version leaves the result undecided.
The unrestricted core `Resource` target remains valid. The traversal stops
after 32 distinct references and leaves deeper unresolved paths undecided.

The R5 core list comes from `structuredefinition-implements` in
`hl7.fhir.r5.core#5.0.0`. It includes the 36 specializations that reach
`CanonicalResource` directly or through `MetadataResource`. Checking for a
field named `url` would misclassify both Device and MedicationKnowledge.
For custom interfaces, call `StructureInterfaces::register` on each original
StructureDefinition before translation and pass the registry to
`FhirValidator::with_structure_interfaces`. The runner does this per case.

### Separate R5 canonical target probes

These synthetic probes exercise one rule on a Library profile. They do not
measure validation of instances of the target types. They do not contribute
to either the 920 pinned checks or the 794 saved Java comparisons.

A fresh offline Java 7.0.4 run checked one Library profile for each of the
162 R5 core resource specializations. Each profile narrowed the canonical
target of `Library.relatedArtifact.resource` to one type. Agreement rose from
38 to **162 of 162** verdicts, with matching error counts. Java accepted the
36 implementers, `CanonicalResource` itself and the unrestricted `Resource`
target. It rejected the other 124 types.

Another 31 probes covered custom interfaces, cycles, versioned references
and other boundary cases. They overlap with 18 of the unversioned target
types above. Agreement rose from 16 to 30 of 31, with 28 matching error
counts. When a custom resource implements an unavailable interface, Java
rejects that target. The offline check cannot rule out a path through the
missing interface and leaves the claim undecided.

## Questionnaire derivation and repeated timing events

Compared with [134b4f9](https://github.com/octofhir/fhirschema-rs/commit/134b4f96dd19d98261b6de4a8a17fe79516abf02),
three more checks agreed. No agreement was lost and no skip status changed.

- Both R5 derived Questionnaires now fail validation when the parent form is
  available. For an explicit `questionnaire-derivationType` coding, the validator
  compares nested item identifiers, types, cardinalities and literal options.
  The `compliesWith` form must preserve item order and can restrict answers.
  An `extends` form must still accept the parent's answers and can offer more.
  These are partial checks. They do not resolve imported answer sets or prove
  conditional requirements. They skip unresolved parents and `inspiredBy`.
- The R4 care plan now passes. In R4 and R4B, the original core `tim-9`
  expression used a singleton operator on the repeating `Timing.repeat.when`
  field. Compilation substitutes the R5 per-event check only for the unchanged
  core expression. With an offset, at least one event is required and none
  can be `C`, `CM`, `CD` or `CV`.

A separate comparison used 62 synthetic examples and fresh Java 7.0.4
outcomes. Agreement on timing rose from 10 to 14 of 14 across R4 and R4B.
On the R5 Questionnaire examples it fell from 34 to 33 of 48, with nine
gains and ten losses. For example, Java accepted a form omitting a required
parent item and rejected an extension that added an answer option. The
validator follows the direction defined in the
[derivation code system](https://hl7.org/fhir/extensions/5.3.0/CodeSystem-questionnaire-derivationType.html)
from `hl7.fhir.uv.extensions#5.3.0`. On the pinned `q-derived-extends.json`
example both validators reject the form, with eight local errors and ten
Java errors. The synthetic examples are outside the pinned totals.

## Narrative XHTML

Compared with [638e03c](https://github.com/octofhir/fhirschema-rs/commit/638e03c3a2a7cb70b7e544c0f5a37ff07e6d5dfb),
agreement rose from 767 to 772. No check lost agreement or changed skip status.

The offline validator requires a single div in the XHTML namespace. It accepts
predefined XML entities and numeric character references. It rejects document
type declarations, scripts, event handlers and active scripting schemes in URL
attributes. Link checks use the decoded attribute value. A local fragment must
resolve to an anchor within the same narrative, including forward links and
UTF-8 percent escapes. No link is fetched.

These checks run without a FHIRPath evaluator. They cover a subset of the
narrative rules. Applications displaying untrusted content still need their
own HTML sanitization.

A separate local probe ran 37 synthetic narratives against Java 7.0.4 for
each of R4 and R5. Agreement rose from 34 to 62 of 74, with 32 gains and four
lost agreements. The local Java run accepted two sibling root elements and a
mixed-case script URL in each release. The structural validator rejects both.
These probes are outside the pinned HL7 totals.

## Offline terminology checks

Compared with [955fb90](https://github.com/octofhir/fhirschema-rs/commit/955fb903afb427b896d0c09e78cc16c8e2836190),
four more R4 cases agreed. No agreement was lost and no check changed skip status.

- `CodeSystem` checks duplicate property codes and URIs. A concept property
  must use the declared value type, including in nested concepts. The
  `cs-bad-props.json` verdict now agrees, though Java reports seven errors
  and the local declaration checks report four.
- `ValueSet` checks `cqf-expression` on filter values in both `compose.include`
  and `compose.exclude`. Parameter names are scoped to the current ValueSet.
  The expression must use `text/fhirpath`. With a FHIRPath evaluator configured,
  the validator also checks syntax without running the expression.

## Profile compliance

Compared with [a21bd88](https://github.com/octofhir/fhirschema-rs/commit/a21bd885995dff9aa533bad39d3ef41007b6916c),
agreement rose from 752 to 763. No check lost agreement or changed skip status.
All 11 improvements are R5 StructureDefinition resources. They count as base
validation because the runner validates the profile definition itself.

The validator resolves `structuredefinition-compliesWithProfile` through the
configured schema provider. It compares inherited cardinalities, required
invariant expressions, binding strengths, fixed values and patterns. It also
checks closed slicing and matches simple string discriminators by value,
so equivalent slices can have different names. Unresolved bases and ambiguous
discriminators do not establish a conflict.

Agreement on the [26 profile claims](https://github.com/FHIR/fhir-test-cases/tree/c5875b72e3fdd4c9a80d6faebf8506849e33bce0/validator/compliesWith)
rose from 13 to 24 and then to 25 with explicit contained ValueSets.
One difference remains. The validator permits a closed set of slices to
omit an optional slice where the recorded Java outcome rejects the claim.

## Separate offline Java comparison

These changes were checked against saved OperationOutcomes from a local
Java validator 7.0.4 run (`26ac5363b325`, `-no-http-access -tx n/a
-allow-example-urls=true`). The local run used available supporting resources,
profiles and supported case options. Of the 920 checks on 13 December, 116 required
unsupported configurations and 10 produced no usable Java outcome. For the
remaining 794, agreement rose from 658 to 669 after the profile checks, to 673
after the terminology checks, to 678 after the XHTML checks, to 681 after the
Questionnaire and Timing changes, to 684 after checking canonical targets,
to 690 after resolving local codes and scopes, to 692 with the updated
FHIRPath engine, to 695 with local filters and required bindings, to
699 after checking inherited constraints and choice paths, to 701 after
checking version-specific targets and to 706 with search parameter
and reference answer checks, to 707 after checking extension slicing, to 709
after checking the JSON source, to 713 after the guide, snapshot and search
declaration checks, to 715 with active-only bindings, to 718 with the markup
policies, to 719 with typed embedded resource overlays, to 721 with the
example URL policy, to 723 after checking cohort summaries and to 725
after the context, binding and supplement checks and to 726 after the
HL7 guide metadata checks. Boolean filters brought agreement to **727**.
Error counts matched on 646. These results are separate from the pinned HL7
expectations used by `just official-fhir-runner`.

## Moving to the 13 December corpus

At [94a322f](https://github.com/octofhir/fhirschema-rs/commit/94a322fa655e0875a9e50056cb28b3d498f67e1a),
**741 of 920** compared checks agreed (80.54%). Error counts matched on 650.

The final run on the [10 December inputs](https://github.com/FHIR/fhir-test-cases/tree/bde5d07950c72143c025919be776c4b2938649f4/validator)
agreed on **721 of 888**. All those verdicts, Java expectations and the
151 prior skips were unchanged on the new inputs. Of 32 additional comparisons,
20 agreed. Eleven new disagreements concern JAdES signatures and one concerns
a ValueSet expansion display. The structural validator does not verify digital signatures.
Compare reports with the same corpus revision when measuring a code change.

## What changed on the 10 December inputs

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
This brought agreement to 634/888. The next 25 corrections brought the
Questionnaire suite from 59 to 84 agreements out of 100. None of the previously
matching verdicts changed to a disagreement. The same 151 checks were skipped.

The next four corrections came from element bounds. Seven more came from
recursive content references, including a pair of mutually referring profiles.
All eleven changed verdicts now match the manifest. The compared and skipped
sets stayed the same.

From [670 agreements](https://github.com/octofhir/fhirschema-rs/commit/8e6f29e48baefaed08c6686f87ca3c735a3862b9)
to 706, 39 checks gained agreement and three lost it. All 888 executed checks
and all 151 skipped checks kept their status as executed or skipped. The three
new disagreements are `sig-bundle.json`, `sig-xhtml-example` and
`parameters-reference-bad`. Earlier runs rejected embedded resources for
having contained resources of their own. That restriction applies to
`DomainResource.contained`. Removing the false positives exposed differences
in extension availability, terminology checks and reference resolution.

From [706 agreements](https://github.com/octofhir/fhirschema-rs/commit/adf60028b6c073ddfefd8981da2a83def0cf8923)
to 710, four more checks agreed and none regressed or changed skip status.
A reslice now contributes to the cardinalities of all its ancestors. A
Bundle entry selected by type also checks its structural profile's direct
reference targets. When a reference allows only bundled aggregation,
a supplied reference must resolve in that Bundle. An optional reference
can still be absent.

The next 11 agreements came from validating StructureDefinitions themselves.
The validator checks the sum of sibling minima, conflicting child cardinalities,
inverted bounds of comparable types and invalid contentReferenceProfile targets
in both snapshots and differentials. Together with the four improvements above,
this produced 15 additional agreements since 706, with no new disagreements.

## Embedded resources, identities and slicing

A Bundle entry or Parameters argument can have its own contained resources.
The structural walk validates their fields against the embedded type.
Duplicate contained ids are checked within each owner. For
[document Bundles](https://hl7.org/fhir/R4/documents.html), required literal
Composition targets are looked up locally by full URL and version, including
nested sections. A relative reference needs a matching REST base.
The [fullUrl rules](https://hl7.org/fhir/R4/bundle-definitions.html#Bundle.entry.fullUrl)
allow opaque absolute addresses. The local lookup makes no HTTP requests.

A derived profile keeps the base slices and their discriminators.
The validator checks `openAtEnd` and distinguishes
[complex fixed values from patterns](https://hl7.org/fhir/R5/elementdefinition-definitions.html#ElementDefinition.fixed_x_).
For [resource slicing](https://hl7.org/fhir/R5/profiling.html#slicing),
`$this` and `resource` can discriminate by embedded type or registered
structural profiles. Profile checks can follow a direct, locally resolvable
reference in a Bundle by one hop. They do not evaluate every nested FHIRPath
invariant or consult external terminology to classify a slice.

## Primitive fields

The embedded model distinguishes logical [resource ids](https://hl7.org/fhir/R4/datatypes.html#id)
from [element ids](https://hl7.org/fhir/R4B/element-definitions.html#Element.id).
String limits count Unicode characters. Null slots in
[parallel primitive arrays](https://hl7.org/fhir/R4/json.html#primitive)
need a corresponding value or primitive metadata at the same position.

## Element bounds and recursive profiles

The validator applies inclusive [minimum and maximum values](https://hl7.org/fhir/R5/elementdefinition-definitions.html#ElementDefinition.minValue_x_)
on comparable primitives and quantities. It counts Unicode characters for
`maxLength`. Relative duration bounds on dates depend on the validation date.

A recursive element keeps the cardinality of the referring site. Child rules
and invariants follow the referenced definition at each occurrence. The
[contentReferenceProfile extension](https://build.fhir.org/ig/HL7/fhir-extensions/StructureDefinition-contentReferenceProfile.html)
uses only registered definitions. An unresolved target, a different requested
version or the wrong root type produces a diagnostic when the site occurs.
The validator never fetches a URL from the resource to resolve these links.

## Questionnaire answers

The runner enables the library’s optional `ucum` feature. It uses
`octofhir-ucum` with platform math and no command-line or search dependencies.
Different UCUM codes in SDC quantity bounds are converted into the bound's units.
Without the feature, only like codes are compared numerically. Display labels
alone do not establish a unit. A bound lacking comparable coded units raises an
issue. A quantity carrying a comparator does not represent a single point
and is left out of numeric range checks.

For a trusted form, use `validate_with_launch_context` to supply resources by
the names declared in SDC launchContext. The caller resolves the inputs.
Omit names that are unavailable, or pass JSON null to indicate an explicit
load failure. Undeclared names are ignored. The validator passes named
resources only to this response's enableWhenExpression checks.

With a configured evaluator, the FHIRPath focus is the response. Only an
explicit false disables an item. Enable `QrStrictness::disabled_answered`
to report answers on disabled items. Expressions run once per question
definition, so this covers launch-based conditions shared across repetitions.
It does not supply a separate expression focus per repeated answer.

Each repeated group and each answer provides a separate scope for child questions.
The nearest enclosing answer scope takes precedence for `enableWhen`.
Incomplete responses can omit required answers while `in-progress`.
[R4 que-12](https://hl7.org/fhir/R4/questionnaire-definitions.html#Questionnaire.item.enableBehavior)
has a discrepancy between the prose and expression. For the original R4 core
rule only, schema compilation applies the [R4B threshold](https://hl7.org/fhir/R4B/questionnaire-definitions.html#Questionnaire.item.enableBehavior)
of more than one condition. The source StructureDefinition stays unchanged.

The validator checks explicit answer options, exclusive choices and fully
enumerated contained ValueSets. Filtered or external sets require a terminology
service for a membership decision. Only regular expressions supported by the
Rust regex engine within the size limit are evaluated. `maxDecimalPlaces`
uses the numeric value available after JSON parsing, which can lose trailing zeros.
Partial dates overlapping a bound are indeterminate. For example, the runner
does not reject June 30 solely because the maximum is specified as June.

## Local performance

`just validation-lab` runs 5,000 iterations over 12 local fixtures with FHIRPath
enabled. A single in-process validator awaits each validation sequentially.
The benchmark excludes startup, downloads and report writing. See
[Validation Lab](VALIDATION_LAB.md) for separate live Java comparisons.

At the earlier baseline `c9c1489`, on an Apple M1 with macOS 26.5 and Rust 1.100.0, three release runs after
compilation finished measured 31,723, 36,069 and 33,949 validations per second.
The median was **33,949 validations/s** over 60,000 validations per run. The
fixtures are the R4 resources in `octofhir-fhirschema/tests/fixtures/r4`.
This is a baseline for this small workload. Concurrent builds affected earlier
measurements, so the samples cannot establish a speedup.

A paired release run compared `134b4f9` with the Questionnaire and Timing
changes above. The order alternated across four pairs. All 12 fixtures
retained their verdicts and error counts in all eight runs.

| Build | Validations/s in each run | Median validations/s |
| --- | --- | ---: |
| `134b4f9` | 33,607, 29,301, 31,805, 33,878 | 32,706 |
| Updated | 33,123, 32,634, 33,460, 33,478 | 33,291 |

These figures measure the general validation loop on the local R4 fixtures.
The set does not exercise R5 Questionnaire derivations. Other workloads
shared this machine, so the difference between medians is descriptive only.
