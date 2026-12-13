# Warm R4 validation from JSON bytes

The two workers read the same 12 files from
[the repository's R4 fixtures](../../octofhir-fhirschema/tests/fixtures/r4)
in sorted order. The inputs are tiny (32–671 bytes, 3,196 bytes total).
This experiment measures repeated parsing and validation of this corpus on
one machine. Rule coverage differs, including two verdicts.

## Results

Recorded 2026-12-13 on Apple M1, macOS 26.5, rustc 1.100.0 and OpenJDK
22.0.1. The Rust worker used the library at
[c65c11f](https://github.com/octofhir/fhirschema-rs/commit/c65c11f1d3d335a0115c2da4279bd492d5278529).

| Input set | Timed validations per worker | FHIRSchema µs/resource | HL7 Java µs/resource | Paired Java/Rust time, median (range) |
| --- | ---: | ---: | ---: | ---: |
| All 12 files | 14,400 | 35.90 | 417.63 | 11.46× (7.35–15.62×) |
| 10 matching verdicts | 12,000 | 33.09 | 273.73 | 7.54× (5.16–11.19×) |

**Host load was substantial.** During the run a process sample showed two
background WebKit workers each using roughly one CPU core, plus a system
compiler service using most of another. The wide ranges above show how much
individual pairs varied. Repeat on an idle host before using these numbers
for capacity estimates.

[Raw observations](results.json) include input digests, package versions,
error counts in manifest order and every batch duration in nanoseconds.
The time per resource is the median batch time divided by its validation
count. Throughput uses the same median. The ratio is the median of the
twelve paired Java/Rust batch times. These are aggregate rates on reused
inputs. They do not measure individual request latency or server throughput.

## Verdicts

Both workers rejected the four files under `base/invalid` and two files
containing an unrecognized `_comment` property. Both accepted four others.
They disagreed on the following two files.

| File | FHIRSchema | HL7 validator 7.0.4 |
| --- | --- | --- |
| `observation_simple.json` | Accepted against Observation | Applied the R4 bodyweight profile for LOINC 29463-7. Reported missing category, its VSCat slice and effective[x]. |
| `bundle_with_entries.json` | Accepted against Bundle | Rejected both `fullUrl` values. The suffixes `patient-1` and `observation-1` are invalid UUIDs. |

The second run takes **every** input with a matching pass/fail verdict
from the first run and starts two fresh processes. This removes the Bundle
and one Observation, changing the workload. Agreement does not imply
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
