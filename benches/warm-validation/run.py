"""Offline, sequential R4 benchmark. Run at the repository root after cargo build."""
import hashlib
import json
import os
import platform
import subprocess as sp
import sys
from contextlib import ExitStack, contextmanager
from datetime import date
from pathlib import Path
from statistics import median
from time import perf_counter_ns

FIXTURES = Path("octofhir-fhirschema/tests/fixtures/r4")
OUTPUT = Path("target/warm-validation")
VERSION = "7.0.10"
JAR_SHA = "ffbde7e60e6a949a0bc6f73461732f06f47fad96e2df13bd95094c83e5143e37"
JVM = ["-Xmx1400m", "-XX:ActiveProcessorCount=2"]
CLI = ["-version", "4.0.1", "-no-http-access", "-tx", "n/a", "-allow-example-urls=true"]
WARMUP, ROUNDS, PASSES = 10, 12, 100


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def command(*args):
    return sp.check_output(args, text=True, stderr=sp.STDOUT).strip()


@contextmanager
def worker(args):
    process = sp.Popen(args, text=True, stdin=sp.PIPE, stdout=sp.PIPE, stderr=sp.STDOUT)
    try:
        yield process
        process.stdin.close()
        for line in process.stdout:
            print(line.strip(), file=sys.stderr)
        if process.wait() != 0:
            raise RuntimeError(f"{args[0]} returned {process.returncode}")
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()


def read_batch(process, log):
    for line in process.stdout:
        if line.startswith("BENCH "):
            _, ns, counts = line.split(maxsplit=2)
            return int(ns), json.loads(counts)
        log.write(line)
        log.flush()
    raise RuntimeError(f"Worker exited early. Inspect {log.name}")


def measure(label, files, jar, home, passes=PASSES):
    manifest = OUTPUT / f"{label}.txt"
    manifest.write_text("".join(f"{path}\n" for path in files))
    java = [
        "java", *JVM, f"-Duser.home={home}", f"-Djava.io.tmpdir={(OUTPUT / 'tmp').resolve()}",
        f"-Dmanifest={manifest}", "-cp", f"{OUTPUT / 'classes'}{os.pathsep}{jar}",
        "WarmValidation", FIXTURES, *CLI,
    ]
    rust = ["target/release/warm-validation", manifest]
    log_path = OUTPUT / f"{label}.log"
    counts, batches = {}, []
    processes, startup, rss = {}, {}, {}
    with log_path.open("w") as log, ExitStack() as stack:
        for name, args in (("java", java), ("rust", rust)):
            start = perf_counter_ns()
            proc = processes[name] = stack.enter_context(worker(args))
            elapsed, errors = read_batch(proc, log)
            startup[name] = perf_counter_ns() - start
            if elapsed != 0 or len(errors) != len(files):
                raise RuntimeError(f"{name} failed preflight")
            counts[name] = errors
        print(label, counts, flush=True)
        for i in range(WARMUP + (100 if passes == 1 else ROUNDS)):
            sample = {}
            for name in (["java", "rust"] if i % 2 == 0 else ["rust", "java"]):
                proc = processes[name]
                proc.stdin.write(f"{PASSES if i < WARMUP else passes}\n")
                proc.stdin.flush()
                elapsed, errors = read_batch(proc, log)
                if elapsed <= 0 or errors != counts[name]:
                    raise RuntimeError(f"{name} unstable at batch {i}")
                sample[name] = elapsed
            batches.append(sample)
            print(label, i + 1, sample, flush=True)

        if sys.platform in ("darwin", "linux"):
            for name, proc in processes.items():
                rss[name] = int(command("ps", "-o", "rss=", "-p", str(proc.pid)))

    lines = log_path.read_text().splitlines()
    packages = next(line.split("Package Summary: [")[1].split("]")[0].split(", ")
                    for line in lines if "Package Summary: [" in line)
    if "hl7.fhir.r4.core#4.0.1" not in packages:
        raise RuntimeError("Required R4 definitions were not loaded")
    timed = batches[WARMUP:]
    summary = {}
    for name in counts:
        durations = [sample[name] for sample in timed]
        ns = median(durations)
        summary[name] = {
            "median_ms_per_sweep": round(ns / passes / 1e6, 4),
            "median_us_per_resource": round(ns / passes / len(files) / 1e3, 3),
            "resources_per_second": round(passes * len(files) * 1e9 / ns, 1),
        }
    return {
        "passes_per_batch": passes,
        "paths": [str(f.relative_to(FIXTURES)) for f in files],
        "java_packages": packages,
        "spawn_to_preflight_ns": startup,
        "post_batch_rss_kib": rss,
        "error_counts": counts,
        "warmup_passes_per_batch": PASSES,
        "warmup_ns": batches[:WARMUP],
        "timed_ns": timed,
        "summary": summary,
        "median_paired_java_over_rust": round(median(b["java"] / b["rust"] for b in timed), 3),
    }


