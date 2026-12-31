//! Schema Compiler - transforms FhirSchema into CompiledSchema.
//!
//! The compiler resolves inheritance chains, merges schemas, and expands
//! all nested types inline for fast validation without runtime lookups.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use async_recursion::async_recursion;

use super::SchemaProvider;
use crate::types::{FhirSchema, FhirSchemaConstraint, FhirSchemaElement, FhirSchemaSlicing};

use super::compiled::{
    BindingStrength, CompiledBinding, CompiledConstraint, CompiledDiscriminator, CompiledElement,
    CompiledSchema, CompiledSlice, CompiledSlicing, CompiledTypeInfo, ConstraintSeverity,
    DiscriminatorType, PrimitiveType, SchemaKind, SharedCompiledSchema, SlicingRules,
    is_primitive_type,
};

mod content;
mod resource_types;

/// Error during schema compilation
#[derive(Debug, Clone)]
pub struct CompileError {
    pub message: String,
    pub schema_name: Option<String>,
}

impl std::fmt::Display for CompileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let Some(name) = &self.schema_name {
            write!(f, "Failed to compile schema '{}': {}", name, self.message)
        } else {
            write!(f, "Compile error: {}", self.message)
        }
    }
}

impl std::error::Error for CompileError {}

/// How deep types and overlays expand. FHIR elements nest far less than this; a cycle gets here,
/// and each level costs stack.
pub(super) const MAX_EXPANSION_DEPTH: usize = 32;

/// Inline expansion stack. A repeated named choice arm can link back to its
/// first occurrence, just like a recursive FHIR contentReference. Borrow all
/// names and allocate a path only when the arm actually recurs.
struct InlinePath<'a> {
    parent: Option<&'a InlinePath<'a>>,
    name: &'a str,
    choice_owner: Option<&'a str>,
}

impl<'a> InlinePath<'a> {
    fn root(name: &'a str) -> Self {
        Self {
            parent: None,
            name,
            choice_owner: None,
        }
    }

    fn recursive_choice(&self) -> Option<Vec<String>> {
        let owner = self.choice_owner?;
        let mut cursor = self.parent?;
        while cursor.name != self.name || cursor.choice_owner != Some(owner) {
            cursor = cursor.parent?;
        }
        let mut path = vec![cursor.name.to_owned()];
        while let Some(parent) = cursor.parent {
            path.extend(["elements".to_owned(), parent.name.to_owned()]);
            cursor = parent;
        }
        path.reverse();
        Some(path)
    }
}

/// Schema compiler with caching
pub struct SchemaCompiler {
    /// Schema provider for loading raw schemas
    schema_provider: Arc<dyn SchemaProvider>,
    /// Cache of compiled schemas
    compiled_cache: moka::future::Cache<String, (u64, SharedCompiledSchema)>,
    generation: AtomicU64,
}

impl SchemaCompiler {
    /// Create a new schema compiler
    pub fn new(schema_provider: Arc<dyn SchemaProvider>) -> Self {
        Self {
            schema_provider,
            // Cache ~500 compiled schemas (covers most FHIR types)
            compiled_cache: moka::future::Cache::new(500),
            generation: AtomicU64::new(0),
        }
    }

    /// Access the underlying schema provider (e.g. to read a profile's base
    /// FHIR type without a full compile).
    pub fn schema_provider(&self) -> &Arc<dyn SchemaProvider> {
        &self.schema_provider
    }

    /// Get or compile a schema by name/URL
    pub async fn compile(&self, schema_name: &str) -> Result<SharedCompiledSchema, CompileError> {
        loop {
            let generation = self.generation.load(Ordering::Acquire);
            let cached = self
                .compiled_cache
                .try_get_with_by_ref(schema_name, async {
                    self.compile_internal(schema_name, &HashSet::new())
                        .await
                        .map(|schema| (generation, Arc::new(schema)))
                        .map_err(|error| (generation, error))
                })
                .await;
            let current = self.generation.load(Ordering::Acquire);
            match cached {
                Ok((cached_generation, schema)) if cached_generation == current => {
                    return Ok(schema);
                }
                Err(error) if error.0 == current => return Err(error.1.clone()),
                _ => {}
            }
            self.compiled_cache.invalidate(schema_name).await;
        }
    }

    /// Call after replacing/updating the provider's schema set. In-flight old
    /// compilations cannot repopulate the active generation with stale schemas.
    pub fn invalidate(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.compiled_cache.invalidate_all();
    }

