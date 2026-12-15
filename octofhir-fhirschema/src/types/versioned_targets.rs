//! Apply version-specific-use before deserialization discards primitive metadata.
use super::StructureDefinition;
use crate::FhirVersion;
use serde_json::Value;

const USE: &str = "http://hl7.org/fhir/StructureDefinition/version-specific-use";

fn outside(meta: &Value, release: (u16, u16)) -> bool {
    let Some(extensions) = meta["extension"].as_array() else {
        return false;
    };
    extensions.iter().any(|ext| {
        ext["url"] == USE
            && ext["extension"].as_array().is_some_and(|bounds| {
                bounds.iter().any(|bound| {
                    let Some((major, minor)) = bound["valueCode"]
                        .as_str()
                        .and_then(|code| code.split_once('.'))
                    else {
                        return false;
                    };
                    let (Ok(major), Ok(minor)) = (major.parse::<u16>(), minor.parse::<u16>())
                    else {
                        return false;
                    };
                    match bound["url"].as_str() {
                        Some("startFhirVersion") => release < (major, minor),
                        Some("endFhirVersion") => release > (major, minor),
                        _ => false,
                    }
                })
            })
    })
}

impl StructureDefinition {
    /// Parse a definition for the consuming FHIR release. Applies inclusive
    /// major.minor version-specific-use bounds on targetProfile entries in
    /// both views. Missing or unrecognized bounds leave a target available.
    pub fn from_json_for_version(mut doc: Value, version: FhirVersion) -> serde_json::Result<Self> {
        let release = match version {
            FhirVersion::R4 => (4, 0),
            FhirVersion::R4B => (4, 3),
            FhirVersion::R5 => (5, 0),
            FhirVersion::R6 => (6, 0),
        };
        for part in ["snapshot", "differential"] {
            let Some(rows) = doc
                .get_mut(part)
                .and_then(|v| v.get_mut("element"))
                .and_then(Value::as_array_mut)
            else {
                continue;
            };
            for row in rows {
                let Some(types) = row.get_mut("type").and_then(Value::as_array_mut) else {
                    continue;
                };
                for ty in types {
                    let Some(Value::Array(metadata)) =
                        ty.as_object_mut().and_then(|o| o.remove("_targetProfile"))
                    else {
                        continue;
                    };
                    if let Some(targets) = ty.get_mut("targetProfile").and_then(Value::as_array_mut)
                    {
                        let mut entries = metadata.iter();
                        targets.retain(|_| !entries.next().is_some_and(|m| outside(m, release)));
                    }
                }
            }
        }
        serde_json::from_value(doc)
    }
}
