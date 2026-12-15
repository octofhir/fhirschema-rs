//! Optional HL7 guide metadata checks and explicitly supplied global profiles.
use super::{FhirSchemaErrorCode as Code, FhirValidator, ValidationError};
use serde_json::Value;

const WORKGROUP: &str = "http://hl7.org/fhir/StructureDefinition/structuredefinition-wg";

impl FhirValidator {
    /// Require an explicit owning workgroup on supported HL7 canonical resources
    /// during publication. Disabled by default. This checks extension presence
    /// only. ImplementationGuides have a separate metadata policy.
    pub fn with_hl7_publication_workgroup(mut self, enabled: bool) -> Self {
        self.require_hl7_workgroup = enabled;
        self
    }

    pub(super) fn check_publication_workgroup(
        &self,
        kind: &str,
        resource: &Value,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        // The canonical namespace is literal and independent of publisher text.
        if matches!(
            kind,
            "ActivityDefinition"
                | "CapabilityStatement"
                | "CodeSystem"
                | "ConceptMap"
                | "Library"
                | "Measure"
                | "OperationDefinition"
                | "PlanDefinition"
                | "Questionnaire"
                | "SearchParameter"
                | "StructureDefinition"
                | "ValueSet"
        ) && resource["url"]
            .as_str()
            .is_some_and(|url| url.starts_with("http://hl7.org/fhir/"))
            && !resource["extension"]
                .as_array()
                .is_some_and(|ext| ext.iter().any(|e| e["url"] == WORKGROUP))
        {
            errors.push(self.structural_issue(
                Code::CardinalityViolation,
                &format!("{path}.extension"),
                format!("HL7 publication of {kind} requires an owning workgroup declared using {WORKGROUP}"),
            ));
        }
    }

    /// Require explicit standards status and owning workgroup extensions on
    /// ImplementationGuides under the HL7 FHIR canonical namespace. Disabled
    /// by default. This checks presence, not terminology or publication readiness.
    pub fn with_hl7_guide_metadata_checks(mut self, enabled: bool) -> Self {
        self.check_hl7_guide_metadata = enabled;
        self
    }

    pub(super) fn check_guide_metadata(
        &self,
        guide: &Value,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        if !guide["url"].as_str().is_some_and(|url| {
            url.starts_with("http://hl7.org/fhir/") || url.starts_with("https://hl7.org/fhir/")
        }) {
            return;
        }
        let extensions = guide["extension"]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default();
        for (url, label) in [
            (
                "http://hl7.org/fhir/StructureDefinition/structuredefinition-standards-status",
                "standards status",
            ),
            (WORKGROUP, "owning workgroup"),
        ] {
            if !extensions.iter().any(|ext| ext["url"] == url) {
                errors.push(self.structural_issue(
                    Code::CardinalityViolation,
                    &format!("{path}.extension"),
                    format!("HL7 ImplementationGuide must declare its {label} using {url}"),
                ));
            }
        }
    }

    /// Apply global structural profiles to matching root and embedded resources.
    /// Supply trusted guides explicitly. Profiles must be available through the
    /// schema provider. This does not load packages or interpret conformsTo().
    pub fn with_implementation_guide(mut self, guide: &Value) -> Self {
        if guide["resourceType"] != "ImplementationGuide" {
            return self;
        }
        for entry in guide["global"].as_array().into_iter().flatten() {
            if let (Some(kind), Some(profile)) = (entry["type"].as_str(), entry["profile"].as_str())
                && !kind.is_empty()
                && !profile.is_empty()
            {
                let profiles = self.global_profiles.entry(kind.to_owned()).or_default();
                if !profiles.iter().any(|p| p == profile) {
                    profiles.push(profile.to_owned());
                }
            }
        }
        self
    }

    pub(super) async fn check_global_profile(
        &self,
        kind: &str,
        canonical: &str,
        resource: &Value,
        errors: &mut Vec<ValidationError>,
        path: &str,
        first_issue: usize,
    ) {
        let (url, pin) = canonical
            .split_once('|')
            .map_or((canonical, None), |(u, v)| (u, Some(v)));
        let resolved = if let Some(version) = pin {
            self.compiler
                .schema_provider()
                .get_schema_by_url(url)
                .await
                .is_some_and(|definition| definition.version.as_deref() == Some(version))
        } else {
            true
        };
        if resolved
            && let Ok(profile) = self.compiler.compile(url).await
            && profile.url == url
            && profile.is_resource
            && profile.type_name == kind
        {
            let mut issues = Vec::new();
            self.validate_resource(resource, &profile, &mut issues, path);
            // A global rule can also be an explicit profile or inherit an
            // error already reported while walking the base resource.
            for mut issue in issues {
                // Earlier Bundle entries have distinct paths.
                if !errors[first_issue..].iter().any(|e| {
                    e.path == issue.path
                        && e.error_type == issue.error_type
                        && e.message == issue.message
                }) {
                    issue.schema_path = Some(vec![Value::String(canonical.to_owned())]);
                    errors.push(issue);
                }
            }
        } else {
            errors.push(self.structural_issue(
                Code::UnknownSchema,
                path,
                format!("Global profile '{canonical}' could not be resolved for {kind}"),
            ));
        }
    }
}