    /// Internal compilation logic
    async fn compile_internal(
        &self,
        schema_name: &str,
        visiting: &HashSet<String>,
    ) -> Result<CompiledSchema, CompileError> {
        // 1. Load base schema (use get_schema_by_url to support both names and URLs)
        let schema = self
            .schema_provider
            .get_schema_by_url(schema_name)
            .await
            .ok_or_else(|| CompileError {
                message: format!("Schema not found: {}", schema_name),
                schema_name: Some(schema_name.to_string()),
            })?;

        self.compile_loaded(&schema, visiting, 0, None).await
    }

    #[async_recursion]
    async fn compile_loaded(
        &self,
        schema: &Arc<FhirSchema>,
        visiting: &HashSet<String>,
        depth: usize,
        parent: Option<&InlinePath<'_>>,
    ) -> Result<CompiledSchema, CompileError> {
        let root = InlinePath::root(&schema.url);
        let path = parent.unwrap_or(&root);
        // A concrete [x] alternative starts a new expansion chain. R6
        // Dosage.condition.valueDosage can repeat, but selecting a different
        // arm terminates it. Ordinary type cycles still fail in enter_schema.
        let visiting = if path.choice_owner.is_some() {
            Self::enter_schema(schema, &HashSet::new())?
        } else {
            Self::enter_schema(schema, visiting)?
        };

        // 2. Resolve inheritance chain and merge
        let chain = self.resolve_chain(schema).await?;
        let mut merged = self.merge_chain(&chain);
        if let Some(elements) = &mut merged.elements {
            self.link_contents(
                elements,
                &mut vec![merged.url.clone()],
                &mut HashMap::new(),
                0,
            )
            .await?;
        }

        // 3. Recursively expand all element types
        let elements = self
            .expand_elements(
                merged.elements.as_ref(),
                &visiting,
                depth,
                path,
                Some(&schema.url),
            )
            .await?;

        // 4. Evaluate the effective rules once. A derived profile can
        // replace an inherited invariant with the same key.
        let constraints = merged
            .constraint
            .iter()
            .flat_map(|rules| rules.iter())
            .map(|(key, rule)| self.convert_constraint(key, rule))
            .collect();

        // 5. Build required/excluded sets
        let required: HashSet<String> = merged
            .required
            .as_ref()
            .map(|r| r.iter().cloned().collect())
            .unwrap_or_default();

        let excluded: HashSet<String> = merged
            .excluded
            .as_ref()
            .map(|e| e.iter().cloned().collect())
            .unwrap_or_default();

        Ok(CompiledSchema {
            url: schema.url.clone(),
            type_name: schema.type_name.clone(),
            name: schema.name.clone(),
            elements,
            constraints,
            required,
            excluded,
            is_resource: schema.kind == "resource",
            kind: SchemaKind::parse(&schema.kind),
        })
    }

    fn enter_schema(
        schema: &FhirSchema,
        visiting: &HashSet<String>,
    ) -> Result<HashSet<String>, CompileError> {
        let identity = if schema.url.is_empty() {
            &schema.name
        } else {
            &schema.url
        };
        if visiting.contains(identity) || visiting.len() >= 128 {
            return Err(CompileError {
                message: format!("Recursive or excessively deep inline type expansion: {identity}"),
                schema_name: Some(schema.name.clone()),
            });
        }
        let mut visiting = visiting.clone();
        visiting.insert(identity.clone());

        Ok(visiting)
    }

    /// Resolve inheritance chain from base to derived
    async fn resolve_chain(
        &self,
        schema: &Arc<FhirSchema>,
    ) -> Result<Vec<Arc<FhirSchema>>, CompileError> {
        let mut chain = vec![schema.clone()];
        let mut visited = HashSet::from([schema.url.clone()]);
        while let Some(base_url) = chain.last().and_then(|current| current.base.as_ref()) {
            if !visited.insert(base_url.clone()) {
                break;
            }
            let Some(base) = self.schema_provider.get_schema_by_url(base_url).await else {
                break;
            };
            chain.push(base);
        }

        // Reverse so base comes first
        chain.reverse();

        // The R5 Base snapshot lists ele-1 with source=Element. Element and
        // Resource are siblings under Base, so this rule cannot originate on
        // Base. Correct the declaring schema before both profile merging and
        // invariant collection, including for previously persisted schemas.
        // https://hl7.org/fhir/R5/base.profile.json
        if let Some(root) = chain.first_mut()
            && root.url == "http://hl7.org/fhir/StructureDefinition/Base"
            && let Some(rule) = root.constraint.as_ref().and_then(|c| c.get("ele-1"))
            && rule.expression == "hasValue() or (children().count() > id.count())"
        {
            let base = Arc::make_mut(root);
            if let Some(rules) = &mut base.constraint {
                rules.remove("ele-1");
                if rules.is_empty() {
                    base.constraint = None;
                }
            }
        }
        Ok(chain)
    }

