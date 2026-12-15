//! Compare explicit, required ValueSets in their own StructureDefinition scope.
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Bindings {
    version: Option<String>,
    // Path -> (system, version) -> allowed codes.
    fields: BTreeMap<String, Codes>,
}
type Codes = BTreeMap<(String, Option<String>), BTreeSet<String>>;

fn enumerate(set: &Value) -> Option<Codes> {
    let compose = &set["compose"];
    if set.get("expansion").is_some()
        || compose.get("exclude").is_some()
        || compose.get("inactive").is_some()
    {
        return None;
    }
    let mut result = Codes::new();
    for include in compose["include"].as_array()? {
        if include.get("valueSet").is_some() || include.get("filter").is_some() {
            return None;
        }
        let key = (
            include["system"].as_str()?.to_owned(),
            include["version"].as_str().map(str::to_owned),
        );
        let codes = include["concept"].as_array()?;
        if codes.is_empty() {
            return None;
        }
        let bucket = result.entry(key).or_default();
        for code in codes {
            bucket.insert(code["code"].as_str()?.to_lowercase());
        }
    }
    (!result.is_empty()).then_some(result)
}

impl Bindings {
    pub(super) fn read(sd: &Value) -> Option<Self> {
        let contained = sd["contained"].as_array()?;
        let rows = sd["differential"]["element"].as_array()?;
        let mut fields = BTreeMap::new();
        for row in rows {
            let Some(path) = row["path"].as_str() else {
                continue;
            };
            if row["binding"]["strength"] != "required"
                || row.get("sliceName").is_some()
                || row["id"].as_str().is_some_and(|id| id != path)
            {
                continue;
            }
            let Some(id) = row["binding"]["valueSet"]
                .as_str()
                .and_then(|v| v.strip_prefix('#'))
            else {
                continue;
            };
            let mut local = contained
                .iter()
                .filter(|v| v["resourceType"] == "ValueSet" && v["id"] == id);
            if let Some(set) = local.next()
                && local.next().is_none()
                && let Some(codes) = enumerate(set)
            {
                fields.insert(path.to_owned(), codes);
            }
        }
        (!fields.is_empty()).then(|| Self {
            version: sd["version"].as_str().map(str::to_owned),
            fields,
        })
    }

    pub(super) fn check(
        &self,
        sd: &Value,
        version: Option<&str>,
        actual: &crate::types::FhirSchemaElement,
    ) -> Result<(), String> {
        if self.version.as_deref() != version {
            return Ok(());
        }
        let Some(candidate) = Self::read(sd) else {
            return Ok(());
        };
        'fields: for (path, allowed) in &self.fields {
            let Some(proposed) = candidate.fields.get(path) else {
                continue;
            };
            let mut node = actual;
            for field in path.split('.').skip(1) {
                if node
                    .excluded
                    .as_ref()
                    .is_some_and(|keys| keys.iter().any(|k| k == field))
                {
                    continue 'fields;
                }
                let Some(child) = node.elements.as_ref().and_then(|map| map.get(field)) else {
                    continue 'fields;
                };
                if child.max == Some(0) || child.pattern.is_some() {
                    continue 'fields;
                }
                node = child;
            }
            for (key, codes) in proposed {
                // Unresolved versions and unknown case sensitivity cannot prove a contradiction.
                if let Some(target) = allowed.get(key)
                    && !allowed.keys().any(|other| other.0 == key.0 && other != key)
                    && codes.iter().any(|code| !target.contains(code))
                {
                    return Err(format!(
                        "{path} permits codes outside the claimed required ValueSet"
                    ));
                }
            }
        }
        Ok(())
    }
}
