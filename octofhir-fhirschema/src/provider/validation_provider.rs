use async_trait::async_trait;
use serde_json::Value as JsonValue;
use std::borrow::Cow;
use std::sync::{Arc, OnceLock};

use octofhir_fhir_model::{
    FhirPathEvaluator, Result as ModelResult, ValidationProvider, error::ModelError,
    provider::ModelProvider,
};

use super::model_provider::FhirSchemaModelProvider;
use crate::embedded::{FhirVersion, get_schemas};
use crate::terminology::TerminologyService;
use crate::types::ValidationContext;
use octofhir_fhir_model::provider::FhirVersion as ModelFhirVersion;

/// ValidationProvider implementation using FHIR schemas
pub struct FhirSchemaValidationProvider {
    schema_provider: Arc<FhirSchemaModelProvider>,
    /// Shared compiled schemas and evaluator plans. Each resource still gets
    /// a fresh validation context and a fresh result.
    validator: OnceLock<crate::FhirValidator>,
    /// Optional FHIRPath evaluator for constraint validation
    fhirpath_evaluator: Option<Arc<dyn FhirPathEvaluator>>,
    /// Optional terminology service for binding validation
    terminology_service: Option<Arc<dyn TerminologyService>>,
}

impl FhirSchemaValidationProvider {
    /// Compatibility constructor. The model supplies the schema set.
    pub fn new(
        schema_provider: Arc<FhirSchemaModelProvider>,
        _validation_context: ValidationContext,
    ) -> Self {
        Self::from_model(schema_provider)
    }

    /// Share a model with the validator without making a copy of its catalog.
    pub fn from_model(schema_provider: Arc<FhirSchemaModelProvider>) -> Self {
        Self {
            schema_provider,
            validator: OnceLock::new(),
            fhirpath_evaluator: None,
            terminology_service: None,
        }
    }

    fn validator(&self) -> &crate::FhirValidator {
        self.validator.get_or_init(|| {
            let mut validator = match &self.fhirpath_evaluator {
                Some(evaluator) => crate::FhirValidator::new_with_fhirpath(
                    self.schema_provider.clone(),
                    evaluator.clone(),
                ),
                None => crate::FhirValidator::new(self.schema_provider.clone()),
            };
            if let Some(service) = &self.terminology_service {
                validator = validator.with_terminology_service(service.clone());
            }
            validator
        })
    }

    /// Add FHIRPath evaluator for constraint validation
    pub fn with_fhirpath_evaluator(mut self, evaluator: Arc<dyn FhirPathEvaluator>) -> Self {
        self.validator.take();
        self.fhirpath_evaluator = Some(evaluator);
        self
    }

    /// Add terminology service for binding validation
    pub fn with_terminology_service(mut self, service: Arc<dyn TerminologyService>) -> Self {
        self.validator.take();
        self.terminology_service = Some(service);
        self
    }

    /// Attach schemas to a model version. An explicitly provided context
    /// supplies the model. An empty context selects the embedded release.
    async fn for_version(
        provider: Arc<dyn ModelProvider>,
        context: ValidationContext,
    ) -> ModelResult<Self> {
        let version = provider.get_fhir_version().await?;
        let schemas = if context.schemas.is_empty() {
            let release = match version {
                ModelFhirVersion::R4 | ModelFhirVersion::Custom { .. } => FhirVersion::R4,
                ModelFhirVersion::R4B => FhirVersion::R4B,
                ModelFhirVersion::R5 => FhirVersion::R5,
                ModelFhirVersion::R6 => FhirVersion::R6,
            };
            Cow::Borrowed(get_schemas(release))
        } else {
            Cow::Owned(context.schemas)
        };
        Ok(Self::from_model(Arc::new(
            FhirSchemaModelProvider::from_store(schemas, version),
        )))
    }

    /// Use the supplied schemas or the embedded model for this release.
    pub async fn from_embedded_provider(
        embedded_provider: Arc<dyn ModelProvider>,
        validation_context: ValidationContext,
    ) -> ModelResult<Self> {
        Self::for_version(embedded_provider, validation_context).await
    }

    /// Pass the complete dynamic schema set in the validation context.
    /// The generic ModelProvider trait exposes type information only.
    pub async fn from_dynamic_provider(
        dynamic_provider: Arc<dyn ModelProvider>,
        validation_context: ValidationContext,
    ) -> ModelResult<Self> {
        Self::for_version(dynamic_provider, validation_context).await
    }