    /// Compare profile declarations without expanding every referenced type.
    /// An unresolved or cyclic base could supply missing constraints.
    pub(super) async fn profile_rules(
        &self,
        schema: &Arc<FhirSchema>,
    ) -> Option<FhirSchemaElement> {
        let chain = self.resolve_chain(schema).await.ok()?;
        if chain.first()?.base.is_some() {
            return None;
        }
        let merged = self.merge_chain(&chain);
        Some(FhirSchemaElement {
            elements: merged.elements,
            required: merged.required,
            excluded: merged.excluded,
            constraint: merged.constraint,
            ..Default::default()
        })
    }

    /// Merge inheritance chain into single schema
    fn merge_chain(&self, chain: &[Arc<FhirSchema>]) -> FhirSchema {
        if chain.is_empty() {
            return FhirSchema::default();
        }

        let mut merged = (*chain[0]).clone();

        Self::apply_core_errata(&mut merged);
        for schema in chain.iter().skip(1) {
            merged = self.merge_schemas(merged, schema);
            Self::apply_core_errata(&mut merged);
        }

        merged
    }

    /// Apply corrections to exact core expressions before profiles overlay them.
    /// Preserve the original schemas and any independently authored rules.
    fn apply_core_errata(schema: &mut FhirSchema) {
        // In R4 and R4B repeat.when is a collection. The original tim-9 put
        // it on the singleton side of `in`. Use R5's per-event test instead.
        // https://hl7.org/fhir/R5/datatypes-definitions.html#Timing.repeat.offset
        if schema.url == "http://hl7.org/fhir/StructureDefinition/Timing"
            && matches!(schema.version.as_deref(), Some("4.0.1" | "4.3.0"))
            && let Some(rule) = schema
                .elements
                .as_mut()
                .and_then(|m| m.get_mut("repeat"))
                .and_then(|e| e.constraint.as_mut())
                .and_then(|c| c.get_mut("tim-9"))
            && rule.expression
                == "offset.empty() or (when.exists() and ((when in ('C' | 'CM' | 'CD' | 'CV')).not()))"
        {
            rule.expression = "offset.empty() or (when.exists() and when.select($this in ('C' | 'CM' | 'CD' | 'CV')).allFalse())".into();
        }

        // The R4 day-precision check must also allow Period. Apply this
        // correction before overlaying any authored profile constraints.
        if schema.url == "http://hl7.org/fhir/StructureDefinition/vitalsigns"
            && schema.version.as_deref() == Some("4.0.1")
            && let Some(rule) = schema
                .elements
                .as_mut()
                .and_then(|e| e.get_mut("effective"))
                .and_then(|e| e.constraint.as_mut())
                .and_then(|rules| rules.get_mut("vs-1"))
            && rule.expression == "($this as dateTime).toString().length() >= 8"
        {
            rule.expression = "$this is dateTime implies $this.toString().length() >= 10".into();
        }

        // R4 que-12 says “more than one” but its expression says “> 2”.
        // https://hl7.org/fhir/R4B/questionnaire-definitions.html#Questionnaire.item.enableBehavior
        if schema.url == "http://hl7.org/fhir/StructureDefinition/Questionnaire"
            && schema.version.as_deref() == Some("4.0.1")
            && let Some(rule) = schema
                .elements
                .as_mut()
                .and_then(|m| m.get_mut("item"))
                .and_then(|e| e.constraint.as_mut())
                .and_then(|c| c.get_mut("que-12"))
            && rule.expression == "enableWhen.count() > 2 implies enableBehavior.exists()"
        {
            rule.expression = "enableWhen.count() > 1 implies enableBehavior.exists()".into();
        }
    }

    /// Merge two schemas (base + overlay)
    fn merge_schemas(&self, mut result: FhirSchema, overlay: &FhirSchema) -> FhirSchema {
        // Overlay takes precedence for metadata
        result.url = overlay.url.clone();
        result.name = overlay.name.clone();
        if overlay.version.is_some() {
            result.version = overlay.version.clone();
        }

        // Merge elements
        if let Some(overlay_elements) = &overlay.elements {
            let mut merged_elements = result.elements.unwrap_or_default();
            self.merge_element_maps(&mut merged_elements, overlay_elements);
            result.elements = Some(merged_elements);
        }

        // Union required elements
        if let Some(overlay_required) = &overlay.required {
            let mut required = result.required.unwrap_or_default();
            required.extend(overlay_required.iter().cloned());
            result.required = Some(required);
        }

        // Union excluded elements
        if let Some(overlay_excluded) = &overlay.excluded {
            let mut excluded = result.excluded.unwrap_or_default();
            excluded.extend(overlay_excluded.iter().cloned());
            result.excluded = Some(excluded);
        }

        // Union constraints (overlay takes precedence for same key)
        if let Some(overlay_constraints) = &overlay.constraint {
            let mut constraints = result.constraint.unwrap_or_default();
            for (key, constraint) in overlay_constraints {
                constraints.insert(key.clone(), constraint.clone());
            }
            result.constraint = Some(constraints);
        }

        result
    }

