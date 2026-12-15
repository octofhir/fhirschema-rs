//! Resource-relative element contexts from registered Extension definitions.
use super::{FhirSchemaErrorCode as Code, FhirValidator, ValidationError, base_type_covers};
use serde_json::Value;

impl FhirValidator {
    pub(super) async fn check_extension_context(
        &self,
        extension: &Value,
        owner: Option<(&str, usize)>,
        parent: &str,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        let Some((resource, start)) = owner else {
            return;
        };
        let Some(url) = extension["url"].as_str() else {
            return;
        };
        let Some(contexts) = self.structure_interfaces.extension_contexts.get(url) else {
            return;
        };
        let location = parent[start..].trim_start_matches('.');
        let fields = location.split('.').filter(|s| !s.is_empty()).map(|s| {
            s.split('[')
                .next()
                .unwrap_or_default()
                .trim_start_matches('_')
        });
        for expression in contexts {
            let mut parts = expression.split('.');
            let root = parts.next().unwrap_or_default();
            // An unresolved type or datatype context may independently permit
            // the extension. Reject only when every alternative is decidable.
            if !matches!(root, "Resource" | "DomainResource") {
                let Some(schema) = self
                    .compiler
                    .schema_provider()
                    .get_schema_by_url(root)
                    .await
                else {
                    return;
                };
                if schema.kind != "resource" || schema.type_name != root {
                    return;
                }
            }
            if base_type_covers(root, resource) && parts.eq(fields.clone()) {
                return;
            }
        }
        errors.push(self.structural_issue(
            Code::InvalidValue,
            path,
            format!("Extension {url} is not permitted at this location in {resource}"),
        ));
    }
}