def main():
    jar = Path(os.environ["HL7_VALIDATOR_JAR"])
    home = Path(os.environ.get("HL7_VALIDATOR_HOME", Path.home())).resolve()
    if digest(jar) != JAR_SHA:
        raise SystemExit(f"Expected HL7 validator {VERSION} with SHA-256 {JAR_SHA}")
    if not (home / ".fhir/packages/hl7.fhir.r4.core#4.0.1").is_dir():
        raise SystemExit("Provide HL7_VALIDATOR_HOME containing the offline .fhir/packages cache")
    files = sorted(FIXTURES.rglob("*.json"))
    if len(files) != 12:
        raise SystemExit("Review the benchmark before changing the 12-file corpus")
    for subdir in ("tmp", "classes"):
        (OUTPUT / subdir).mkdir(parents=True, exist_ok=True)
    sp.run(["javac", "-proc:none", "-cp", jar, "-d", OUTPUT / "classes",
            Path(__file__).with_name("WarmValidation.java")], check=True)

    report = {
        "date": date.today().isoformat(),
        "platform": platform.platform(),
        "cpu": command("sysctl", "-n", "machdep.cpu.brand_string") if sys.platform == "darwin"
               else platform.machine(),
        "rust_source": command("git", "rev-parse", os.environ.get("RUST_SOURCE_REV", "HEAD")),
        "rustc": command("rustc", "-V"),
        "worker_sha256": {
            "rust": digest(Path("octofhir-fhirschema-devtools/src/bin/warm-validation.rs")),
            "java": digest(Path(__file__).with_name("WarmValidation.java")),
        },
        "java": command("java", "-version").splitlines(),
        "hl7_validator": VERSION, "jar_sha256": JAR_SHA, "jvm": JVM, "cli": CLI,
        "passes_per_batch": PASSES,
        "sha256": {str(f.relative_to(FIXTURES)): digest(f) for f in files},
    }
    full = measure("full", files, jar, home)
    report["full"] = full
    counts = full["error_counts"]
    matched = [i for i in range(len(files)) if bool(counts["java"][i]) == bool(counts["rust"][i])]
    report["matching_verdicts"] = len(matched)
    if 0 < len(matched) < len(files):
        subset = measure("matched", [files[i] for i in matched], jar, home)
        if subset["java_packages"] != full["java_packages"]:
            raise RuntimeError("Offline packages changed between runs")
        for name, errors in counts.items():
            if [errors[i] for i in matched] != subset["error_counts"][name]:
                raise RuntimeError("Verdicts changed between runs")
        report["matched"] = subset
    # One request per batch isolates service time from the multi-file sweeps.
    patient = next(f for f in files if f.name == "patient_simple.json")
    report["single_patient"] = measure("single_patient", [patient], jar, home, passes=1)
    for path in files:
        if digest(path) != report["sha256"][str(path.relative_to(FIXTURES))]:
            raise RuntimeError(f"Input changed during benchmark: {path}")
    result = OUTPUT / "results.json"
    result.write_text(json.dumps(report, indent=2) + "\n")
    print(f"Results saved to {result}")


if __name__ == "__main__":
    main()