    fn merge_element_maps(
        &self,
        base: &mut HashMap<String, FhirSchemaElement>,
        overlay: &HashMap<String, FhirSchemaElement>,
    ) {
        for (stem, element) in overlay {
            if element.choices.is_some()
                && let Some(variants) = base.get(stem).and_then(|base| base.choices.clone())
            {
                // Older schemas can list variants without a reverse choiceOf
                // link. Preserve their membership before replacing the list.
                for variant in variants {
                    if let Some(element) = base.get_mut(&variant) {
                        element.choice_of.get_or_insert_with(|| stem.clone());
                    }
                }
            }
        }
        for (key, element) in overlay {
            if let Some(base_element) = base.get_mut(key) {
                *base_element = self.merge_elements(base_element, element);
            } else {
                base.insert(key.clone(), element.clone());
            }
        }
    }

    /// Merge two elements
    fn merge_elements(
        &self,
        base: &FhirSchemaElement,
        overlay: &FhirSchemaElement,
    ) -> FhirSchemaElement {
        let mut result = base.clone();

        if overlay.element_reference.is_some() {
            result.element_reference = overlay.element_reference.clone();
        }

        if overlay.content_reference_profile.is_some() {
            result.content_reference_profile = overlay.content_reference_profile.clone();
        }

        // Overlay cardinality
        if overlay.min.is_some() {
            result.min = overlay.min;
        }
        if overlay.max.is_some() {
            result.max = overlay.max;
        }
        if overlay.array.is_some() {
            result.array = overlay.array;
        }

        // Overlay binding
        if overlay.binding.is_some() {
            result.binding = overlay.binding.clone();
        }

        // Overlay pattern
        if overlay.pattern.is_some() {
            result.pattern = overlay.pattern.clone();
            result.pattern_exact = overlay.pattern_exact;
        }

        if let Some(limit) = &overlay.min_value {
            result.min_value = Some(limit.clone());
        }
        if let Some(limit) = &overlay.max_value {
            result.max_value = Some(limit.clone());
        }
        if let Some(limit) = overlay.max_length {
            result.max_length = Some(limit.min(result.max_length.unwrap_or(limit)));
        }

        // Overlay must_support
        if overlay.must_support.is_some() {
            result.must_support = overlay.must_support;
        }

        if overlay.bundled_only.is_some() {
            result.bundled_only = overlay.bundled_only;
        }
        // Overlay refers (reference targets)
        if overlay.refers.is_some() {
            result.refers = overlay.refers.clone();
        }

        // Overlay choice restrictions — profiles use this to narrow value[x] to
        // a single concrete type (e.g. humanname-own-prefix → ["valueString"]).
        // Without this, the base Extension.value choices list survives and any
        // valueXxx variant is accepted.
        if overlay.choices.is_some() {
            result.choices = overlay.choices.clone();
        }
        if overlay.choice_of.is_some() {
            result.choice_of = overlay.choice_of.clone();
        }

        // Overlay slicing: a profile slicing an element its base declares
        // (e.g. `content.extension:sqlText`) must keep its slices, else they
        // are never validated.
        if let Some(slicing) = &overlay.slicing {
            result.slicing = Some(match result.slicing.take() {
                Some(inherited) => self.merge_slicing(inherited, slicing),
                None => slicing.clone(),
            });
        }
        if overlay.url.is_some() {
            result.url = overlay.url.clone();
        }

        // Union required / excluded children and merge extension definitions.
        if let Some(overlay_required) = &overlay.required {
            let mut required = result.required.unwrap_or_default();
            for name in overlay_required {
                if !required.contains(name) {
                    required.push(name.clone());
                }
            }
            result.required = Some(required);
        }
        if let Some(overlay_excluded) = &overlay.excluded {
            let mut excluded = result.excluded.unwrap_or_default();
            for name in overlay_excluded {
                if !excluded.contains(name) {
                    excluded.push(name.clone());
                }
            }
            result.excluded = Some(excluded);
        }
        if let Some(overlay_extensions) = &overlay.extensions {
            result.extensions = Some(match (result.extensions.take(), overlay_extensions) {
                (Some(serde_json::Value::Object(mut base)), serde_json::Value::Object(over)) => {
                    for (key, extension) in over {
                        base.insert(key.clone(), extension.clone());
                    }
                    serde_json::Value::Object(base)
                }
                _ => overlay_extensions.clone(),
            });
        }

        // Overlay type narrowing (similar idea: profile may declare an explicit
        // type on what was a generic Element).
        if overlay.resource_types.is_some() {
            result.resource_types.clone_from(&overlay.resource_types);
        }
        if overlay.type_name.is_some() {
            result.type_name = overlay.type_name.clone();
        }

        // Merge nested elements
        if let Some(overlay_nested) = &overlay.elements {
            let mut nested = result.elements.unwrap_or_default();
            self.merge_element_maps(&mut nested, overlay_nested);
            result.elements = Some(nested);
        }

        // Union constraints
        if let Some(overlay_constraints) = &overlay.constraint {
            let mut constraints = result.constraint.unwrap_or_default();
            for (key, constraint) in overlay_constraints {
                constraints.insert(key.clone(), constraint.clone());
            }
            result.constraint = Some(constraints);
        }

        result
    }

