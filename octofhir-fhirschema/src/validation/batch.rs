//! Reuse the compiled roots of a local guide across independent resources.

use super::{CompileError, FhirValidator, SchemaCompiler, SharedCompiledSchema, ValidationResult};
use futures_util::{Stream, StreamExt};
use serde_json::Value;
use std::{collections::HashSet, sync::Arc};

/// Root schemas selected for repeated validation on one validator.
///
/// Construct with [FhirValidator::prepare_validation]. Keep the backing model
/// fixed throughout a batch. The compiled roots stay pinned even if evicted
/// from the cache or invalidated, but extensions, references and terminology
/// still use the validator's configured providers. Prepare a new plan after
/// updating the model and invalidating caches.
pub struct PreparedValidation<'a> {
    validator: &'a FhirValidator,
    roots: Vec<(String, SharedCompiledSchema)>,
}

impl FhirValidator {
    /// Resolve every requested root before consuming any input. An empty list
    /// or an unavailable profile fails preparation. In contrast, [Self::validate]
    /// reports an unknown profile canonical as a warning on that resource.
    ///
    /// Supply the same names or canonical URLs as for [Self::validate]. Order
    /// and duplicate entries are preserved. Load the pinned guide into the
    /// provider first. This method does not select or install package versions.
    pub async fn prepare_validation(
        &self,
        schema_names: Vec<String>,
    ) -> Result<PreparedValidation<'_>, CompileError> {
        if schema_names.is_empty() {
            return Err(CompileError {
                message: "At least one schema is required for prepared validation".into(),
                schema_name: None,
            });
        }
        let mut roots = Vec::with_capacity(schema_names.len());
        for name in schema_names {
            let compiled = self.compiler.compile(&name).await?;
            roots.push((name, compiled));
        }
        Ok(PreparedValidation {
            validator: self,
            roots,
        })
    }
}

impl PreparedValidation<'_> {
    /// Validate one resource. Diagnostics and reference traversal are local to this call.
    pub async fn validate(&self, resource: &Value) -> ValidationResult {
        self.validate_one(resource, None).await
    }

    /// Reuse an existing allocation for the FHIRPath root resource.
    pub async fn validate_shared(&self, resource: &Arc<Value>) -> ValidationResult {
        self.validate_one(resource, Some(resource)).await
    }

    async fn validate_one(
        &self,
        resource: &Value,
        shared: Option<&Arc<Value>>,
    ) -> ValidationResult {
        self.validator
            .validate_impl(
                resource,
                shared,
                Roots::Prepared(&self.roots),
                None,
                None,
                0,
                &mut HashSet::new(),
            )
            .await
    }

    /// Validate a stream of owned or shared JSON values in order, with one
    /// resource in flight. Invalid inputs produce diagnostics and do not end
    /// the stream. Dropping the output stops pulling input. Resources are
    /// independent, so this does not establish transaction Bundle references.
    pub fn validate_stream<S>(&self, resources: S) -> impl Stream<Item = ValidationResult>
    where
        S: Stream,
        S::Item: Into<Arc<Value>>,
    {
        resources.then(move |resource| async move { self.validate_shared(&resource.into()).await })
    }
}

pub(super) enum Roots<'a> {
    Names(&'a [String]),
    Prepared(&'a [(String, SharedCompiledSchema)]),
}

impl Roots<'_> {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Names(names) => names.len(),
            Self::Prepared(roots) => roots.len(),
        }
    }

    pub(super) async fn resolve(
        &self,
        index: usize,
        compiler: &SchemaCompiler,
    ) -> (&str, Result<SharedCompiledSchema, CompileError>) {
        match self {
            Self::Names(names) => (&names[index], compiler.compile(&names[index]).await),
            Self::Prepared(roots) => {
                let (name, schema) = &roots[index];
                (name, Ok(schema.clone()))
            }
        }
    }
}