    /// Create a validation provider with embedded schemas.
    pub fn with_embedded_schemas(fhir_version: FhirVersion) -> ModelResult<Self> {
        super::ValidationProviderBuilder::new(fhir_version)
            .with_embedded_schemas()
            .build()
    }
}

#[async_trait]
impl ValidationProvider for FhirSchemaValidationProvider {
    async fn validate(&self, resource: &JsonValue, profile_url: &str) -> ModelResult<bool> {
        if !self.schema_provider.has_schema(profile_url) {
            return Err(ModelError::validation_error(format!(
                "Profile not found: {profile_url}"
            )));
        }
        // The engine evaluates inherited and element constraints at their
        // proper focus. A second pass at the root changes their meaning.
        Ok(self
            .validator()
            .validate(resource, vec![profile_url.to_owned()])
            .await
            .valid)
    }
}

/// Use the embedded schema set for the supplied provider's FHIR version.
pub async fn create_validation_provider_from_embedded(
    embedded_provider: Arc<dyn ModelProvider>,
) -> ModelResult<Arc<dyn ValidationProvider>> {
    Ok(Arc::new(
        FhirSchemaValidationProvider::from_embedded_provider(
            embedded_provider,
            ValidationContext::default(),
        )
        .await?,
    ))
}

/// Use embedded schemas for the model's release. To use custom definitions
/// pass a context to [FhirSchemaValidationProvider::from_dynamic_provider].
pub async fn create_validation_provider_from_dynamic(
    dynamic_provider: Arc<dyn ModelProvider>,
) -> ModelResult<Arc<dyn ValidationProvider>> {
    Ok(Arc::new(
        FhirSchemaValidationProvider::from_dynamic_provider(
            dynamic_provider,
            ValidationContext::default(),
        )
        .await?,
    ))
}

/// Create a validation provider with FHIRPath constraint support.
pub async fn create_validation_provider_with_fhirpath(
    model_provider: Arc<dyn ModelProvider>,
    fhirpath_evaluator: Arc<dyn FhirPathEvaluator>,
) -> ModelResult<Arc<dyn ValidationProvider>> {
    Ok(Arc::new(
        FhirSchemaValidationProvider::from_embedded_provider(
            model_provider,
            ValidationContext::default(),
        )
        .await?
        .with_fhirpath_evaluator(fhirpath_evaluator),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::FhirSchema;
    use serde_json::json;
    use std::collections::HashMap;

    #[tokio::test]
    async fn test_validation_provider_creation() {
        let schemas = HashMap::new();
        let schema_provider = Arc::new(FhirSchemaModelProvider::new(
            schemas,
            octofhir_fhir_model::FhirVersion::R4,
        ));

        let validation_context = ValidationContext::default();
        let validation_provider =
            FhirSchemaValidationProvider::new(schema_provider, validation_context);

        assert!(validation_provider.schema_provider.schemas().is_empty());
    }

    #[tokio::test]
    async fn test_validation_provider_with_schema() {
        let mut schemas = HashMap::new();
        let test_schema = FhirSchema {
            url: "http://example.org/StructureDefinition/TestProfile".to_string(),
            version: None,
            name: "TestProfile".to_string(),
            type_name: "Patient".to_string(),
            kind: "resource".to_string(),
            derivation: Some("constraint".to_string()),
            base: Some("http://hl7.org/fhir/StructureDefinition/Patient".to_string()),
            abstract_type: None,
            class: "resource".to_string(),
            description: None,
            package_name: None,
            package_version: None,
            package_id: None,
            package_meta: None,
            elements: None,
            required: None,
            excluded: None,
            extensions: None,
            constraint: None,
            primitive_type: None,
            choices: None,
        };

        schemas.insert(
            "http://example.org/StructureDefinition/TestProfile".to_string(),
            test_schema,
        );

        let schema_provider = Arc::new(FhirSchemaModelProvider::new(
            schemas,
            octofhir_fhir_model::FhirVersion::R4,
        ));

        let validation_context = ValidationContext::default();
        let validation_provider =
            FhirSchemaValidationProvider::new(schema_provider.clone(), validation_context);

        // Test schema availability via ValidationProvider
        use octofhir_fhir_model::ValidationProvider;

        let result = validation_provider
            .validate(
                &json!({"resourceType": "Patient"}),
                "http://example.org/StructureDefinition/TestProfile",
            )
            .await;

        assert!(result.unwrap());
        let other_type = validation_provider
            .validate(
                &json!({"resourceType": "Organization"}),
                "http://example.org/StructureDefinition/TestProfile",
            )
            .await
            .unwrap();
        assert!(!other_type, "Patient profiles must reject Organization");
    }
}