    /// A differential can add or narrow a slice without repeating the
    /// discriminator and rules that were defined in a base profile.
    fn merge_slicing(
        &self,
        mut base: FhirSchemaSlicing,
        overlay: &FhirSchemaSlicing,
    ) -> FhirSchemaSlicing {
        if overlay
            .discriminator
            .as_ref()
            .is_some_and(|d| !d.is_empty())
        {
            base.discriminator.clone_from(&overlay.discriminator);
        }
        if overlay.rules.is_some() {
            base.rules.clone_from(&overlay.rules);
        }
        base.ordered = overlay.ordered.or(base.ordered);
        let Some(updates) = &overlay.slices else {
            return base;
        };
        let slices = base.slices.get_or_insert_with(HashMap::new);
        for (name, update) in updates {
            let mut slice = update.clone();
            if let Some(previous) = slices.remove(name) {
                slice.min = slice.min.or(previous.min);
                slice.max = slice.max.or(previous.max);
                slice.schema = match (previous.schema, slice.schema) {
                    (Some(old), Some(new)) => Some(self.merge_elements(&old, &new)),
                    (old, new) => new.or(old),
                };
                if slice
                    .match_value
                    .as_ref()
                    .is_none_or(|v| v.as_object().is_some_and(|o| o.is_empty()))
                {
                    slice.match_value = previous.match_value;
                }
            }
            // Conversion saw only the differential. Rebuild an empty matcher
            // with the inherited discriminator before compiling it.
            if let Some(discriminator) = &base.discriminator
                && slice
                    .match_value
                    .as_ref()
                    .is_none_or(|v| v.as_object().is_some_and(|o| o.is_empty()))
                && let Some(schema) = &slice.schema
                && let Ok(value) = serde_json::to_value(schema)
            {
                slice.match_value = Some(crate::stack_processor::build_match_for_slice(
                    &serde_json::json!({"discriminator":discriminator}),
                    &value,
                ));
            }
            slices.insert(name.clone(), slice);
        }
        base
    }

    /// Recursively expand element types inline
    #[async_recursion]
    async fn expand_elements(
        &self,
        elements: Option<&HashMap<String, FhirSchemaElement>>,
        visiting: &HashSet<String>,
        depth: usize,
        parent: &InlinePath<'_>,
        owner: Option<&str>,
    ) -> Result<HashMap<String, CompiledElement>, CompileError> {
        let Some(elements) = elements else {
            return Ok(HashMap::new());
        };

        let mut result = HashMap::new();

        for (name, element) in elements {
            // An overlay can narrow a choice without redeclaring the inherited
            // concrete elements it disallows.
            let mut path = InlinePath {
                parent: Some(parent),
                name,
                choice_owner: None,
            };
            if let Some(stem) = element.choice_of.as_deref()
                && let Some(allowed) = elements.get(stem).and_then(|stem| stem.choices.as_ref())
            {
                if !allowed.contains(name) {
                    continue;
                }
                path.choice_owner = owner.filter(|url| !url.is_empty());
            }
            let compiled = self.expand_element(&path, element, visiting, depth).await?;
            result.insert(name.clone(), compiled);
        }

        Ok(result)
    }

