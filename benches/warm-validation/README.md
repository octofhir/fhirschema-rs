# Warm R4 validation from JSON bytes

The two workers read the same 12 files from
[the repository's R4 fixtures](../../octofhir-fhirschema/tests/fixtures/r4)
in sorted order. The inputs are tiny (32–671 bytes, 3,196 bytes total).
This experiment measures repeated parsing and validation of this corpus on
one machine. The validators agreed on 11 of the 12 pass/fail verdicts.

## Results

Recorded 2026-12-14 on Apple M1, macOS 26.5, rustc 1.100.0 and OpenJDK
22.0.1. The Rust worker used the library at
[38672b4](https://github.com/octofhir/fhirschema-rs/commit/38672b408a41962dfaf0ce7e4bc88946ad44e3ee).

| Input set | Timed validations per worker | FHIRSchema µs/resource | HL7 Java µs/resource | Paired Java/Rust time, median (range) |
| --- | ---: | ---: | ---: | ---: |
| All 12 files | 14,400 | 36.56 | 363.08 | 10.28× (6.76–15.61×) |
| 11 matching verdicts | 13,200 | 32.53 | 275.30 | 8.15× (7.39–10.68×) |

The [previous run](https://github.com/octofhir/fhirschema-rs/tree/e2eb7965d8e5f657055da46a8982c3ae5cba970f/benches/warm-validation)
used the same 12 input files and workers. It recorded 35.90 µs in Rust and
417.63 µs in Java per resource on that full corpus. The matching subset grew
from 10 to 11 after the Bundle fix. Its timings cover different work and
cannot be used to measure a speed change.

**Host load was substantial.** During this run two background WebKit processes
each used roughly one CPU core. The ranges above show the variation across
pairs. Changes in machine load and the validator code between runs prevent
attributing the timing difference to the Bundle check in isolation.

[Raw observations](results.json) include input digests, package versions,
error counts in manifest order and every batch duration in nanoseconds.
The time per resource is the median batch time divided by its validation
count. Throughput uses the same median. The ratio is the median of the
twelve paired Java/Rust batch times. These are aggregate rates on reused
inputs. They do not measure individual request latency or server throughput.

## Verdicts

Both workers rejected the four files under `base/invalid`, two files
containing an unrecognized `_comment` property and `bundle_with_entries.json`.
Each now reports both invalid UUIDs in the Bundle entry URLs, `urn:uuid:patient-1`
and `urn:uuid:observation-1`. Both accepted four other files.

The remaining disagreement is `observation_simple.json`. FHIRSchema accepted
the resource against Observation. The HL7 validator inferred the R4 bodyweight
profile from LOINC 29463-7 and reported the missing category, its VSCat slice
and effective[x].

The second run takes **every** input with a matching pass/fail verdict
from the first run and starts two fresh processes. This removes only the
Observation above. Agreement does not imply
identical diagnostics or rule coverage. For example, `patient_wrong_type.json`
produced two errors in Rust and four in Java. The US Core example declares
a profile, but this experiment does not install US Core or test IG conformance.

## Timing boundary

- The Rust release worker reuses one `FhirValidator` with embedded R4 schemas
  and FHIRPath enabled. It parses each input with `serde_json`, selects its
  `resourceType` and validates on the current thread.
- The HL7 CLI initializes an offline R4 engine. Its worker reuses one
  `InstanceValidator`, passes a fresh byte stream and counts ERROR and FATAL
  messages. Before timing, each verdict must match the higher-level
  `ValidationEngine` `OperationOutcome`. The timed path avoids constructing a
  new `InstanceValidator` and formatting an `OperationOutcome` on each call.
- The workers preload the same unmodified JSON bytes. Neither worker
  reuses parsed resources. Both produce their native diagnostics and check
  each error count against their own preflight on every iteration. Their
  built-in caches remain enabled. No external terminology service is used.
- Each process runs sequentially for 10 warmup batches and 12 timed
  batches. Each batch makes 100 complete sweeps. Java goes first on odd
  batches, Rust first on even ones. Only one worker processes requests at
  a time. Each worker times its own batch with a monotonic clock, excluding
  startup, schema and file loading, preflight, IPC and output.
- JVM compilation and garbage collection can continue during measurement.
  This is a single run per corpus on an ordinary host with no CPU pinning.

## Reproduction

Run at the workspace root with Python 3.11+, a Rust toolchain with the
locked dependencies cached, a JDK (tested on 22.0.1), and the HL7 validator
7.0.4 CLI JAR. The runner checks its SHA-256. Use an offline validator home
that has the packages shown in `full.java_packages` in `results.json` under
`.fhir/packages`. Use a dedicated cache with the same versions. The CLI
may log blocked registry checks before falling back to the local packages.

~~~sh
export HL7_VALIDATOR_JAR=/path/to/validator_cli.jar
export HL7_VALIDATOR_HOME=/path/to/offline/home
export CARGO_TARGET_DIR="$PWD/target"
CARGO_INCREMENTAL=0 cargo build --locked --offline --release -j2 \
  -p octofhir-fhirschema-devtools --bin warm-validation
python3 benches/warm-validation/run.py
~~~

Results and preflight logs are written to `target/warm-validation`. Rebuild
after changing Rust sources. The recorded Rust revision defaults to HEAD.
If reusing a previously built binary, set `RUST_SOURCE_REV` to its build commit.
