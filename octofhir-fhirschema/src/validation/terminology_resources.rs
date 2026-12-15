//! Offline structural rules for terminology resources. Ordinary FHIR uri
//! fields can be relative, but a canonical identity or system cannot.
use super::{
    FhirSchemaErrorCode as Code, FhirValidator, JsonValue as Value, RE_UUID, ValidationError,
    is_absolute_uri,
};

mod filter_expressions;
mod properties;

fn uri_issue(uri: &str) -> Option<&'static str> {
    // The primitive validator already diagnoses missing values and wrong types.
    if uri.is_empty() {
        return None;
    }
    if !is_absolute_uri(uri) || uri.contains(char::is_whitespace) {
        return Some("Expected an absolute URI without whitespace");
    }
    if uri.starts_with("urn:uuid:")
        && (!RE_UUID.is_match(uri) || uri.bytes().any(|b| b.is_ascii_uppercase()))
    {
        return Some("A UUID URN must contain a valid lowercase UUID");
    }
    None
}

impl FhirValidator {
    pub(super) async fn check_terminology_resource(
        &self,
        kind: &str,
        resource: &Value,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        if let Some(message) = resource["url"].as_str().and_then(uri_issue) {
            errors.push(self.structural_issue(Code::InvalidValue, &format!("{path}.url"), message));
        }

        if kind == "CodeSystem" {
            self.check_supplement(resource, errors, path);
            self.check_code_properties(resource, errors, path);
        }
        if kind == "ConceptMap" {
            self.check_local_scopes(resource, errors, path);
        }
        if kind != "ValueSet" {
            return;
        }

        // Include and exclude both use ConceptSetComponent. A contained system
        // is identified by its full URL, never by a local '#id' in system.
        let mut parameters = None;
        for field in ["include", "exclude"] {
            let Some(sets) = resource["compose"][field].as_array() else {
                continue;
            };
            for (i, set) in sets.iter().enumerate() {
                if let Some(filters) = set["filter"].as_array() {
                    super::local_terminology::LocalTerminology::check_literal_filters(
                        self.local_terminology.as_deref(),
                        set,
                        filters,
                        errors,
                        &format!("{path}.compose.{field}[{i}]"),
                        self,
                    );
                    let names = parameters
                        .get_or_insert_with(|| filter_expressions::parameter_names(resource));
                    self.check_filter_expressions(
                        filters,
                        names,
                        errors,
                        &format!("{path}.compose.{field}[{i}]"),
                    )
                    .await;
                }
                let Some(system) = set["system"].as_str() else {
                    continue;
                };
                let issue = if system.contains('|') {
                    Some("Put the system version in the separate version field")
                } else {
                    uri_issue(system)
                };
                if let Some(message) = issue {
                    errors.push(self.structural_issue(
                        Code::InvalidValue,
                        &format!("{path}.compose.{field}[{i}].system"),
                        message,
                    ));
                }
            }
        }
    }

    fn check_supplement(&self, resource: &Value, errors: &mut Vec<ValidationError>, path: &str) {
        let Some(content) = resource["content"].as_str() else {
            return;
        };
        if content == "supplement" {
            if let (Some(url), Some(target)) =
                (resource["url"].as_str(), resource["supplements"].as_str())
                && !url.is_empty()
                && target.split('|').next() == Some(url)
            {
                errors.push(self.structural_issue(
                    Code::InvalidValue,
                    &format!("{path}.url"),
                    "A supplement must use a different canonical URL from its base CodeSystem",
                ));
            }
            // Later releases also express this direction as the csd-4
            // invariant. Do not duplicate an existing FHIRPath diagnostic.
            if resource.get("supplements").is_none()
                && resource.get("_supplements").is_none()
                && !errors.iter().any(|e| {
                    e.constraint_key.as_deref() == Some("csd-4")
                        && e.path
                            .iter()
                            .map(Value::as_str)
                            .eq(path.split('.').map(Some))
                })
            {
                errors.push(self.structural_issue(
                    Code::CardinalityViolation,
                    &format!("{path}.supplements"),
                    "A supplement must identify the CodeSystem it supplements",
                ));
            }
        } else if resource["supplements"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
        {
            errors.push(self.structural_issue(
                Code::InvalidValue,
                &format!("{path}.content"),
                "A CodeSystem with supplements must have content 'supplement'",
            ));
        }
    }
}

impl FhirValidator {
    /// A contained ValueSet can import a sibling. Each independent resource
    /// (including a Bundle entry) owns a separate set of local identifiers.
    pub(super) fn check_contained_imports(
        &self,
        owner: &Value,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        let children = owner["contained"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        let mut ids = None;
        let mut check = |vs: &Value, location: &str| {
            for side in ["include", "exclude"] {
                for (i, clause) in vs["compose"][side]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .enumerate()
                {
                    for (j, import) in clause["valueSet"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .enumerate()
                    {
                        let Some(id) = import
                            .as_str()
                            .and_then(|s| s.strip_prefix('#'))
                            .filter(|id| !id.is_empty())
                        else {
                            continue;
                        };
                        let targets = ids.get_or_insert_with(|| {
                            children
                                .iter()
                                .filter_map(|r| r["id"].as_str())
                                .collect::<std::collections::HashSet<_>>()
                        });
                        if !targets.contains(id) {
                            errors.push(self.structural_issue(
                                Code::InvalidValue,
                                &format!("{location}.compose.{side}[{i}].valueSet[{j}]"),
                                format!(
                                    "ValueSet import '#{id}' has no matching contained resource"
                                ),
                            ));
                        }
                    }
                }
            }
        };
        if owner["resourceType"] == "ValueSet" {
            check(owner, path);
        }
        for (i, child) in children.iter().enumerate() {
            if child["resourceType"] == "ValueSet" {
                check(child, &format!("{path}.contained[{i}]"));
            }
        }
    }
}