    /// Expand a single element
    #[async_recursion]
    async fn expand_element(
        &self,
        path: &InlinePath<'_>,
        element: &FhirSchemaElement,
        visiting: &HashSet<String>,
        depth: usize,
    ) -> Result<CompiledElement, CompileError> {
        let name = path.name;
        let mut element_reference = element.element_reference.clone();
        if depth >= MAX_EXPANSION_DEPTH {
            return Err(CompileError {
                message: format!("Recursive or excessively deep inline element expansion: {name}"),
                schema_name: element.type_name.clone(),
            });
        }
        // A single concrete resource supplies the base fields for an inline
        // differential. Preserve the dynamic resource boundary for validation.
        let overlay_type = match (
            element.type_name.as_deref(),
            element.resource_types.as_deref(),
        ) {
            (Some("Resource"), Some([only]))
                if only.code != "Resource" && element.elements.is_some() =>
            {
                Some(only.code.as_str())
            }
            _ => None,
        };
        let type_info = if overlay_type.is_some() {
            CompiledTypeInfo::Resource
        } else {
            self.determine_type_info(element)
        };
        let mut children = HashMap::new();
        let mut required = element.required.clone().unwrap_or_default();

        // Expand nested elements based on type
        match (&type_info, overlay_type) {
            (
                CompiledTypeInfo::Coding
                | CompiledTypeInfo::Attachment
                | CompiledTypeInfo::BackboneElement
                | CompiledTypeInfo::Complex,
                _,
            )
            | (CompiledTypeInfo::Resource, Some(_)) => {
                // An overlay on a Reference (`target.reference`) leaves it its other elements.
                if let Some(type_name) = overlay_type.or(element.type_name.as_deref())
                    && (Self::should_expand_named_type(type_name)
                        || (type_name == "Reference" && element.elements.is_some()))
                {
                    if let Some(nested) = &element.elements {
                        if let Some(type_schema) =
                            self.schema_provider.get_schema_by_url(type_name).await
                        {
                            // An explicit overlay can reuse a named base at multiple
                            // finite nesting levels (e.g. BackboneElement). A repeated
                            // base name alone is not a cycle here. Bound total expansion
                            // depth, including children introduced by the base schema.
                            // The overlay constrains elements the type may
                            // inherit (an Attachment's `extension` comes from
                            // Element): merge it over the type's whole chain,
                            // so an inherited element keeps its cardinality.
                            let chain = self.resolve_chain(&type_schema).await?;
                            let merged = self.merge_chain(&chain);
                            if overlay_type.is_none() {
                                required.extend(merged.required.unwrap_or_default());
                            }
                            let mut merged_children = merged.elements.unwrap_or_default();
                            self.merge_element_maps(&mut merged_children, nested);
                            // The embedded schema walk handles all unconstrained fields.
                            if overlay_type.is_some() {
                                merged_children.retain(|key, _| nested.contains_key(key));
                            }
                            children = Box::pin(self.expand_elements(
                                Some(&merged_children),
                                visiting,
                                depth + 1,
                                path,
                                None,
                            ))
                            .await?;
                        } else {
                            children = Box::pin(self.expand_elements(
                                Some(nested),
                                visiting,
                                depth + 1,
                                path,
                                None,
                            ))
                            .await?;
                        }
                    } else if let Some(target) = path.recursive_choice() {
                        element_reference = Some(target);
                    } else if let Some(type_schema) =
                        self.schema_provider.get_schema_by_url(type_name).await
                    {
                        // Never await another root's in-flight cache entry:
                        // concurrent A -> B and B -> A must not deadlock.
                        let compiled = self
                            .compile_loaded(&type_schema, visiting, depth + 1, Some(path))
                            .await?;
                        required.extend(compiled.required.iter().cloned());
                        children = compiled.elements;
                    }
                } else if let Some(nested) = &element.elements {
                    children = Box::pin(self.expand_elements(
                        Some(nested),
                        visiting,
                        depth + 1,
                        path,
                        None,
                    ))
                    .await?;
                }
            }
            _ => {
                // Primitives, References, Resources don't have children to expand
            }
        }

        // Extract constraints
        let constraints = self.extract_element_constraints(element);

        // Extract binding
        let binding = element.binding.as_ref().map(|b| CompiledBinding {
            value_set: b.value_set.clone().unwrap_or_default(),
            strength: BindingStrength::parse(&b.strength),
            description: b.binding_name.clone(),
        });

        // Compile slicing if present
        let mut slicing = element.slicing.as_ref().map(|s| self.compile_slicing(s));
        if let (Some(compiled), Some(source)) = (slicing.as_mut(), element.slicing.as_ref()) {
            Box::pin(self.compile_slice_contents(element, source, compiled, visiting, depth)).await;
        }

        required.sort();
        required.dedup();
        Ok(CompiledElement {
            name: name.to_string(),
            type_info,
            is_array: element.array.unwrap_or(false),
            min: element.min.unwrap_or(0),
            required,
            max: element.max,
            children,
            element_reference,
            unresolved_content_profile: element.content_reference_profile.as_deref().map(Arc::from),
            binding,
            resource_types: if let Some(types) = &element.resource_types {
                Some(Box::new(
                    self.compile_resource_types(types, visiting, depth).await,
                ))
            } else {
                None
            },
            reference_targets: element.refers.clone(),
            invariant_type: element
                .type_name
                .as_deref()
                .filter(|name| {
                    !constraints.is_empty()
                        && !is_primitive_type(name)
                        && !matches!(*name, "Resource" | "BackboneElement" | "Element")
                })
                .map(Arc::from),
            constraints,
            pattern: element.pattern.as_ref().map(|p| p.value.clone()),
            pattern_exact: element.pattern_exact.unwrap_or(false),
            limits: (element.min_value.is_some()
                || element.max_value.is_some()
                || element.max_length.is_some())
            .then(|| {
                Arc::new(super::CompiledLimits {
                    minimum: element.min_value.as_deref().cloned(),
                    maximum: element.max_value.as_deref().cloned(),
                    max_length: element.max_length,
                })
            }),
            choices: element.choices.clone(),
            slicing,
            short: element.short.clone(),
            must_support: element.must_support.unwrap_or(false),
            is_modifier: element.is_modifier.unwrap_or(false),
        })
    }

