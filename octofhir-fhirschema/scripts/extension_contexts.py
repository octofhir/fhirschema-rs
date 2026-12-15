"""Extract extension placement rules from installed HL7 R4 and R4B packages (CC0)."""
import json
from pathlib import Path
import re
import sys

OUTPUT = Path(__file__).resolve().parents[1] / "precompiled_schemas"
PREFIX = "http://hl7.org/fhir/StructureDefinition/"


def rules(package, version):
    result = {}
    for file in package.glob("StructureDefinition-*.json"):
        sd = json.loads(file.read_bytes())
        if (sd.get("type") != "Extension" or sd.get("derivation") != "constraint"
                or not sd["url"].startswith(PREFIX) or sd.get("version") != version):
            continue
        root = sd["snapshot"]["element"][0]
        if root["path"] != "Extension" or "isModifier" not in root:
            continue
        contexts = sd.get("context", [])
        # A single unsupported alternative makes the whole context undecidable.
        paths = []
        for entry in contexts:
            if entry["type"] != "element" or not re.fullmatch(r"[A-Za-z0-9]+(?:\.[A-Za-z0-9]+)*", entry["expression"]):
                paths = []
                break
            paths.append(entry["expression"])
        key = sd["url"][len(PREFIX):]
        row = "\t".join([key, str(int(root["isModifier"])), *sorted(set(paths))])
        if result.setdefault(key, row) != row:
            raise ValueError(f"Conflicting extension {key}")
    if len(result) < 300:
        raise ValueError(f"Incomplete definitions in {package}")
    return "".join(result[key] + "\n" for key in sorted(result))


if __name__ == "__main__":
    roots = list(map(Path, sys.argv[1:])) or [Path.home() / ".fhir/packages"]
    for release, version in [("r4", "4.0.1"), ("r4b", "4.3.0")]:
        name = f"hl7.fhir.{release}.core"
        package = next(root / f"{name}#{version}/package" for root in roots
                       if (root / f"{name}#{version}/package/package.json").is_file())
        metadata = json.loads((package / "package.json").read_bytes())
        if (metadata["name"], metadata["version"]) != (name, version):
            raise ValueError(f"Unexpected package {package}")
        data = rules(package, version)
        (OUTPUT / f"{release}_extensions.tsv").write_bytes(data.encode())
        print(release, data.count("\n"))
