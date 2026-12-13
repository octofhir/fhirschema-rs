//! Properties declared on a CodeSystem apply to all levels of its concept tree.
use super::{Code, FhirValidator, ValidationError, Value};
use std::collections::{HashMap, HashSet, hash_map::Entry};

impl FhirValidator {
    pub(super) fn check_code_properties(
        &self,
        resource: &Value,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        let Some(properties) = resource["property"].as_array() else {
            return;
        };
        let mut declarations = HashMap::new();
        let mut uris = HashSet::new();
        for (i, property) in properties.iter().enumerate() {
            if let Some(uri) = property["uri"].as_str()
                && !uris.insert(uri)
            {
                errors.push(self.structural_issue(
                    Code::InvalidValue,
                    &format!("{path}.property[{i}].uri"),
                    format!("Duplicate property URI '{uri}'"),
                ));
            }
            let Some(code) = property["code"].as_str() else {
                continue;
            };
            match declarations.entry(code) {
                Entry::Occupied(_) => errors.push(self.structural_issue(
                    Code::InvalidValue,
                    &format!("{path}.property[{i}].code"),
                    format!("Duplicate property code '{code}'"),
                )),
                Entry::Vacant(entry) => {
                    entry.insert(property["type"].as_str());
                }
            }
        }
        self.check_concept_properties(resource, &declarations, errors, path);
    }

    fn check_concept_properties(
        &self,
        parent: &Value,
        declarations: &HashMap<&str, Option<&str>>,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        for (i, concept) in parent["concept"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            for (j, prop) in concept["property"]
                .as_array()
                .into_iter()
                .flatten()
                .enumerate()
            {
                let Some(code) = prop["code"].as_str() else {
                    continue;
                };
                // Standard properties can be used without a local declaration.
                let Some(Some(ty)) = declarations.get(code) else {
                    continue;
                };
                let Some(fields) = prop.as_object() else {
                    continue;
                };
                for key in fields.keys() {
                    let Some(suffix) = key.trim_start_matches('_').strip_prefix("value") else {
                        continue;
                    };
                    if suffix.starts_with(|c: char| c.is_ascii_uppercase())
                        && !suffix.eq_ignore_ascii_case(ty)
                    {
                        errors.push(self.structural_issue(
                            Code::InvalidValue,
                            &format!("{path}.concept[{i}].property[{j}].{key}"),
                            format!("Property '{code}' is declared as {ty}, found value{suffix}"),
                        ));
                        break;
                    }
                }
            }
            if concept["concept"].is_array() {
                self.check_concept_properties(
                    concept,
                    declarations,
                    errors,
                    &format!("{path}.concept[{i}]"),
                );
            }
        }
    }
}