    /// Whether an element's named type should be expanded into child elements.
    fn should_expand_named_type(type_name: &str) -> bool {
        !is_primitive_type(type_name) && type_name != "Resource" && type_name != "Reference"
    }

    /// Determine the type info for an element
    fn determine_type_info(&self, element: &FhirSchemaElement) -> CompiledTypeInfo {
        // A primitive stays one whatever its overlay says: what a profile constrains in it
        // (`questionnaire.extension`) lives in `_questionnaire`.
        if let Some(ptype) = element.type_name.as_deref().and_then(PrimitiveType::parse) {
            return CompiledTypeInfo::Primitive(ptype);
        }

        if element.type_name.as_deref() == Some("Coding") {
            return CompiledTypeInfo::Coding;
        }
        if element.type_name.as_deref() == Some("Attachment") {
            return CompiledTypeInfo::Attachment;
        }

        // Check for inline elements first (BackboneElement)
        if element.elements.is_some() {
            return CompiledTypeInfo::BackboneElement;
        }

        let Some(type_name) = &element.type_name else {
            // No type declared: a profile overlay refining only metadata. It is
            // not a complex element — treating it as one would demand an object
            // where the base schema says, for instance, `string`.
            return CompiledTypeInfo::Unspecified;
        };

        // Check for primitive
        if let Some(ptype) = PrimitiveType::parse(type_name) {
            return CompiledTypeInfo::Primitive(ptype);
        }

        // Check for special types
        match type_name.as_str() {
            "Reference" => CompiledTypeInfo::Reference,
            "Resource" => CompiledTypeInfo::Resource,
            "Extension" => CompiledTypeInfo::Extension,
            "BackboneElement" => CompiledTypeInfo::BackboneElement,
            _ => CompiledTypeInfo::Complex,
        }
    }

    /// Extract constraints from element
    fn extract_element_constraints(&self, element: &FhirSchemaElement) -> Vec<CompiledConstraint> {
        let Some(constraints) = &element.constraint else {
            return Vec::new();
        };

        constraints
            .iter()
            .map(|(key, c)| self.convert_constraint(key, c))
            .collect()
    }

    /// Convert FhirSchemaConstraint to CompiledConstraint
    fn convert_constraint(
        &self,
        key: &str,
        constraint: &FhirSchemaConstraint,
    ) -> CompiledConstraint {
        CompiledConstraint {
            key: key.to_string(),
            expression: constraint.expression.clone(),
            human: constraint.human.clone(),
            severity: ConstraintSeverity::parse(&constraint.severity),
        }
    }

