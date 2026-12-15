"""Build compact lookup tables from HL7 FHIR core packages (CC0).

Run with Python 3 from any directory. Reads the local FHIR cache first.
Only the canonical suffix, search type and base resource names are retained.
"""
import io
import json
from pathlib import Path
import subprocess
import tarfile

OUTPUT = Path(__file__).resolve().parents[1] / "precompiled_schemas"
PREFIX = "http://hl7.org/fhir/SearchParameter/"
RELEASES = {"r4": "4.0.1", "r4b": "4.3.0", "r5": "5.0.0", "r6": "6.0.0-ballot5"}


def parameters(package, version):
    cache = Path.home() / ".fhir/packages" / f"{package}#{version}" / "package"
    if (cache / "package.json").exists():
        for path in cache.glob("SearchParameter-*.json"):
            yield json.loads(path.read_bytes())
        return
    data = subprocess.check_output(
        ["curl", "-fsSL", "--max-time", "60", f"https://packages.fhir.org/{package}/{version}"]
    )
    with tarfile.open(fileobj=io.BytesIO(data), mode="r:gz") as archive:
        for entry in archive:
            if entry.isfile() and entry.name.startswith("package/SearchParameter-") and entry.name.endswith(".json"):
                yield json.load(archive.extractfile(entry))


for release, version in RELEASES.items():
    rows = {}
    for sp in parameters(f"hl7.fhir.{release}.core", version):
        if not sp.get("base") or sp["resourceType"] != "SearchParameter" or not sp["url"].startswith(PREFIX) or sp.get("version") != version:
            continue
        key = sp["url"][len(PREFIX):]
        row = "\t".join((key, sp["type"], ",".join(sorted(sp["base"]))))
        if rows.setdefault(key, row) != row:
            raise ValueError(f"Conflicting search parameters for {key}")
    if len(rows) < 1000:
        raise ValueError(f"Incomplete {release} search parameter package")
    (OUTPUT / f"{release}_search.tsv").write_text("".join(rows[k] + "\n" for k in sorted(rows)))
    print(release, len(rows))
