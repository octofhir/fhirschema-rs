"""Generate offline Coding tables from locally installed HL7 FHIR core packages (CC0).

Pass one or more FHIR package cache roots, or use ~/.fhir/packages.
Only complete, case-sensitive HL7 FHIR namespace systems are included.
"""
import json
from pathlib import Path
import sys

OUTPUT = Path(__file__).resolve().parents[1] / "precompiled_schemas"
PREFIX = "http://hl7.org/fhir/"
RELEASES = {"r4": "4.0.1", "r4b": "4.3.0", "r5": "5.0.0", "r6": "6.0.0-ballot5"}
RESERVED = PREFIX + "StructureDefinition/codesystem-reservedCodeSpace"


def concepts(resource):
    for item in resource.get("concept", []):
        yield item
        yield from concepts(item)


def table(package):
    systems = {}
    for path in package.glob("CodeSystem-*.json"):
        cs = json.loads(path.read_bytes())
        url = cs.get("url", "")
        if (cs.get("experimental") or not url.startswith(PREFIX) or cs.get("caseSensitive") is not True
                or cs.get("content") != "complete" or not cs.get("concept")
                or cs.get("supplements") or any(e["url"] == RESERVED for e in cs.get("extension", []))):
            continue
        rows = {}
        for item in concepts(cs):
            labels = {d["value"] for d in item.get("designation", []) if d.get("value")}
            if item.get("display"):
                labels.add(item["display"])
            code = item["code"]
            rows.setdefault(code, set()).update(" ".join(label.split()) for label in labels if label.strip())
        if url in systems:
            raise ValueError(f"Duplicate CodeSystem {url}")
        systems[url] = (cs["version"], rows)
    if len(systems) < 200:
        raise ValueError(f"Incomplete package {package}")
    for url, (version, rows) in sorted(systems.items()):
        yield [url, version]
        for code, labels in sorted(rows.items()):
            yield ["", code, *sorted(labels)]


def enumerations(package, systems):
    """Only one explicit inclusion from an indexed case-sensitive system."""
    for path in sorted(package.glob("ValueSet-*.json")):
        vs = json.loads(path.read_bytes())
        compose = vs.get("compose", {})
        includes = compose.get("include", [])
        if (not vs.get("url", "").startswith(PREFIX + "ValueSet/")
                or vs.get("experimental") or "exclude" in compose or len(includes) != 1
                or compose.get("inactive") is False or "expansion" in vs):
            continue
        clause = includes[0]
        system = clause.get("system")
        if (system not in systems or not clause.get("concept") or "filter" in clause
                or "valueSet" in clause or clause.get("version", systems[system]) != systems[system]):
            continue
        codes = sorted({item["code"] for item in clause["concept"]})
        yield [vs["url"], vs["version"], system, *codes]


if __name__ == "__main__":
    roots = list(map(Path, sys.argv[1:])) or [Path.home() / ".fhir/packages"]
    for release, version in RELEASES.items():
        name = f"hl7.fhir.{release}.core"
        package = next(root / f"{name}#{version}/package" for root in roots
                       if (root / f"{name}#{version}/package/package.json").is_file())
        metadata = json.loads((package / "package.json").read_bytes())
        if (metadata["name"], metadata["version"]) != (name, version):
            raise ValueError(f"Unexpected package {package}")
        rows = list(table(package))
        if any(set(field) & set("\t\r\n") for row in rows for field in row):
            raise ValueError(f"Invalid field in {package}")
        systems = {row[0]: row[1] for row in rows if row[0]}
        bindings = list(enumerations(package, systems))
        if not bindings or any(set(field) & set("\t\r\n") for row in bindings for field in row):
            raise ValueError(f"Invalid enumerations in {package}")
        text = "".join("\t".join(row) + "\n" for row in bindings)
        (OUTPUT / f"{release}_enumerations.tsv").write_bytes(text.encode())
        data = "".join("\t".join(row) + "\n" for row in rows)
        (OUTPUT / f"{release}_codings.tsv").write_bytes(data.encode())
        print(release, sum(bool(row[0]) for row in rows), "systems", sum(not row[0] for row in rows), "codes")