    /// Compile slicing definition
    /// The content of each slice: the sliced element with the slice's schema over it.
    /// Extensions are slices too, and are checked by their definitions. A slice that does not
    /// compile keeps what the slicing itself checks.
    async fn compile_slice_contents(
        &self,
        element: &FhirSchemaElement,
        slicing: &FhirSchemaSlicing,
        compiled: &mut CompiledSlicing,
        visiting: &HashSet<String>,
        depth: usize,
    ) {
        let Some(slices) = &slicing.slices else {
            return;
        };
        for (name, slice) in slices {
            let Some(schema) = &slice.schema else {
                continue;
            };
            if element.type_name.as_deref() == Some("Extension") {
                // General Extension validation is separate. Retain local
                // value[x] requirements without recursively expanding Extension.
                if let Some(values) = &schema.elements
                    && let Some(target) = compiled.slices.get_mut(name)
                {
                    let mut overlay = CompiledElement {
                        type_info: CompiledTypeInfo::Extension,
                        ..Default::default()
                    };
                    for (key, value) in values {
                        if key.starts_with("value")
                            && let Some(required) = &value.required
                        {
                            overlay.children.insert(
                                key.clone(),
                                CompiledElement {
                                    required: required.clone(),
                                    ..Default::default()
                                },
                            );
                        }
                    }
                    if !overlay.children.is_empty() {
                        target.content = Some(Box::new(overlay));
                    }
                }
                continue;
            }
            let mut base = element.clone();
            base.slicing = None;
            let mut merged = self.merge_elements(&base, schema);
            merged.slicing = None;
            merged.array = Some(false);
            let content = Box::pin(self.expand_element(
                &InlinePath::root(name),
                &merged,
                visiting,
                depth + 1,
            ))
            .await;
            if let (Ok(mut content), Some(target)) = (content, compiled.slices.get_mut(name)) {
                for d in &compiled.discriminators {
                    if !matches!(
                        d.discriminator_type,
                        DiscriminatorType::Type | DiscriminatorType::Profile
                    ) {
                        continue;
                    }
                    if d.discriminator_type == DiscriminatorType::Profile
                        && matches!(d.path.as_str(), "resolve()" | "$this.resolve()")
                        && content.type_info == CompiledTypeInfo::Reference
                        && let Some(profiles) =
                            content.reference_targets.as_ref().filter(|v| !v.is_empty())
                    {
                        let allowed = crate::types::StructureDefinitionType {
                            code: "Resource".into(),
                            profile: Some(profiles.clone()),
                            target_profile: None,
                            aggregation: None,
                            extension: None,
                        };
                        let mut types = self
                            .compile_resource_types(&[allowed], visiting, depth + 1)
                            .await;
                        types.discriminator = Some(DiscriminatorType::Profile);
                        content.resource_types = Some(Box::new(types));
                        continue;
                    }
                    let field = match d.path.as_str() {
                        "$this" => Some(&mut content),
                        "resource" => content.children.get_mut("resource"),
                        _ => None,
                    };
                    if let Some(types) = field.and_then(|f| f.resource_types.as_mut()) {
                        types.discriminator = Some(d.discriminator_type);
                    }
                }
                target.content = Some(Box::new(content));
            }
        }
    }

    fn compile_slicing(&self, slicing: &FhirSchemaSlicing) -> CompiledSlicing {
        // Compile discriminators
        let discriminators = slicing
            .discriminator
            .as_ref()
            .map(|discs| {
                discs
                    .iter()
                    .map(|d| CompiledDiscriminator {
                        discriminator_type: DiscriminatorType::parse(&d.type_name),
                        path: d.path.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();

        // Compile slices
        let slices = slicing
            .slices
            .as_ref()
            .map(|slice_map| {
                slice_map
                    .iter()
                    .map(|(name, slice_def)| {
                        // The slice's binding: slices told apart by a binding alone (US
                        // Core's Condition.category) are classified with it. The rest of
                        // the slice's schema is not compiled here.
                        let schema = slice_def
                            .schema
                            .as_ref()
                            .and_then(|schema| schema.binding.as_ref())
                            .map(|b| {
                                Box::new(CompiledElement {
                                    binding: Some(CompiledBinding {
                                        value_set: b.value_set.clone().unwrap_or_default(),
                                        strength: BindingStrength::parse(&b.strength),
                                        description: b.binding_name.clone(),
                                    }),
                                    ..CompiledElement::default()
                                })
                            });
                        let compiled_slice = CompiledSlice {
                            name: name.clone(),
                            match_value: slice_def.match_value.clone(),
                            min: slice_def.min,
                            max: slice_def.max,
                            schema,
                            content: None,
                        };
                        (name.clone(), compiled_slice)
                    })
                    .collect()
            })
            .unwrap_or_default();

        CompiledSlicing {
            rules: SlicingRules::parse(slicing.rules.as_deref().unwrap_or("open")),
            ordered: slicing.ordered.unwrap_or(false),
            discriminators,
            slices,
        }
    }
}

impl Default for FhirSchema {
    fn default() -> Self {
        Self {
            url: String::new(),
            version: None,
            name: String::new(),
            type_name: String::new(),
            kind: "complex-type".to_string(),
            derivation: None,
            base: None,
            abstract_type: None,
            class: String::new(),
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
        }
    }
}
