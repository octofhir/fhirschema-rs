use super::{Code, FhirValidator, ValidationError, elements};
use serde_json::Value;
use std::collections::HashSet;

fn fixed(row: &Value) -> Option<(&str, &Value)> {
    row.as_object()?.iter().find_map(|(key, value)| {
        key.strip_prefix("fixed")?
            .starts_with(char::is_uppercase)
            .then_some((key.as_str(), value))
    })
}

impl FhirValidator {
    pub(super) async fn check_inherited_rules(
        &self,
        sd: &Value,
        errors: &mut Vec<ValidationError>,
    ) {
        let (Some(canonical), Some(root)) = (sd["baseDefinition"].as_str(), sd["type"].as_str())
        else {
            return;
        };
        if sd["derivation"] != "constraint" {
            return;
        }
        let prefix = format!("{root}.");
        let rows = ["differential", "snapshot"].into_iter().flat_map(|part| {
            elements(sd, part)
                .iter()
                .enumerate()
                .map(move |(i, row)| (part, i, row))
        });
        let candidates: Vec<_> = rows
            .filter_map(|(part, i, row)| {
                let field = row["path"].as_str()?.strip_prefix(&prefix)?;
                let id = row["id"]
                    .as_str()
                    .unwrap_or(row["path"].as_str()?)
                    .strip_prefix(&prefix)?;
                if field.contains('.') || id.contains(['.', ':']) {
                    return None;
                }
                let value = fixed(row);
                (id != field || value.is_some()).then_some((part, i, field, id, value))
            })
            .collect();
        if candidates.is_empty() {
            return;
        }
        let (url, version) = canonical
            .split_once('|')
            .map_or((canonical, None), |(u, v)| (u, Some(v)));
        let Some(base) = self.compiler.schema_provider().get_schema_by_url(url).await else {
            return;
        };
        if base.url != url
            || version.is_some_and(|v| base.version.as_deref() != Some(v))
            || base.type_name != root
        {
            return;
        }
        let Some(fields) = self
            .compiler
            .profile_rules(&base)
            .await
            .and_then(|b| b.elements)
        else {
            return;
        };
        let mut reported = HashSet::new();
        for (part, i, field, id, value) in candidates {
            let location = || format!("StructureDefinition.{part}.element[{i}]");
            if id != field
                && let Some(choice) = fields.get(id).and_then(|e| e.choice_of.as_deref())
                && field.strip_suffix("[x]") != Some(choice)
                && reported.insert((id, "path"))
            {
                errors.push(self.structural_issue(
                    Code::InvalidValue,
                    &format!("{}.path", location()),
                    format!("Expected {root}.{id} or {root}.{choice}[x] for this choice element"),
                ));
            }
            let Some((key, actual)) = value else { continue };
            // A derived extension keeps the base extension's identity even
            // when the derived StructureDefinition has a different URL.
            let conflict = if url == "http://hl7.org/fhir/StructureDefinition/Extension"
                && field == "url"
                && key == "fixedUri"
            {
                sd["url"].is_string() && sd["url"] != *actual
            } else if let Some(rule) = fields.get(field)
                && let Some(expected) = &rule.pattern
            {
                if rule.pattern_exact == Some(true) {
                    actual != &expected.value
                } else {
                    !Self::deep_partial_match(actual, &expected.value)
                }
            } else {
                false
            };
            if conflict && reported.insert((field, key)) {
                errors.push(self.structural_issue(
                    Code::InvalidValue,
                    &format!("{}.{key}", location()),
                    format!(
                        "Fixed value for {root}.{field} conflicts with the profile's identity or inherited constraints"
                    ),
                ));
            }
        }
    }
}
