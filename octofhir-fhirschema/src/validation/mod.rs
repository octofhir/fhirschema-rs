//! FHIR Schema Validation Engine
//!
//! This module implements the FHIR Schema validation algorithm as specified
//! in the FHIR Schema documentation. It provides comprehensive validation
//! including schemata resolution, data element validation, and constraint checking.
//!
//! ## Architecture
//!
//! The validation system uses pre-compiled schemas for performance:
//! - `CompiledSchema` - Schema with all nested types inlined
//! - `SchemaCompiler` - Lazily compiles and caches schemas
//! - `FhirValidator` - Fast validator using compiled schemas

mod attachment;
mod batch;
pub use batch::PreparedValidation;
use batch::Roots;
mod bounds;
mod bundle;
mod extension_context;
mod guides;
mod json_input;
mod measures;
pub use json_input::{ResourceJsonError, SourceIssue, parse_resource_json};
mod core_codings;
mod local_terminology;
pub use local_terminology::LocalTerminology;
pub mod compiled;
pub mod compiler;
mod definition;
mod prepared;
mod resources;
mod search;
mod slicing;
mod terminology_resources;
mod xhtml;
use resources::Scope;
pub mod questionnaire;

pub use compiled::*;
pub use compiler::*;
pub use definition::interfaces::StructureInterfaces;
pub use questionnaire::{QrStrictness, QuestionnaireProvider};

use crate::reference::{ReferenceResolver, ReferenceResult, reference_type_str};
use crate::terminology::{TerminologyError, TerminologyService};
use crate::types::{FhirSchema, FhirSchemaSlicing, ValidationError, ValidationResult};
use async_trait::async_trait;
use octofhir_fhir_model::FhirPathEvaluator;
use regex::Regex;
use serde_json::Value as JsonValue;
use std::borrow::{Borrow, Cow};
use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, LazyLock, OnceLock};

/// Only the active ancestors are retained. A wide array shares one iterator
/// and one path buffer across all its items.
enum NestedChildren<'a> {
    Fields(serde_json::map::Iter<'a>),
    Items(std::iter::Enumerate<std::slice::Iter<'a, JsonValue>>),
}

struct NestedFrame<'json, 'schema> {
    children: NestedChildren<'json>,
    scope: Scope<'schema>,
    path_len: usize,
}

impl<'json, 'schema> NestedFrame<'json, 'schema> {
    fn next(&mut self, path: &mut String) -> Option<(&'json JsonValue, Scope<'schema>)> {
        path.truncate(self.path_len);
        match &mut self.children {
            NestedChildren::Fields(fields) => {
                for (key, child) in fields {
                    if !child.is_object() && !child.is_array() {
                        continue;
                    }
                    let scope = self.scope.child(key);
                    if !FhirValidator::needs_nested_walk(child, scope) {
                        continue;
                    }
                    if !path.is_empty() {
                        path.push('.');
                    }
                    path.push_str(key);
                    return Some((child, scope));
                }
            }
            NestedChildren::Items(items) => {
                for (i, item) in items {
                    if FhirValidator::needs_nested_walk(item, self.scope) {
                        write!(path, "[{i}]").unwrap();
                        return Some((item, self.scope));
                    }
                }
            }
        }
        None
    }
}

/// Shared context for traversing profile rules against a single resource.
#[derive(Clone, Copy)]
struct ConstraintContext<'a> {
    root: &'a HashMap<String, CompiledElement>,
    variables: &'a HashMap<String, Arc<JsonValue>>,
    invariants: bool,
    bindings: bool,
}

impl<'a> ConstraintContext<'a> {
    /// Resolve content references before deciding which rules apply. Keep JSON
    /// order so that constraint and terminology diagnostics stay interleaved.
    fn fields(
        self,
        obj: &'a serde_json::Map<String, JsonValue>,
        elements: &'a HashMap<String, CompiledElement>,
        root: bool,
    ) -> impl Iterator<Item = (&'a str, &'a JsonValue, &'a CompiledElement)> {
        obj.iter().filter_map(move |(key, value)| {
            if key.starts_with('_') || (root && key == "resourceType") {
                return None;
            }
            let element = elements.get(key).filter(|e| e.choices.is_none())?;
            let element = FhirValidator::content(self.root, element);
            let check_invariants = self.invariants && !element.constraints.is_empty();
            let check_binding = self.bindings
                && element
                    .binding
                    .as_ref()
                    .is_some_and(|binding| binding.strength == BindingStrength::Required);
            (!element.children.is_empty() || check_invariants || check_binding).then_some((
                key.as_str(),
                value,
                element,
            ))
        })
    }
}

/// Keep inconclusive terminology lookups separate from failed constraints.
struct ConstraintIssues<'a> {
    errors: &'a mut Vec<ValidationError>,
    warnings: &'a mut Vec<ValidationError>,
}

/// Default maximum recursion depth for `targetProfile` conformance validation.
/// A referenced resource may itself carry references with their own
/// `targetProfile`; this bounds how deep the transitive check descends.
const DEFAULT_MAX_REFERENCE_DEPTH: usize = 5;

/// A Reference site discovered during structural validation, paired with the
/// `targetProfile` canonical URLs declared for it. Consumed by the async
/// `targetProfile` conformance phase.
#[derive(Debug, Clone)]
struct RefCheck<'a> {
    /// JSON path of the `reference` string (for error location).
    path: String,
    /// The literal reference string (e.g. `Patient/123`).
    reference: &'a str,
    resource_type: &'a str,
    /// Declared targetProfile canonical URLs (OR-semantics: the referenced
    /// resource must conform to at least one).
    targets: &'a [String],
}

/// Whether a reference to `resource_type` satisfies a base-type target. The
/// abstract bases cover their subtypes: every resource is a `Resource`, and all
/// but `Bundle`, `Binary` and `Parameters` are `DomainResource`s.
fn base_type_covers(base: &str, resource_type: &str) -> bool {
    match base {
        "Resource" => true,
        "DomainResource" => !matches!(resource_type, "Bundle" | "Binary" | "Parameters"),
        _ => base == resource_type,
    }
}

/// Whether a resource declaring `declared` in `meta.profile` claims conformance
/// to the `target` canonical.
///
/// Canonicals on either side may carry a `|version` suffix. An unversioned
/// canonical matches any version of the same URL — that is the FHIR canonical
/// reference rule, and the common shape in practice, where `meta.profile` pins a
/// version and the `targetProfile` does not (or the reverse). Two *different*
/// explicit versions do not match.
fn declares_profile(declared: &[String], target: &str) -> bool {
    let split = |canonical: &str| -> (String, Option<String>) {
        match canonical.split_once('|') {
            Some((url, version)) => (url.to_string(), Some(version.to_string())),
            None => (canonical.to_string(), None),
        }
    };
    let (target_url, target_version) = split(target);
    declared.iter().any(|d| {
        let (declared_url, declared_version) = split(d);
        declared_url == target_url
            && match (&declared_version, &target_version) {
                (Some(a), Some(b)) => a == b,
                _ => true,
            }
    })
}

// FHIR R4 primitive type regexes (anchored full-match)
// Source: https://www.hl7.org/fhir/R4/datatypes.html
const INT32_MIN: i64 = -2_147_483_648;
const INT32_MAX: i64 = 2_147_483_647;

static RE_DATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([0-9]([0-9]([0-9][1-9]|[1-9]0)|[1-9]00)|[1-9]000)(-(0[1-9]|1[0-2])(-(0[1-9]|[1-2][0-9]|3[0-1]))?)?$").unwrap()
});
static RE_DATETIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([0-9]([0-9]([0-9][1-9]|[1-9]0)|[1-9]00)|[1-9]000)(-(0[1-9]|1[0-2])(-(0[1-9]|[1-2][0-9]|3[0-1])(T([01][0-9]|2[0-3]):[0-5][0-9]:([0-5][0-9]|60)(\.[0-9]{1,9})?(Z|[+\-]((0[0-9]|1[0-3]):[0-5][0-9]|14:00)))?)?)?$").unwrap()
});
static RE_INSTANT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([0-9]([0-9]([0-9][1-9]|[1-9]0)|[1-9]00)|[1-9]000)-(0[1-9]|1[0-2])-(0[1-9]|[1-2][0-9]|3[0-1])T([01][0-9]|2[0-3]):[0-5][0-9]:([0-5][0-9]|60)(\.[0-9]{1,9})?(Z|[+\-]((0[0-9]|1[0-3]):[0-5][0-9]|14:00))$").unwrap()
});
static RE_TIME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^([01][0-9]|2[0-3]):[0-5][0-9]:([0-5][0-9]|60)(\.[0-9]{1,9})?$").unwrap()
});
static RE_CODE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[^\s]+(\s[^\s]+)*$").unwrap());
static RE_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[A-Za-z0-9\-\.]{1,64}$").unwrap());
static RE_OID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^urn:oid:[0-2](\.(0|[1-9][0-9]*))+$").unwrap());
static RE_UUID: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r"^urn:uuid:[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$",
    )
    .unwrap()
});

fn is_absolute_uri(uri: &str) -> bool {
    uri.split_once(':').is_some_and(|(scheme, rest)| {
        scheme
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
            && scheme
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'))
            && !rest.is_empty()
            && (!matches!(scheme, "http" | "https")
                || rest
                    .strip_prefix("//")
                    .is_some_and(|s| !s.is_empty() && !s.starts_with(['/', '?', '#'])))
    })
}

/// Calendar validity for a FHIR date/dateTime/instant date portion. Accepts
/// partial dates (`YYYY`, `YYYY-MM`) — only `YYYY-MM-DD` triggers a day-level
/// check (e.g. rejects `2024-02-31`, `2023-02-29`).
fn is_valid_calendar_date(s: &str) -> bool {
    if s.len() < 10 {
        return true;
    }
    let year: i32 = match s[0..4].parse() {
        Ok(y) => y,
        Err(_) => return false,
    };
    let month: u32 = match s[5..7].parse() {
        Ok(m) => m,
        Err(_) => return false,
    };
    let day: u32 = match s[8..10].parse() {
        Ok(d) => d,
        Err(_) => return false,
    };
    chrono::NaiveDate::from_ymd_opt(year, month, day).is_some()
}

// =============================================================================
// Schema Provider Trait for Lazy/Async Schema Loading
// =============================================================================

/// Trait for async schema lookup, enabling lazy loading from external sources.
///
/// This trait allows the validator to fetch schemas on-demand from sources like
/// databases or cached providers (e.g., OctoFhirModelProvider with Moka cache).
///
/// # Example
/// ```ignore
/// #[async_trait]
/// impl SchemaProvider for MyModelProvider {
///     async fn get_schema(&self, name: &str) -> Option<Arc<FhirSchema>> {
///         // Lookup from cache, load from DB if needed
///         self.cached_get_schema(name).await
///     }
/// }
/// ```
#[async_trait]
pub trait SchemaProvider: Send + Sync {
    /// Get a schema by name or URL.
    /// Returns Arc for efficient sharing without cloning the full schema.
    async fn get_schema(&self, name: &str) -> Option<Arc<FhirSchema>>;

    /// Get a schema by URL (optional, default delegates to get_schema).
    async fn get_schema_by_url(&self, url: &str) -> Option<Arc<FhirSchema>> {
        self.get_schema(url).await
    }
}

// =============================================================================
// InMemorySchemaProvider - Simple provider for tests
// =============================================================================

/// Store just a shared schema pointer per canonical URL. Hash and compare the
/// borrowed URL so both indexing and lookup avoid copying the URL string.
struct SchemaByUrl(Arc<FhirSchema>);

impl Borrow<str> for SchemaByUrl {
    fn borrow(&self) -> &str {
        &self.0.url
    }
}

impl Hash for SchemaByUrl {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.0.url.hash(state);
    }
}

impl PartialEq for SchemaByUrl {
    fn eq(&self, other: &Self) -> bool {
        self.0.url == other.0.url
    }
}

impl Eq for SchemaByUrl {}

/// In-memory schema provider for testing.
///
/// Holds schemas in a HashMap and provides them synchronously wrapped in async.
/// Useful for unit tests where schemas are loaded upfront.
///
/// # Example
/// ```ignore
/// let mut provider = InMemorySchemaProvider::new();
/// provider.add_schema("Patient", patient_schema);
/// provider.add_schema("Observation", observation_schema);
///
/// let validator = FhirValidator::new(Arc::new(provider));
/// ```
pub struct InMemorySchemaProvider {
    schemas: HashMap<String, Arc<FhirSchema>>,
    // Only needed for lookups that miss the direct key.
    by_url: OnceLock<HashSet<SchemaByUrl>>,
}

impl InMemorySchemaProvider {
    /// Create a new empty in-memory provider.
    pub fn new() -> Self {
        Self::from_map(HashMap::new())
    }

    /// Create from a pre-built schema map.
    pub fn from_map(schemas: HashMap<String, Arc<FhirSchema>>) -> Self {
        Self {
            schemas,
            by_url: OnceLock::new(),
        }
    }

    /// Add a schema to the provider.
    pub fn add_schema(&mut self, name: impl Into<String>, schema: Arc<FhirSchema>) {
        self.schemas.insert(name.into(), schema);
        // Replacements can expose another schema with the old canonical URL.
        self.by_url.take();
    }

    /// Add a schema, taking ownership (will wrap in Arc).
    pub fn add_schema_owned(&mut self, name: impl Into<String>, schema: FhirSchema) {
        self.add_schema(name, Arc::new(schema));
    }

    fn lookup(&self, url: &str) -> Option<&Arc<FhirSchema>> {
        if let Some(schema) = self.schemas.get(url) {
            return Some(schema);
        }
        let by_url = self.by_url.get_or_init(|| {
            let mut index = HashSet::with_capacity(self.schemas.len());
            for schema in self.schemas.values() {
                // HashSet::insert keeps the first match in map iteration order.
                index.insert(SchemaByUrl(schema.clone()));
            }
            index
        });
        by_url.get(url).map(|schema| &schema.0)
    }

    /// Get all schema names in the provider.
    pub fn schema_names(&self) -> Vec<&String> {
        self.schemas.keys().collect()
    }

    /// Check if a schema exists.
    pub fn has_schema(&self, name: &str) -> bool {
        self.schemas.contains_key(name)
    }
}

impl Default for InMemorySchemaProvider {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl SchemaProvider for InMemorySchemaProvider {
    async fn get_schema(&self, name: &str) -> Option<Arc<FhirSchema>> {
        self.schemas.get(name).cloned()
    }

    async fn get_schema_by_url(&self, url: &str) -> Option<Arc<FhirSchema>> {
        self.lookup(url).cloned()
    }
}

/// Only validators built over an immutable schema set can rule out an
/// optional profile synchronously. Reuse the provider's own lookup order.
trait StaticSchemaIndex: SchemaProvider {
    fn contains_profile(&self, url: &str) -> bool;
}

impl StaticSchemaIndex for InMemorySchemaProvider {
    fn contains_profile(&self, url: &str) -> bool {
        self.lookup(url).is_some()
    }
}

impl StaticSchemaIndex for crate::FhirSchemaModelProvider {
    fn contains_profile(&self, url: &str) -> bool {
        self.get_schema_by_url_or_name(url).is_some()
    }
}

/// What a Reference may hold, in every FHIR version.
const REFERENCE_ELEMENTS: [&str; 6] = [
    "id",
    "extension",
    "reference",
    "type",
    "identifier",
    "display",
];

/// Check relative conditional references of the form ResourceType?name=value.
/// Absolute URLs, fragment references and REST identities are separate forms.
/// Split before decoding so an escaped delimiter stays part of the value.
fn malformed_conditional_reference(reference: &str) -> bool {
    let Some((kind, query)) = reference.split_once('?') else {
        return false;
    };
    if !kind.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
        || !kind.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return false;
    }

    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(?:[A-Za-z0-9_.:-]|%[A-Fa-f0-9]{2})+$").unwrap());
    let mut found = false;
    for pair in query.split('&').filter(|pair| !pair.is_empty()) {
        let Some((name, value)) = pair.split_once('=') else {
            return true;
        };
        if !NAME.is_match(name) || value.contains('=') || value.contains(char::is_whitespace) {
            return true;
        }
        found = true;
    }
    !found
}

/// Error codes for FHIR Schema validation (following FS001-FS011 pattern)
#[derive(Debug, Clone, PartialEq)]
pub enum FhirSchemaErrorCode {
    UnknownElement = 1001,
    UnknownSchema = 1002,
    ExpectedArray = 1003,
    UnexpectedArray = 1004,
    UnknownKeyword = 1005,
    WrongType = 1006,
    SlicingUnmatched = 1007,
    SlicingAmbiguous = 1008,
    SliceCardinality = 1009,
    ConstraintViolation = 1010,
    CardinalityViolation = 1011,
    BindingViolation = 1012,
    ReferenceTypeViolation = 1013,
    InvalidValue = 1014,
    ReferenceNotFound = 1015,
    QuestionnaireViolation = 1016,
    ReferenceTargetProfileMismatch = 1017,
}

impl std::fmt::Display for FhirSchemaErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FhirSchemaErrorCode::UnknownElement => write!(f, "FS1001"),
            FhirSchemaErrorCode::UnknownSchema => write!(f, "FS1002"),
            FhirSchemaErrorCode::ExpectedArray => write!(f, "FS1003"),
            FhirSchemaErrorCode::UnexpectedArray => write!(f, "FS1004"),
            FhirSchemaErrorCode::UnknownKeyword => write!(f, "FS1005"),
            FhirSchemaErrorCode::WrongType => write!(f, "FS1006"),
            FhirSchemaErrorCode::SlicingUnmatched => write!(f, "FS1007"),
            FhirSchemaErrorCode::SlicingAmbiguous => write!(f, "FS1008"),
            FhirSchemaErrorCode::SliceCardinality => write!(f, "FS1009"),
            FhirSchemaErrorCode::ConstraintViolation => write!(f, "FS1010"),
            FhirSchemaErrorCode::CardinalityViolation => write!(f, "FS1011"),
            FhirSchemaErrorCode::BindingViolation => write!(f, "FS1012"),
            FhirSchemaErrorCode::ReferenceTypeViolation => write!(f, "FS1013"),
            FhirSchemaErrorCode::InvalidValue => write!(f, "FS1014"),
            FhirSchemaErrorCode::ReferenceNotFound => write!(f, "FS1015"),
            FhirSchemaErrorCode::QuestionnaireViolation => write!(f, "FS1016"),
            FhirSchemaErrorCode::ReferenceTargetProfileMismatch => write!(f, "FS1017"),
        }
    }
}

/// Cached element information from schema lookup (single pass optimization).
/// Collects all needed info about an element in one iteration over schemata.
#[derive(Debug, Default)]
pub struct ElementInfo {
    /// Whether the element is expected to be an array
    pub is_array: bool,
    /// Slicing definition if present
    pub slicing: Option<FhirSchemaSlicing>,
}

/// Result of classifying a single array item against slice definitions
#[derive(Debug, Clone, PartialEq)]
pub enum SliceClassification {
    /// Item matched exactly one slice
    Matched(String),
    /// Item matched no slices
    Unmatched,
    /// Item matched multiple slices (ambiguous - indicates profile error)
    Ambiguous(Vec<String>),
}

// =============================================================================
// FhirValidator - High-performance validator using pre-compiled schemas
// =============================================================================

/// High-performance FHIR validator using pre-compiled schemas with lazy loading.
///
/// Schemas are loaded and compiled on-demand via `SchemaProvider` and cached
/// for subsequent validations. This avoids loading all FHIR schemas upfront.
pub struct FhirValidator {
    /// Schema compiler with caching
    compiler: SchemaCompiler,
    /// The same provider shared with the compiler, when its schema set is fixed.
    static_index: Option<Arc<dyn StaticSchemaIndex>>,
    core_codings: Option<core_codings::CoreCodings>,
    local_terminology: Option<Arc<LocalTerminology>>,
    structure_interfaces: StructureInterfaces,
    /// Retained evaluator-specific handles, coalesced and bounded per validator.
    constraint_plans: prepared::PlanCache,
    /// Optional FHIRPath evaluator for constraint validation
    fhirpath_evaluator: Option<Arc<dyn FhirPathEvaluator>>,
    /// Optional terminology service for binding validation
    terminology_service: Option<Arc<dyn TerminologyService>>,
    /// Optional reference resolver for existence validation
    reference_resolver: Option<Arc<dyn ReferenceResolver>>,
    // Explicitly scoped resources for synchronous resolve() discriminators.
    slice_targets: HashMap<String, Arc<JsonValue>>,
    /// Optional provider that resolves `Questionnaire` canonicals so a
    /// `QuestionnaireResponse` can be validated against its form definition.
    questionnaire_provider: Option<Arc<dyn questionnaire::QuestionnaireProvider>>,
    /// Which QuestionnaireResponse convention checks to enforce.
    questionnaire_targets: bool,
    questionnaire_strictness: questionnaire::QrStrictness,
    questionnaire_terminology: Option<Arc<dyn TerminologyService>>,
    global_profiles: HashMap<String, Vec<String>>,
    measures: measures::Measures,
    require_hl7_workgroup: bool,
    check_hl7_guide_metadata: bool,
    allow_example_urls: bool,
    reject_string_tags: bool,
    #[cfg(feature = "markdown")]
    reject_markdown_html: bool,
    core_release: Option<crate::FhirVersion>,
    /// When true, references carrying a `targetProfile` are dereferenced (via
    /// the reference resolver) and the referenced resource is validated for
    /// conformance to at least one declared targetProfile. Off by default: it
    /// adds a fetch + full re-validation per typed reference.
    check_target_profile: bool,
    /// Maximum recursion depth for transitive `targetProfile` conformance.
    max_reference_depth: usize,
}

impl FhirValidator {
    /// Invalidate retained schema/expression plans after schema-set updates.
    /// Evaluator registries are immutable for this validator's lifetime.
    pub fn invalidate_caches(&self) {
        self.compiler.invalidate();
        self.constraint_plans.invalidate_all();
    }

    /// Create a new compiled validator with a schema provider
    pub fn new(schema_provider: Arc<dyn SchemaProvider>) -> Self {
        Self {
            compiler: SchemaCompiler::new(schema_provider),
            static_index: None,
            fhirpath_evaluator: None,
            constraint_plans: moka::future::Cache::new(4096),
            terminology_service: None,
            core_codings: None,
            local_terminology: None,
            structure_interfaces: StructureInterfaces::default(),
            reference_resolver: None,
            slice_targets: HashMap::new(),
            questionnaire_provider: None,
            questionnaire_targets: false,
            questionnaire_strictness: questionnaire::QrStrictness::default(),
            questionnaire_terminology: None,
            global_profiles: HashMap::new(),
            measures: measures::Measures::default(),
            require_hl7_workgroup: false,
            check_hl7_guide_metadata: false,
            allow_example_urls: true,
            reject_string_tags: false,
            #[cfg(feature = "markdown")]
            reject_markdown_html: false,
            core_release: None,
            check_target_profile: false,
            max_reference_depth: DEFAULT_MAX_REFERENCE_DEPTH,
        }
    }

    /// Create a new compiled validator with FHIRPath evaluator
    pub fn new_with_fhirpath(
        schema_provider: Arc<dyn SchemaProvider>,
        fhirpath_evaluator: Arc<dyn FhirPathEvaluator>,
    ) -> Self {
        Self {
            fhirpath_evaluator: Some(fhirpath_evaluator),
            ..Self::new(schema_provider)
        }
    }

    fn from_static_provider(
        provider: impl StaticSchemaIndex + 'static,
        fhirpath_evaluator: Option<Arc<dyn FhirPathEvaluator>>,
    ) -> Self {
        let provider = Arc::new(provider);
        Self {
            static_index: Some(provider.clone()),
            fhirpath_evaluator,
            ..Self::new(provider)
        }
    }

    /// Build a reusable validator over a bundled release. The validator
    /// borrows the static schema collection and compiles types on demand.
    /// Reuse this instance across requests to retain the compiled plans.
    ///
    /// ```
    /// use octofhir_fhirschema::{FhirValidator, FhirVersion};
    /// # tokio::runtime::Runtime::new().unwrap().block_on(async {
    /// let validator = FhirValidator::from_embedded(FhirVersion::R4, None);
    /// let patient = serde_json::json!({"resourceType":"Patient", "active":true});
    /// let result = validator.validate(&patient, vec!["Patient".into()]).await;
    /// assert!(result.valid);
    /// # });
    /// ```
    pub fn from_embedded(
        version: crate::FhirVersion,
        evaluator: Option<Arc<dyn FhirPathEvaluator>>,
    ) -> Self {
        Self::from_static_provider(
            crate::FhirSchemaModelProvider::from_embedded(version),
            evaluator,
        )
        .with_core_release(version)
    }

    /// Allow documentation URLs by default. Disable for production data to flag
    /// example.org, example.com, example.net and acme.com (including subdomains).
    /// This is a data quality check, not a network access policy.
    pub fn with_example_urls_allowed(mut self, allowed: bool) -> Self {
        self.allow_example_urls = allowed;
        self
    }

    fn check_example_url(&self, url: &str, errors: &mut Vec<ValidationError>, path: &str) {
        if self.allow_example_urls {
            return;
        }
        let Some((scheme, rest)) = url.split_once("://") else {
            return;
        };
        if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
            return;
        }
        // Compare host labels only. Credentials, paths and queries can contain
        // unrelated domains and must also stay out of diagnostics.
        let authority = rest.split(['/', '?', '#', '|']).next().unwrap_or_default();
        let host = authority
            .rsplit('@')
            .next()
            .unwrap_or_default()
            .split(':')
            .next()
            .unwrap_or_default()
            .trim_end_matches('.');
        let mut labels = host.rsplit('.');
        if let (Some(tld), Some(domain)) = (labels.next(), labels.next())
            && ((domain.eq_ignore_ascii_case("example")
                && ["com", "org", "net"]
                    .iter()
                    .any(|suffix| tld.eq_ignore_ascii_case(suffix)))
                || (domain.eq_ignore_ascii_case("acme") && tld.eq_ignore_ascii_case("com")))
        {
            errors.push(self.structural_issue(
                FhirSchemaErrorCode::InvalidValue,
                path,
                "Example URLs are not allowed by the configured policy",
            ));
        }
    }

    /// Reject tag-like markup in FHIR string values. This optional content
    /// policy does not sanitize input or replace output escaping.
    pub fn with_no_html_in_strings(mut self, enabled: bool) -> Self {
        self.reject_string_tags = enabled;
        self
    }

    /// Reject raw CommonMark HTML in FHIR markdown values. Literal code,
    /// autolinks and backslash escapes remain valid.
    #[cfg(feature = "markdown")]
    pub fn with_no_html_in_markdown(mut self, enabled: bool) -> Self {
        self.reject_markdown_html = enabled;
        self
    }

    /// Check SearchParameter declarations and Questionnaire reference answers
    /// against a bundled core release. Use only with a matching resource model.
    pub fn with_core_release(mut self, version: crate::FhirVersion) -> Self {
        self.core_release = Some(version);
        self
    }

    // =========================================================================
    // Convenience constructors for tests
    // =========================================================================

    /// Create validator from a HashMap of schemas (test convenience method).
    ///
    /// Wraps schemas in InMemorySchemaProvider for easy test setup.
    ///
    /// # Example
    /// ```ignore
    /// let mut schemas = HashMap::new();
    /// schemas.insert("Patient".to_string(), patient_schema);
    /// let validator = FhirValidator::from_schemas(schemas, None);
    /// ```
    pub fn from_schemas(
        schemas: HashMap<String, FhirSchema>,
        fhirpath_evaluator: Option<Arc<dyn FhirPathEvaluator>>,
    ) -> Self {
        Self::from_arc_schemas(
            schemas.into_iter().map(|(k, v)| (k, Arc::new(v))).collect(),
            fhirpath_evaluator,
        )
    }

    /// Create validator from Arc-wrapped schemas map (test convenience method).
    ///
    /// Use this when you already have `Arc<FhirSchema>` to avoid rewrapping.
    pub fn from_arc_schemas(
        schemas: HashMap<String, Arc<FhirSchema>>,
        fhirpath_evaluator: Option<Arc<dyn FhirPathEvaluator>>,
    ) -> Self {
        Self::from_static_provider(
            InMemorySchemaProvider::from_map(schemas),
            fhirpath_evaluator,
        )
    }

    /// Opt in to external answerValueSet membership checks for coded answers.
    /// The service receives the ValueSet canonical, system and code. Use a
    /// trusted endpoint suitable for the sensitivity of those identifiers.
    pub fn with_questionnaire_terminology(mut self, service: Arc<dyn TerminologyService>) -> Self {
        self.questionnaire_terminology = Some(service);
        self
    }

    /// Add terminology service for binding validation
    pub fn with_terminology_service(mut self, service: Arc<dyn TerminologyService>) -> Self {
        self.terminology_service = Some(service);
        self
    }

    /// Add reference resolver for existence validation
    pub fn with_reference_resolver(mut self, resolver: Arc<dyn ReferenceResolver>) -> Self {
        self.reference_resolver = Some(resolver);
        self
    }

    /// Enable `targetProfile` conformance validation.
    ///
    /// When enabled (and a reference resolver is configured), each Reference
    /// that declares one or more `targetProfile`s is dereferenced and the
    /// referenced resource is validated against those profiles (OR-semantics).
    /// Requires the target profiles to be loadable by the schema provider.
    pub fn with_target_profile_validation(mut self, enabled: bool) -> Self {
        self.check_target_profile = enabled;
        self
    }

    /// Set the maximum recursion depth for transitive `targetProfile` checks.
    pub fn with_max_reference_depth(mut self, depth: usize) -> Self {
        self.max_reference_depth = depth;
        self
    }

    /// Add a Questionnaire provider so a `QuestionnaireResponse` is validated
    /// against its referenced `Questionnaire`.
    pub fn with_questionnaire_provider(
        mut self,
        provider: Arc<dyn questionnaire::QuestionnaireProvider>,
    ) -> Self {
        self.questionnaire_provider = Some(provider);
        self
    }

    /// Set which QuestionnaireResponse convention checks to enforce (unknown
    /// linkId, required-missing, disabled-answered). Defaults to normative-only.
    pub fn with_questionnaire_strictness(
        mut self,
        strictness: questionnaire::QrStrictness,
    ) -> Self {
        self.questionnaire_strictness = strictness;
        self
    }

    /// Validate a resource against its resourceType schema.
    ///
    /// Performs both structural validation and FHIRPath constraint validation.
    /// Structural validation runs synchronously, then constraint validation runs asynchronously.
    pub async fn validate(
        &self,
        resource: &JsonValue,
        schema_names: Vec<String>,
    ) -> ValidationResult {
        self.validate_with_known_references(resource, schema_names, None)
            .await
    }

    /// Validate an already shared resource. FHIRPath preparation can retain
    /// this allocation as `%rootResource` directly.
    pub async fn validate_shared(
        &self,
        resource: &Arc<JsonValue>,
        schema_names: Vec<String>,
    ) -> ValidationResult {
        self.validate_shared_with_known_references(resource, schema_names, None)
            .await
    }

    /// Validate a resource, treating a set of references as already existing.
    ///
    /// `known_references` is a set of literal `Type/id` reference strings that
    /// should be considered to exist even if the storage-backed resolver cannot
    /// find them yet. This is required for FHIR `transaction` Bundles: a resource
    /// may reference a sibling that is created in the same Bundle and is therefore
    /// not yet committed to storage when this resource is validated. Without it,
    /// reference existence validation (Phase 4) would reject every intra-Bundle
    /// reference. Passing `None` is equivalent to `validate`.
    pub async fn validate_with_known_references(
        &self,
        resource: &JsonValue,
        schema_names: Vec<String>,
        known_references: Option<&std::collections::HashSet<String>>,
    ) -> ValidationResult {
        let mut visited = HashSet::new();
        self.validate_impl(
            resource,
            None,
            Roots::Names(&schema_names),
            known_references,
            None,
            0,
            &mut visited,
        )
        .await
    }

    /// Validate an already shared resource with the reference handling of
    /// [Self::validate_with_known_references].
    pub async fn validate_shared_with_known_references(
        &self,
        resource: &Arc<JsonValue>,
        schema_names: Vec<String>,
        known_references: Option<&HashSet<String>>,
    ) -> ValidationResult {
        let mut visited = HashSet::new();
        self.validate_impl(
            resource,
            Some(resource),
            Roots::Names(&schema_names),
            known_references,
            None,
            0,
            &mut visited,
        )
        .await
    }

    /// Validate a response with SDC launch resources scoped to this call.
    /// Supply names without the percent prefix. Only variables declared by
    /// the resolved Questionnaire are used. Pass JSON null for an explicitly
    /// supplied resource that could not be loaded. Omit unavailable contexts.
    /// Use only trusted forms and configure a FHIRPath evaluator plus
    /// QrStrictness::disabled_answered to flag answers to disabled items.
    pub async fn validate_with_launch_context(
        &self,
        resource: &JsonValue,
        schema_names: Vec<String>,
        context: &HashMap<String, Arc<JsonValue>>,
    ) -> ValidationResult {
        self.validate_impl(
            resource,
            None,
            Roots::Names(&schema_names),
            None,
            Some(context),
            0,
            &mut HashSet::new(),
        )
        .await
    }

    /// Core validation, parameterized by recursion `depth` and the set of
    /// references already being dereferenced on the current path (`visited`).
    /// Both support `targetProfile` conformance: `depth` bounds how far the
    /// transitive check descends, `visited` breaks reference cycles.
    #[allow(clippy::too_many_arguments)]
    async fn validate_impl(
        &self,
        resource: &JsonValue,
        shared_resource: Option<&Arc<JsonValue>>,
        roots: Roots<'_>,
        known_references: Option<&std::collections::HashSet<String>>,
        launch_context: Option<&HashMap<String, Arc<JsonValue>>>,
        depth: usize,
        visited: &mut HashSet<String>,
    ) -> ValidationResult {
        let mut errors = Vec::new();
        let mut warnings = Vec::new();
        // Keep the compiled schemas alive until targetProfile validation so
        // every site in a repeating field can borrow the same target list.
        let mut target_schemas = Vec::new();
        let collect_target_profiles = self.check_target_profile
            && self.reference_resolver.is_some()
            && depth < self.max_reference_depth;

        // Memo of FHIRPath constraint results for this resource, shared across
        // every schema in `roots`. Overlapping profiles (base type +
        // meta.profile snapshot) repeat the same invariants at the same paths;
        // this evaluates each `(node, constraint, declared type)` once. Errors are still
        // emitted per schema, so output is unchanged.
        let mut variables = HashMap::new();
        let mut constraint_cache = None;
        let resource = if self.fhirpath_evaluator.is_some() {
            // Walk the same immutable allocation indexed by the evaluator and
            // supply it as %rootResource for invariants such as ref-1.
            let root = shared_resource
                .cloned()
                .unwrap_or_else(|| Arc::new(resource.clone()));
            variables.insert("rootResource".to_string(), root.clone());
            constraint_cache = Some(prepared::ConstraintRun::new(root, roots.len() > 1));
            variables["rootResource"].as_ref()
        } else {
            resource
        };
        let check_constraints = constraint_cache.is_some() || self.check_bindings();

        // Start FHIRPath expressions at the resource's resourceType (e.g. "Patient",
        // "Parameters") so issue.expression matches the FHIRPath spec.
        let mut root_path: std::string::String = resource
            .get("resourceType")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string())
            .unwrap_or_default();

        let mut primary_schema = None;
        for index in 0..roots.len() {
            let (schema_name, compiled) = roots.resolve(index, &self.compiler).await;
            match compiled {
                Ok(compiled) => {
                    if primary_schema.is_none() || schema_name == root_path {
                        primary_schema = Some(compiled.clone());
                    }
                    // Phase 1: Structural validation (sync)
                    self.validate_resource_at(resource, &compiled, &mut errors, &mut root_path);

                    // Phase 2: Constraint validation (async)
                    if check_constraints {
                        self.validate_constraints_recursive(
                            resource,
                            &compiled,
                            &variables,
                            &mut ConstraintIssues {
                                errors: &mut errors,
                                warnings: &mut warnings,
                            },
                            &mut root_path,
                            &mut constraint_cache,
                        )
                        .await;
                    }
                    if collect_target_profiles {
                        target_schemas.push(compiled);
                    }
                }
                Err(e) => {
                    // An unresolvable profile canonical (e.g. a `meta.profile`
                    // pointing at a StructureDefinition from a package that is
                    // not loaded) is non-fatal per the FHIR spec: the resource is
                    // still validated against every schema that did resolve, and
                    // the unresolved profile is reported as a warning rather than
                    // failing validity. Only an unresolvable base type (a plain
                    // resourceType name, never a URL) is a hard error.
                    let is_profile_canonical = schema_name.contains("://");
                    let issue = ValidationError {
                        error_type: FhirSchemaErrorCode::UnknownSchema.to_string(),
                        path: vec![],
                        message: Some(e.message),
                        value: None,
                        expected: None,
                        got: None,
                        schema_path: None,
                        constraint_key: None,
                        constraint_expression: None,
                        constraint_severity: Some(if is_profile_canonical {
                            "warning".to_string()
                        } else {
                            "error".to_string()
                        }),
                    };
                    if is_profile_canonical {
                        warnings.push(issue);
                    } else {
                        errors.push(issue);
                    }
                }
            }
        }

        // Phase 3: Walk the JSON tree and validate every Extension against the
        // StructureDefinition referenced by its `url`. Covers nested extensions
        // inside `_field` primitive extensions too, which the constraint walker
        // skips. Extension validation is schema-independent (it resolves each
        // extension's own profile by URL), so run it once regardless of how many
        // schemas were validated — but only when at least one schema compiled,
        // matching the previous behavior of running inside the schema loop.
        if let Some(schema) = primary_schema {
            if schema.is_resource && root_path == "StructureDefinition" {
                self.check_definition(resource, &mut errors).await;
            }
            if schema.is_resource {
                self.check_contained_imports(resource, &mut errors, &root_path);
                self.check_resource_fields(&root_path, resource, &mut errors, &root_path, 0)
                    .await;
            }
            if schema.is_resource && root_path == "Bundle" {
                self.validate_bundle(resource, &mut errors, &root_path)
                    .await;
            }
            let mut base_extension = None;
            self.validate_nested(
                resource,
                Scope::root(&schema),
                schema
                    .is_resource
                    .then_some((schema.type_name.as_str(), root_path.len())),
                &mut errors,
                &mut root_path,
                &mut base_extension,
            )
            .await;
        }

        // Phase 3b: QuestionnaireResponse-against-Questionnaire validation.
        // When the resource is a QuestionnaireResponse and its Questionnaire can
        // be resolved (contained `#id` or via the configured provider), the
        // answers are checked against the form definition (answer types,
        // group/display/repeats, answerOption membership).
        if resource.get("resourceType").and_then(|v| v.as_str()) == Some("QuestionnaireResponse")
            && let Some(canonical) = resource["questionnaire"].as_str()
            && let Some(questionnaire) = self.resolve_questionnaire(resource, canonical).await
        {
            if self.questionnaire_targets
                && !canonical.starts_with('#')
                && matches!(resource["status"].as_str(), Some("completed" | "amended"))
                && let (Some(root), Some(evaluator)) = (
                    variables.get("rootResource"),
                    self.fhirpath_evaluator.as_deref(),
                )
            {
                questionnaire::targets::check(
                    &questionnaire,
                    root,
                    evaluator,
                    &mut errors,
                    &mut warnings,
                )
                .await;
            }
            let disabled = if let Some(context) = launch_context {
                questionnaire::launch::disabled_items(
                    &questionnaire,
                    variables.get("rootResource"),
                    self.fhirpath_evaluator.as_deref(),
                    context,
                    &mut errors,
                )
                .await
            } else {
                HashSet::new()
            };
            let checks = questionnaire::validate_with_model(
                resource,
                &questionnaire,
                self.questionnaire_strictness,
                self.core_release,
                self.questionnaire_terminology.is_some(),
                &disabled,
                &mut errors,
            );
            if let Some(service) = self.questionnaire_terminology.as_deref() {
                questionnaire::check_codes(service, checks, &mut errors, &mut warnings).await;
            }
        }

        // Phase 4: Reference existence validation (async, optional).
        // Runs only when a reference resolver is configured. Every Reference that
        // carries a literal `reference` string is checked for target existence;
        // contained (`#id`), `urn:`, and external references resolve as skipped
        // (treated as existing) by the resolver, so only genuinely-missing local
        // references are reported. Referential integrity is required by the FHIR
        // spec for servers that enforce it.
        if let Some(resolver) = &self.reference_resolver {
            // Borrow literals until the resolver boundary and allocate a key
            // once per distinct reference. Known targets skip existence only.
            let mut references = Vec::new();
            Self::visit_references::<false>(resource, &mut root_path, &mut |_, reference| {
                if !known_references.is_some_and(|known| known.contains(reference)) {
                    references.push(reference);
                }
            });
            references.sort_unstable();
            references.dedup();
            let distinct: Vec<String> = references.into_iter().map(str::to_owned).collect();
            let resolutions = resolver.resolve_references_batch(&distinct).await;
            // A transient error or absent response is not proof of absence.
            let missing: HashSet<&str> = distinct
                .iter()
                .zip(&resolutions)
                .filter(|(_, result)| result.as_ref().is_ok_and(|r| !r.exists))
                .map(|(key, _)| key.as_str())
                .collect();
            if !missing.is_empty() {
                // Only materialize diagnostics when a target is missing. Report
                // each occurrence in document order, even for repeated IDs.
                Self::visit_references::<true>(resource, &mut root_path, &mut |path, reference| {
                    if missing.contains(reference) {
                        errors.push(ValidationError {
                            error_type: FhirSchemaErrorCode::ReferenceNotFound.to_string(),
                            path: self.path_to_vec(&format!("{path}.reference")),
                            message: Some(format!(
                                "Referenced resource '{reference}' does not exist"
                            )),
                            value: Some(JsonValue::String(reference.to_owned())),
                            expected: None,
                            got: Some(JsonValue::String(reference.to_owned())),
                            schema_path: None,
                            constraint_key: None,
                            constraint_expression: None,
                            constraint_severity: Some("error".to_string()),
                        });
                    }
                });
            }
        }

        // Phase 4b: targetProfile conformance (async, opt-in).
        //
        // For each typed Reference that declares one or more targetProfiles, the
        // referenced resource is dereferenced and validated against those
        // profiles with OR-semantics: conforming to any one target passes the
        // reference. An unresolvable reference is a warning (FHIR only requires
        // conformance when the reference is resolvable); a resolvable resource
        // that matches no target is an error. Processed sequentially so the
        // shared `visited` cycle-guard and recursion depth stay consistent.
        let mut ref_checks = Vec::new();
        for compiled in &target_schemas {
            self.collect_reference_checks(
                resource,
                &compiled.elements,
                &compiled.elements,
                &mut root_path,
                &mut ref_checks,
            );
        }
        if !ref_checks.is_empty() {
            // NB: unlike existence (Phase 4), `known_references` is NOT used to
            // filter here. That set lists references already known to exist in
            // storage — which are exactly the ones we can (and must) dereference
            // to check conformance. A same-transaction reference not yet in
            // storage simply fails to fetch and is reported as an (unresolvable)
            // warning, never a hard error.
            // Collapse duplicates produced by overlapping profiles.
            ref_checks.sort_by(|a, b| {
                a.reference
                    .cmp(b.reference)
                    .then_with(|| a.path.cmp(&b.path))
            });
            ref_checks.dedup_by(|a, b| {
                a.reference == b.reference && a.path == b.path && a.targets == b.targets
            });

            if let Some(resolver) = self.reference_resolver.clone() {
                // Checks are already sorted by reference and then by site.
                // Only allocate owned keys for batches we actually request.
                let batch_keys = |checks: &[RefCheck]| -> Vec<String> {
                    checks
                        .chunk_by(|a, b| a.reference == b.reference)
                        .map(|group| group[0].reference.to_owned())
                        .collect()
                };

                // Two fast paths settle most checks without ever touching a body.
                // Both rest on the same fact: a resource in storage was already
                // validated against its base type and against every profile it
                // declares. Re-deriving that by dereferencing and re-validating
                // is redundant work, and on a reference-heavy resource it is the
                // dominant cost of the whole check.
                //
                // 1. A `targetProfile` naming a *base* StructureDefinition
                //    (`.../StructureDefinition/Patient`, derivation
                //    `specialization`) demands nothing beyond being that type —
                //    and the type is spelled in the reference itself. Plain R4
                //    targetProfiles are almost entirely of this shape, so this
                //    settles them with no storage access at all.
                //
                // 2. A `targetProfile` naming a real profile is satisfied when
                //    the target declares that canonical in `meta.profile`. One
                //    batched, index-only read of the declared canonicals answers
                //    it — no body, no recursive validation.
                //
                // Anything neither settles keeps the original fetch-and-validate
                // behaviour, so this only ever removes work.
                // Memo: `targetProfile` canonical -> (base type, is a profile
                // rather than a base type). `None` for a target whose schema
                // cannot be loaded, which stays inconclusive as before.
                let mut target_kinds: HashMap<&str, Option<(String, bool)>> = HashMap::new();
                for check in &ref_checks {
                    for target in check.targets {
                        if !target_kinds.contains_key(target.as_str()) {
                            let kind = self.target_profile_kind(target).await;
                            target_kinds.insert(target.as_str(), kind);
                        }
                    }
                }

                // Declared profiles are only consulted for targets that are
                // actual profiles, so plain R4 — where every targetProfile names
                // a base StructureDefinition — issues no query for them at all.
                let any_profile_target =
                    target_kinds.values().any(|k| matches!(k, Some((_, true))));
                let declared = if any_profile_target {
                    resolver
                        .fetch_profiles_batch(&batch_keys(&ref_checks))
                        .await
                } else {
                    HashMap::new()
                };

                let settled_without_body = |check: &RefCheck| -> bool {
                    check.targets.iter().any(|target| {
                        match target_kinds.get(target.as_str()).and_then(|k| k.as_ref()) {
                            // Base type target: conformance is type identity.
                            Some((base, false)) => base_type_covers(base, check.resource_type),
                            // Profile target: satisfied iff the target declares it.
                            Some((_, true)) => declared
                                .get(check.reference)
                                .is_some_and(|profiles| declares_profile(profiles, target)),
                            None => false,
                        }
                    })
                };

                // Preserve site order and diagnostics. A reference may be
                // settled at one site but require a body at another.
                ref_checks.retain(|check| !settled_without_body(check));
                let unsettled = batch_keys(&ref_checks);
                let bodies_vec = resolver.fetch_resources_batch(&unsettled).await;
                let bodies: HashMap<&str, &ReferenceResult<Option<Arc<JsonValue>>>> = unsettled
                    .iter()
                    .map(|s| s.as_str())
                    .zip(bodies_vec.iter())
                    .collect();

                // Memoize conformance per (reference, targets): the same target
                // checked against the same profile set is validated once, however
                // many paths reference it.
                let mut conforms_cache: HashMap<(&str, &[String]), bool> = HashMap::new();

                for check in &ref_checks {
                    // Cycle guard: a reference already being dereferenced higher
                    // in the stack is assumed to conform (its own frame checks it).
                    if visited.contains(check.reference) {
                        continue;
                    }
                    let body = match bodies.get(check.reference).copied() {
                        Some(Ok(Some(body))) => body.clone(),
                        // Unresolvable: warn but do not fail.
                        Some(Ok(None)) => {
                            warnings.push(ValidationError {
                                error_type: FhirSchemaErrorCode::ReferenceTargetProfileMismatch
                                    .to_string(),
                                path: self.path_to_vec(&check.path),
                                message: Some(format!(
                                    "Could not resolve reference '{}' to verify conformance to targetProfile(s): {}",
                                    check.reference,
                                    check.targets.join(", ")
                                )),
                                value: Some(JsonValue::String(check.reference.to_owned())),
                                expected: Some(JsonValue::Array(
                                    check
                                        .targets
                                        .iter()
                                        .map(|t| JsonValue::String(t.clone()))
                                        .collect(),
                                )),
                                got: None,
                                schema_path: None,
                                constraint_key: None,
                                constraint_expression: None,
                                constraint_severity: Some("warning".to_string()),
                            });
                            continue;
                        }
                        // Transient backend/network error or missing entry: skip to
                        // avoid false negatives when a resolver is unavailable.
                        _ => continue,
                    };

                    let cache_key = (check.reference, check.targets);
                    let conforms = if let Some(&cached) = conforms_cache.get(&cache_key) {
                        cached
                    } else {
                        visited.insert(check.reference.to_owned());
                        let c = self
                            .reference_conforms_to_target(&body, check.targets, depth, visited)
                            .await;
                        visited.remove(check.reference);
                        conforms_cache.insert(cache_key, c);
                        c
                    };

                    if !conforms {
                        errors.push(ValidationError {
                            error_type: FhirSchemaErrorCode::ReferenceTargetProfileMismatch
                                .to_string(),
                            path: self.path_to_vec(&check.path),
                            message: Some(format!(
                                "Referenced resource '{}' does not conform to any declared targetProfile: {}",
                                check.reference,
                                check.targets.join(", ")
                            )),
                            value: Some(JsonValue::String(check.reference.to_owned())),
                            expected: Some(JsonValue::Array(
                                check
                                    .targets
                                    .iter()
                                    .map(|t| JsonValue::String(t.clone()))
                                    .collect(),
                            )),
                            got: None,
                            schema_path: None,
                            constraint_key: None,
                            constraint_expression: None,
                            constraint_severity: Some("error".to_string()),
                        });
                    }
                }
            }
        }

        ValidationResult {
            valid: errors.is_empty(),
            errors,
            warnings,
        }
    }

    /// Whether a dereferenced resource conforms to at least one of the declared
    /// `targetProfile` canonical URLs (FHIR OR-semantics).
    ///
    /// A cheap base-resource-type pre-filter skips targets whose base type does
    /// not match the resource's `resourceType`, avoiding a doomed full
    /// re-validation (e.g. checking a `Practitioner` against `us-core-patient`).
    /// A target with no loadable schema is treated as satisfiable — an unloaded
    /// profile is reported as a warning by the recursive validation, not a hard
    /// mismatch here.
    async fn reference_conforms_to_target(
        &self,
        body: &Arc<JsonValue>,
        targets: &[String],
        depth: usize,
        visited: &mut HashSet<String>,
    ) -> bool {
        let body_type = body.get("resourceType").and_then(|v| v.as_str());
        // Whether we managed to conclusively check the resource against at least
        // one *loadable* target. If no target's profile could be loaded, the
        // check is inconclusive and must not be reported as a mismatch.
        let mut checked_any_loadable = false;

        for target in targets {
            let kind = self.target_profile_kind(target).await;
            // A target whose profile cannot be loaded is skipped (inconclusive);
            // an unloaded targetProfile is not grounds to fail conformance.
            let Some((base, is_profile)) = kind else {
                continue;
            };

            // Cheap pre-filter: base FHIR type must match. A mismatch is a
            // conclusive non-match for this target — no need to re-validate.
            if let Some(bt) = body_type {
                if !base_type_covers(&base, bt) {
                    checked_any_loadable = true;
                    continue;
                }
                // An abstract base (`Resource`, `DomainResource`) demands
                // nothing beyond the type; validating the body against the
                // abstract schema would reject every element of the subtype.
                if !is_profile && bt != base {
                    return true;
                }
            }

            // Full re-validation against this profile. Recurses one level deeper
            // so the target's own targetProfiles are checked too (bounded by
            // max_reference_depth via `collect_target_profiles`).
            checked_any_loadable = true;
            let result = Box::pin(self.validate_impl(
                body,
                Some(body),
                Roots::Names(std::slice::from_ref(target)),
                None,
                None,
                depth + 1,
                visited,
            ))
            .await;

            if result.errors.is_empty() {
                return true;
            }
            // Errors: genuine non-match for this target — try the next one.
        }

        // Conforms to no loadable target. Only a real mismatch if we actually
        // checked one; otherwise inconclusive (treated as pass).
        !checked_any_loadable
    }

    /// What a `targetProfile` canonical actually demands: `(base type, is a
    /// profile)`.
    ///
    /// `false` for the second field means the canonical names a base
    /// StructureDefinition — `.../StructureDefinition/Patient` rather than a
    /// constraint on it. Such a target imposes no constraint beyond the resource
    /// type, so conformance follows from the referenced type alone.
    ///
    /// Returns `None` when the schema cannot be loaded, which keeps the target
    /// inconclusive rather than treating it as a mismatch.
    async fn target_profile_kind(&self, profile_url: &str) -> Option<(String, bool)> {
        let schema = self
            .compiler
            .schema_provider()
            .get_schema_by_url(profile_url)
            .await?;
        let type_name = schema.type_name.trim();
        if type_name.is_empty() {
            return None;
        }
        let is_profile = schema.derivation.as_deref() == Some("constraint");
        Some((type_name.to_string(), is_profile))
    }

    /// Resolve a form referenced by a response or by a derived Questionnaire.
    /// Local identifiers belong to the referencing resource. Preserve versions
    /// when delegating a canonical lookup to the configured provider.
    async fn resolve_questionnaire(
        &self,
        resource: &JsonValue,
        canonical: &str,
    ) -> Option<Arc<JsonValue>> {
        if let Some(id) = canonical.strip_prefix('#') {
            let contained = resource.get("contained").and_then(|v| v.as_array())?;
            return contained
                .iter()
                .find(|c| {
                    c.get("resourceType").and_then(|v| v.as_str()) == Some("Questionnaire")
                        && c.get("id").and_then(|v| v.as_str()) == Some(id)
                })
                .map(|c| Arc::new(c.clone()));
        }

        self.questionnaire_provider
            .as_ref()?
            .resolve(canonical)
            .await
    }

    /// Walk literal references in document order, reusing the path buffer.
    /// Only the diagnostic pass needs field names and formatted array indices.
    fn visit_references<'a, const TRACK_PATH: bool>(
        value: &'a JsonValue,
        path: &mut String,
        visit: &mut impl FnMut(&str, &'a str),
    ) {
        let start = path.len();
        match value {
            JsonValue::Object(obj) => {
                if let Some(JsonValue::String(reference)) = obj.get("reference") {
                    visit(path, reference);
                }
                for (key, child) in obj {
                    if key == "reference" || !(child.is_array() || child.is_object()) {
                        continue;
                    }
                    if TRACK_PATH {
                        path.push('.');
                        path.push_str(key);
                    }
                    Self::visit_references::<TRACK_PATH>(child, path, visit);
                    if TRACK_PATH {
                        path.truncate(start);
                    }
                }
            }
            JsonValue::Array(arr) => {
                for (idx, child) in arr.iter().enumerate() {
                    if child.is_array() || child.is_object() {
                        if TRACK_PATH {
                            write!(path, "[{idx}]").unwrap();
                        }
                        Self::visit_references::<TRACK_PATH>(child, path, visit);
                        if TRACK_PATH {
                            path.truncate(start);
                        }
                    }
                }
            }
            _ => {}
        }
    }

    /// Schema-aware walk collecting every Reference site that declares a
    /// `targetProfile`, paired with its declared target canonical URLs. Mirrors
    /// the structural walk (`validate_complex`) but only descends into complex
    /// children and records typed Reference values — it performs no validation
    /// and reports no errors. Only literal, type-bearing references
    /// (`Type/id`, absolute URLs) are recorded; contained (`#id`) and `urn:`
    /// references carry no resolvable type and are skipped.
    fn collect_reference_checks<'a>(
        &self,
        value: &'a JsonValue,
        elements: &'a HashMap<String, CompiledElement>,
        root: &'a HashMap<String, CompiledElement>,
        path: &mut String,
        out: &mut Vec<RefCheck<'a>>,
    ) {
        let JsonValue::Object(obj) = value else {
            return;
        };

        for (key, child) in obj {
            if key == "resourceType" || key.starts_with('_') {
                continue;
            }

            let Some(element) = Self::element_for_key(elements, key) else {
                continue;
            };
            let display_key = Self::choice_display_key(key, elements);
            let start = path.len();
            if start != 0 {
                path.push('.');
            }
            path.push_str(&display_key);
            self.collect_element_reference_checks(child, element, root, path, out);
            path.truncate(start);
        }
    }

    /// Collect Reference sites for a single (possibly repeating) element value.
    fn collect_element_reference_checks<'a>(
        &self,
        value: &'a JsonValue,
        element: &'a CompiledElement,
        root: &'a HashMap<String, CompiledElement>,
        path: &mut String,
        out: &mut Vec<RefCheck<'a>>,
    ) {
        if let JsonValue::Array(arr) = value {
            for (i, item) in arr.iter().enumerate() {
                if item.is_null() {
                    continue;
                }
                let start = path.len();
                write!(path, "[{i}]").unwrap();
                self.collect_element_reference_checks(item, element, root, path, out);
                path.truncate(start);
            }
            return;
        }

        let element = Self::content(root, element);
        match &element.type_info {
            CompiledTypeInfo::Reference => {
                let targets = match &element.reference_targets {
                    Some(t) if !t.is_empty() => t,
                    _ => return,
                };
                if let Some(reference) = value.get("reference").and_then(|v| v.as_str())
                    && let Some(resource_type) = reference_type_str(reference)
                {
                    out.push(RefCheck {
                        path: format!("{}.reference", path),
                        reference,
                        resource_type,
                        targets,
                    });
                }
            }
            CompiledTypeInfo::Coding
            | CompiledTypeInfo::Attachment
            | CompiledTypeInfo::Complex
            | CompiledTypeInfo::BackboneElement => {
                let children = &element.children;
                if !children.is_empty() {
                    self.collect_reference_checks(value, children, root, path, out);
                }
            }
            _ => {}
        }
    }

    /// Validate resource against compiled schema
    fn validate_resource(
        &self,
        data: &JsonValue,
        schema: &CompiledSchema,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        self.validate_resource_at(data, schema, errors, &mut path.to_owned());
    }

    // Structural validation is synchronous. Keep one path buffer for the
    // entire walk and copy its segments only when constructing an issue.
    fn validate_resource_at(
        &self,
        data: &JsonValue,
        schema: &CompiledSchema,
        errors: &mut Vec<ValidationError>,
        path: &mut String,
    ) {
        let JsonValue::Object(obj) = data else {
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::WrongType.to_string(),
                path: self.path_to_vec(path),
                message: Some("Expected object".to_string()),
                value: None,
                expected: Some(JsonValue::String("object".to_string())),
                got: Some(JsonValue::String(self.json_type_name(data).to_string())),
                schema_path: None,
                constraint_key: None,
                constraint_expression: None,
                constraint_severity: None,
            });
            return;
        };

        // A resource profile constrains its declared type, even if all the
        // supplied fields also exist on a different resource.
        if schema.is_resource
            && !schema.type_name.is_empty()
            && let Some(actual) = obj.get("resourceType")
            && !actual
                .as_str()
                .is_some_and(|ty| !ty.is_empty() && base_type_covers(&schema.type_name, ty))
        {
            let mut field = self.path_to_vec(path);
            field.push(JsonValue::String("resourceType".into()));
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::WrongType.to_string(),
                path: field,
                message: Some(format!(
                    "Expected resourceType {} for {}",
                    schema.type_name, schema.url
                )),
                value: None,
                expected: Some(JsonValue::String(schema.type_name.clone())),
                got: Some(actual.clone()),
                schema_path: None,
                constraint_key: None,
                constraint_expression: None,
                constraint_severity: None,
            });
            return;
        }

        if schema.type_name == "Coding" {
            self.check_local_coding(data, errors, path);
        }
        if schema.url == "http://hl7.org/fhir/StructureDefinition/Attachment" {
            self.validate_attachment(data, errors, path);
        }
        self.validate_single_choices(obj, &schema.elements, errors, path);

        // Check required elements
        for required in &schema.required {
            if !Self::required_element_present(obj, required, &schema.elements) {
                errors.push(ValidationError {
                    error_type: FhirSchemaErrorCode::CardinalityViolation.to_string(),
                    path: self.path_to_vec(path),
                    message: Some(format!("Required element '{}' is missing", required)),
                    value: None,
                    expected: None,
                    got: None,
                    schema_path: None,
                    constraint_key: None,
                    constraint_expression: None,
                    constraint_severity: None,
                });
            }
        }

        // Check excluded elements
        for excluded in &schema.excluded {
            if obj.contains_key(excluded) {
                errors.push(ValidationError {
                    error_type: FhirSchemaErrorCode::UnknownElement.to_string(),
                    path: self.path_to_vec(path),
                    message: Some(format!("Excluded element '{}' is present", excluded)),
                    value: None,
                    expected: None,
                    got: None,
                    schema_path: None,
                    constraint_key: None,
                    constraint_expression: None,
                    constraint_severity: None,
                });
            }
        }

        // Validate each property
        for (key, value) in obj {
            // Only the resource discriminator is outside the schema.
            if key == "resourceType" {
                continue;
            }

            // Handle primitive extensions (_element)
            if let Some(sibling) = key.strip_prefix('_') {
                // Resource.id is the logical id, including on embedded resources.
                // Do not apply this restriction to Element.id on a datatype.
                if schema.is_resource && sibling == "id" && value.get("extension").is_some() {
                    let mut issue = self.structural_issue(
                        FhirSchemaErrorCode::InvalidValue,
                        path,
                        "Extensions are not allowed on Resource.id",
                    );
                    issue.path.push(JsonValue::String("id".into()));
                    errors.push(issue);
                }
                self.validate_primitive_extension(
                    sibling,
                    value,
                    &schema.elements,
                    obj,
                    errors,
                    path,
                );
                continue;
            }

            self.validate_object_field(
                key,
                value,
                obj,
                &schema.elements,
                errors,
                path,
                &schema.elements,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn validate_object_field(
        &self,
        key: &str,
        value: &JsonValue,
        obj: &serde_json::Map<String, JsonValue>,
        elements: &HashMap<String, CompiledElement>,
        errors: &mut Vec<ValidationError>,
        path: &mut String,
        root: &HashMap<String, CompiledElement>,
    ) {
        let element = Self::element_for_key(elements, key);
        let parent_len = path.len();
        if parent_len > 0 {
            path.push('.');
        }
        path.push_str(&Self::choice_display_key(key, elements));

        if let Some(element) = element {
            // Only array values can need a parallel primitive extension array.
            let underscore_arr = if value.is_array() && element.is_array {
                // Borrow the unused end of the buffer for the lookup key.
                let end = path.len();
                path.push('_');
                path.push_str(key);
                let sibling = obj.get(&path[end..]);
                path.truncate(end);
                sibling.and_then(JsonValue::as_array).map(Vec::as_slice)
            } else {
                None
            };
            self.validate_element_with_underscore(
                value,
                element,
                underscore_arr,
                errors,
                path,
                root,
            );
        } else {
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::UnknownElement.to_string(),
                path: self.path_to_vec(path),
                message: Some(format!("Unknown element '{key}'")),
                value: None,
                expected: None,
                got: None,
                schema_path: None,
                constraint_key: None,
                constraint_expression: None,
                constraint_severity: None,
            });
        }
        path.truncate(parent_len);
    }

    fn validate_repetitions(
        &self,
        element: &CompiledElement,
        count: usize,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        // Repetitions: `max` (a profile narrowing 0..* to 0..1) and a `min` above
        // one (presence itself is the parent's `required`).
        let count = i32::try_from(count).unwrap_or(i32::MAX);
        let outside = match element.max {
            Some(max) if count > max => Some(format!("at most {max}")),
            _ if element.min > 1 && count < element.min => {
                Some(format!("at least {}", element.min))
            }
            _ => None,
        };
        if let Some(bound) = outside {
            errors.push(self.structural_issue(
                FhirSchemaErrorCode::CardinalityViolation,
                path,
                format!(
                    "Element '{}' allows {bound} items, found {count}",
                    element.name
                ),
            ));
        }
    }

    fn structural_issue(
        &self,
        code: FhirSchemaErrorCode,
        path: &str,
        message: impl Into<String>,
    ) -> ValidationError {
        ValidationError {
            error_type: code.to_string(),
            path: self.path_to_vec(path),
            message: Some(message.into()),
            value: None,
            expected: None,
            got: None,
            schema_path: None,
            constraint_key: None,
            constraint_expression: None,
            constraint_severity: None,
        }
    }

    /// Validate an element value, with optional access to the parallel
    /// primitive-extension array (`_field`). `null` entries inside a primitive
    /// array are allowed only at indices where the parallel `_field[i]` is a
    /// non-null Element supplying extension content.
    fn validate_element_with_underscore(
        &self,
        value: &JsonValue,
        element: &CompiledElement,
        underscore_array: Option<&[JsonValue]>,
        errors: &mut Vec<ValidationError>,
        path: &mut String,
        // Root schema elements, used to resolve `contentReference` targets when
        // descending into elements that reuse another element's definition.
        root: &HashMap<String, CompiledElement>,
    ) {
        // Array check
        let is_array = value.is_array();
        if is_array != element.is_array {
            errors.push(ValidationError {
                error_type: if element.is_array {
                    FhirSchemaErrorCode::ExpectedArray
                } else {
                    FhirSchemaErrorCode::UnexpectedArray
                }
                .to_string(),
                path: self.path_to_vec(path),
                message: Some(if element.is_array {
                    format!("Expected array for element '{}'", element.name)
                } else {
                    format!("Unexpected array for element '{}'", element.name)
                }),
                value: None,
                expected: None,
                got: None,
                schema_path: None,
                constraint_key: None,
                constraint_expression: None,
                constraint_severity: None,
            });
            return;
        }

        // Handle arrays
        if is_array {
            if let JsonValue::Array(arr) = value {
                // FHIR JSON: empty arrays are invalid. An absent element is encoded
                // by omitting the key; `[]` is not allowed.
                if arr.is_empty() {
                    errors.push(ValidationError {
                        error_type: FhirSchemaErrorCode::CardinalityViolation.to_string(),
                        path: self.path_to_vec(path),
                        message: Some(format!(
                            "Array element '{}' must not be empty",
                            element.name
                        )),
                        value: None,
                        expected: None,
                        got: None,
                        schema_path: None,
                        constraint_key: None,
                        constraint_expression: None,
                        constraint_severity: None,
                    });
                    return;
                }

                // Missing suffixes in parallel primitive arrays are implicit nulls.
                self.validate_repetitions(
                    element,
                    arr.len().max(underscore_array.map_or(0, <[_]>::len)),
                    errors,
                    path,
                );

                // Validate slicing if defined
                if let Some(slicing) = &element.slicing {
                    self.check_slicing(arr, slicing, errors, path, Some(root));
                }

                // Validate each item. `null` is only valid in parallel primitive-extension
                // arrays (`_field`); inside a regular value array it is invalid unless
                // the parallel `_field` array supplies a non-null Element at the same
                // index (extension-fill pattern).
                let field_len = path.len();
                for (i, item) in arr.iter().enumerate() {
                    write!(path, "[{i}]").unwrap();
                    if item.is_null() {
                        // null is allowed only when the parallel `_field[i]` is an
                        // Element that actually provides content (extension or any
                        // key beyond `id`). `{id: "x"}` alone violates ele-1 and
                        // does not "fill" the null value position.
                        let ext_fill = underscore_array
                            .and_then(|arr| arr.get(i))
                            .and_then(|v| v.as_object())
                            .is_some_and(|obj| obj.keys().any(|k| k != "id"));
                        if !ext_fill {
                            errors.push(ValidationError {
                                error_type: FhirSchemaErrorCode::WrongType.to_string(),
                                path: self.path_to_vec(path),
                                message: Some(format!(
                                    "null entries are not allowed in '{}' array",
                                    element.name
                                )),
                                value: None,
                                expected: None,
                                got: Some(JsonValue::String("null".to_string())),
                                schema_path: None,
                                constraint_key: None,
                                constraint_expression: None,
                                constraint_severity: None,
                            });
                        }
                    } else {
                        self.validate_element_value(item, element, errors, path, root);
                    }
                    path.truncate(field_len);
                }
            }
        } else {
            // `null` for a non-array element is invalid.
            if value.is_null() {
                errors.push(ValidationError {
                    error_type: FhirSchemaErrorCode::WrongType.to_string(),
                    path: self.path_to_vec(path),
                    message: Some(format!("Element '{}' must not be null", element.name)),
                    value: None,
                    expected: None,
                    got: Some(JsonValue::String("null".to_string())),
                    schema_path: None,
                    constraint_key: None,
                    constraint_expression: None,
                    constraint_severity: None,
                });
                return;
            }
            self.validate_element_value(value, element, errors, path, root);
        }
    }

    /// Validate a single element value (not array)
    fn validate_element_value(
        &self,
        value: &JsonValue,
        element: &CompiledElement,
        errors: &mut Vec<ValidationError>,
        path: &mut String,
        root: &HashMap<String, CompiledElement>,
    ) {
        if let Some(reference) = &element.unresolved_content_profile {
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::InvalidValue.to_string(),
                path: self.path_to_vec(path),
                message: Some(format!(
                    "Invalid or unresolved contentReferenceProfile '{reference}'"
                )),
                value: None,
                expected: None,
                got: None,
                schema_path: None,
                constraint_key: None,
                constraint_expression: None,
                constraint_severity: None,
            });
        }
        let element = Self::content(root, element);
        if let Some(limits) = &element.limits
            && let Some(reason) = limits.violation(value, element.context_type())
        {
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::InvalidValue.to_string(),
                path: self.path_to_vec(path),
                message: Some(reason.to_owned()),
                value: None,
                expected: None,
                got: None,
                schema_path: None,
                constraint_key: None,
                constraint_expression: None,
                constraint_severity: None,
            });
        }
        if let Some(pattern) = &element.pattern
            && !(if element.pattern_exact {
                value == pattern
            } else {
                Self::deep_partial_match(value, pattern)
            })
        {
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::InvalidValue.to_string(),
                path: self.path_to_vec(path),
                message: Some(format!("Value does not match the required value {pattern}")),
                value: Some(value.clone()),
                expected: Some(pattern.clone()),
                got: None,
                schema_path: None,
                constraint_key: None,
                constraint_expression: None,
                constraint_severity: None,
            });
        }
        match &element.type_info {
            CompiledTypeInfo::Primitive(ptype) => {
                self.validate_primitive(value, *ptype, errors, path);
                if self.core_codings.is_some()
                    && self.terminology_service.is_none()
                    && matches!(ptype, compiled::PrimitiveType::Code)
                {
                    self.check_core_code_binding(element, value, errors, path);
                }
            }
            // Nothing is declared about the value's shape here; whichever schema
            // does declare it validates it.
            CompiledTypeInfo::Unspecified => {}
            CompiledTypeInfo::Coding
            | CompiledTypeInfo::Attachment
            | CompiledTypeInfo::Complex
            | CompiledTypeInfo::BackboneElement => {
                if element.type_info == CompiledTypeInfo::Coding {
                    self.check_local_coding(value, errors, path);
                }
                if element.type_info == CompiledTypeInfo::Attachment {
                    self.validate_attachment(value, errors, path);
                }
                let children = &element.children;
                self.validate_required_children(value, element, children, errors, path);
                self.validate_complex(value, children, errors, path, root);
            }
            CompiledTypeInfo::Reference => {
                self.validate_reference(value, &element.reference_targets, errors, path);
            }
            CompiledTypeInfo::Resource => {
                self.validate_resource_shape(value, errors, path, element.name == "contained");
                // A profile discriminator has already checked the same instance.
                if let Some(types) = &element.resource_types
                    && types.discriminator != Some(DiscriminatorType::Profile)
                    && value.get("resourceType").is_some_and(JsonValue::is_string)
                    && !self.matches_resource_type(value, types, true, None)
                {
                    errors.push(self.structural_issue(FhirSchemaErrorCode::InvalidValue,path,
                        "Embedded resource does not match the permitted types or structural profiles"));
                } else if !element.children.is_empty()
                    && let Some(obj) = value.as_object()
                {
                    let fields = &element.children;
                    self.validate_required_children(value, element, fields, errors, path);
                    for (key, val) in obj {
                        if fields.contains_key(key) {
                            self.validate_object_field(key, val, obj, fields, errors, path, root);
                        }
                    }
                }
            }
            CompiledTypeInfo::Extension => {
                // Extensions have their own structure
                self.validate_extension(value, errors, path);
            }
        }
    }

    /// Validate primitive value
    fn validate_primitive(
        &self,
        value: &JsonValue,
        ptype: compiled::PrimitiveType,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        use compiled::PrimitiveType::*;

        // 1. JSON-level type check
        let type_ok = match ptype {
            Boolean => value.is_boolean(),
            Integer | UnsignedInt | PositiveInt => {
                // JSON numbers; reject decimal/floats here (only allowed via is_i64/is_u64)
                value.is_i64() || value.is_u64()
            }
            Decimal => value.is_number(),
            String | Uri | Url | Canonical | Code | Oid | Id | Markdown | Uuid | Xhtml => {
                value.is_string()
            }
            Integer64 | Base64Binary => value.is_string(),
            Instant | Date | DateTime | Time => value.is_string(),
        };

        if !type_ok {
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::WrongType.to_string(),
                path: self.path_to_vec(path),
                message: Some(format!(
                    "Expected {} but got {}",
                    ptype.as_str(),
                    self.json_type_name(value)
                )),
                value: None,
                expected: Some(JsonValue::String(ptype.as_str().to_string())),
                got: Some(JsonValue::String(self.json_type_name(value).to_string())),
                schema_path: None,
                constraint_key: None,
                constraint_expression: None,
                constraint_severity: None,
            });
            return;
        }

        // FHIR counts characters. The byte comparison avoids a scan in the
        // common case. Do not echo oversized input in a diagnostic.
        const MAX_STRING_CHARS: usize = 1024 * 1024;
        if ptype == Id && value.as_str().is_some_and(|id| id.len() > 64) {
            errors.push(self.structural_issue(
                FhirSchemaErrorCode::InvalidValue,
                path,
                "id must contain 1 to 64 ASCII letters, digits, hyphens or periods",
            ));
            return;
        }
        if matches!(ptype, String | Markdown)
            && let Some(text) = value.as_str()
            && text.len() > MAX_STRING_CHARS
            && text.chars().nth(MAX_STRING_CHARS).is_some()
        {
            errors.push(self.structural_issue(
                FhirSchemaErrorCode::InvalidValue,
                path,
                format!("{} exceeds {MAX_STRING_CHARS} characters", ptype.as_str()),
            ));
            return;
        }

        if let Some(text) = value.as_str() {
            let markup = match ptype {
                String if self.reject_string_tags => {
                    static TAG: LazyLock<Regex> = LazyLock::new(|| {
                        Regex::new(r"</?[A-Za-z][A-Za-z0-9-]*(?:[[:space:]][^<>]*)?/?>|<!--")
                            .unwrap()
                    });
                    TAG.is_match(text)
                }
                #[cfg(feature = "markdown")]
                Markdown if self.reject_markdown_html && text.contains('<') => {
                    use pulldown_cmark::{Event, Parser};
                    Parser::new(text).any(|e| matches!(e, Event::Html(_) | Event::InlineHtml(_)))
                }
                _ => false,
            };
            if markup {
                errors.push(self.structural_issue(
                    FhirSchemaErrorCode::InvalidValue,
                    path,
                    format!(
                        "Embedded HTML is not allowed in {} by the configured policy",
                        ptype.as_str()
                    ),
                ));
                return;
            }
        }

        // 2. FHIR-specific format / range validation
        let format_err: Option<std::string::String> = match ptype {
            Boolean => None,
            Integer => {
                let n = value.as_i64();
                match n {
                    Some(n) if (INT32_MIN..=INT32_MAX).contains(&n) => None,
                    _ => Some(format!("integer out of 32-bit range: {}", value)),
                }
            }
            UnsignedInt => match value.as_i64() {
                Some(n) if (0..=INT32_MAX).contains(&n) => None,
                _ => Some(format!("unsignedInt out of range [0, 2^31-1]: {}", value)),
            },
            PositiveInt => match value.as_i64() {
                Some(n) if (1..=INT32_MAX).contains(&n) => None,
                _ => Some(format!("positiveInt out of range [1, 2^31-1]: {}", value)),
            },
            Integer64 => {
                let s = value.as_str().unwrap_or_default();
                let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
                (s != "0" && (digits.starts_with('0') || s.parse::<i64>().is_err()))
                    .then(|| "Expected a signed 64-bit integer string without leading zeros".into())
            }
            Decimal => {
                // serde_json::Number always parses as valid number; spec regex enforces no leading
                // zeros etc but we lean on JSON parser. Skip extra regex here.
                None
            }
            Xhtml => {
                let mut report = |message: &'static str| {
                    errors.push(self.structural_issue(
                        FhirSchemaErrorCode::InvalidValue,
                        path,
                        message,
                    ));
                };
                if let Err(issue) = xhtml::check(value.as_str().unwrap_or_default(), &mut report) {
                    report(issue);
                }
                None
            }
            String | Markdown => {
                let s = value.as_str().unwrap_or("");
                if s.is_empty() {
                    Some(format!("{} must not be empty", ptype.as_str()))
                } else {
                    None
                }
            }
            Uri | Url | Canonical => {
                let s = value.as_str().unwrap_or("");
                self.check_example_url(s, errors, path);
                if s.is_empty() {
                    Some(format!("{} must not be empty", ptype.as_str()))
                } else {
                    None
                }
            }
            Code => {
                let s = value.as_str().unwrap_or("");
                if !RE_CODE.is_match(s) {
                    Some(format!("code does not match FHIR regex: {:?}", s))
                } else {
                    None
                }
            }
            Id => {
                let s = value.as_str().unwrap_or("");
                if !RE_ID.is_match(s) {
                    Some(format!("id does not match FHIR regex: {:?}", s))
                } else {
                    None
                }
            }
            Oid => {
                let s = value.as_str().unwrap_or("");
                if !RE_OID.is_match(s) {
                    Some(format!("oid does not match FHIR regex: {:?}", s))
                } else {
                    None
                }
            }
            Uuid => {
                let s = value.as_str().unwrap_or("");
                if !RE_UUID.is_match(s) {
                    Some(format!("uuid does not match FHIR regex: {:?}", s))
                } else {
                    None
                }
            }
            Base64Binary => {
                let s = value.as_str().unwrap_or("");
                if !attachment::valid_base64(s) {
                    Some("Invalid base64Binary encoding or padding".into())
                } else {
                    None
                }
            }
            Date => {
                let s = value.as_str().unwrap_or("");
                if !RE_DATE.is_match(s) {
                    Some(format!("date does not match FHIR regex: {:?}", s))
                } else if !is_valid_calendar_date(s) {
                    Some(format!("date is not a valid calendar date: {:?}", s))
                } else {
                    None
                }
            }
            DateTime => {
                let s = value.as_str().unwrap_or("");
                if !RE_DATETIME.is_match(s) {
                    Some(format!("dateTime does not match FHIR regex: {:?}", s))
                } else if !is_valid_calendar_date(&s[..s.len().min(10)]) {
                    Some(format!("dateTime is not a valid calendar date: {:?}", s))
                } else {
                    None
                }
            }
            Instant => {
                let s = value.as_str().unwrap_or("");
                if !RE_INSTANT.is_match(s) {
                    Some(format!("instant does not match FHIR regex: {:?}", s))
                } else if !is_valid_calendar_date(&s[..10]) {
                    Some(format!("instant is not a valid calendar date: {:?}", s))
                } else {
                    None
                }
            }
            Time => {
                let s = value.as_str().unwrap_or("");
                if !RE_TIME.is_match(s) {
                    Some(format!("time does not match FHIR regex: {:?}", s))
                } else {
                    None
                }
            }
        };

        if let Some(msg) = format_err {
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::InvalidValue.to_string(),
                path: self.path_to_vec(path),
                message: Some(msg),
                value: (ptype != Base64Binary).then(|| value.clone()),
                expected: Some(JsonValue::String(ptype.as_str().to_string())),
                got: None,
                schema_path: None,
                constraint_key: None,
                constraint_expression: None,
                constraint_severity: None,
            });
        }
    }

    /// A choice holds one type at a time.
    fn validate_single_choices(
        &self,
        obj: &serde_json::Map<String, JsonValue>,
        elements: &HashMap<String, CompiledElement>,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        let mut primitive_siblings = None;
        for (name, element) in elements {
            let Some(choices) = &element.choices else {
                continue;
            };
            let primitive_siblings = primitive_siblings.get_or_insert_with(|| {
                obj.keys()
                    .filter_map(|key| key.strip_prefix('_'))
                    .collect::<Vec<_>>()
            });
            let mut present = choices
                .iter()
                .map(String::as_str)
                .filter(|choice| obj.contains_key(*choice) || primitive_siblings.contains(choice));
            if let (Some(first), Some(second)) = (present.next(), present.next()) {
                let mut names = format!("{first}, {second}");
                for variant in present {
                    names.push_str(", ");
                    names.push_str(variant);
                }
                errors.push(ValidationError {
                    error_type: FhirSchemaErrorCode::CardinalityViolation.to_string(),
                    path: self.path_to_vec(path),
                    message: Some(format!("Choice '{name}' holds more than one type: {names}")),
                    value: None,
                    expected: None,
                    got: None,
                    schema_path: None,
                    constraint_key: None,
                    constraint_expression: None,
                    constraint_severity: None,
                });
            }
        }
    }

    /// The children `element` requires of `value`, a missing object being another error.
    fn validate_required_children(
        &self,
        value: &JsonValue,
        element: &CompiledElement,
        children: &HashMap<String, CompiledElement>,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        let JsonValue::Object(obj) = value else {
            return;
        };
        for required in &element.required {
            if !Self::required_element_present(obj, required, children) {
                errors.push(ValidationError {
                    error_type: FhirSchemaErrorCode::CardinalityViolation.to_string(),
                    path: self.path_to_vec(path),
                    message: Some(format!("Required element '{required}' is missing")),
                    value: None,
                    expected: None,
                    got: None,
                    schema_path: None,
                    constraint_key: None,
                    constraint_expression: None,
                    constraint_severity: None,
                });
            }
        }
    }

    /// Validate complex type with children
    fn validate_complex(
        &self,
        value: &JsonValue,
        children: &HashMap<String, CompiledElement>,
        errors: &mut Vec<ValidationError>,
        path: &mut String,
        root: &HashMap<String, CompiledElement>,
    ) {
        let JsonValue::Object(obj) = value else {
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::WrongType.to_string(),
                path: self.path_to_vec(path),
                message: Some("Expected object".to_string()),
                value: None,
                expected: Some(JsonValue::String("object".to_string())),
                got: Some(JsonValue::String(self.json_type_name(value).to_string())),
                schema_path: None,
                constraint_key: None,
                constraint_expression: None,
                constraint_severity: None,
            });
            return;
        };

        // FHIR ele-1: complex element must have meaningful content. An object with
        // no entries (or only `id`) violates the constraint and is rejected here so
        // we produce a stable issue location even without FHIRPath constraint eval.
        let meaningful = obj.keys().any(|k| k != "id");
        if !meaningful {
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::ConstraintViolation.to_string(),
                path: self.path_to_vec(path),
                message: Some("Element must have content (constraint ele-1)".to_string()),
                value: None,
                expected: None,
                got: None,
                schema_path: None,
                constraint_key: Some("ele-1".to_string()),
                constraint_expression: Some(
                    "hasValue() or (children().count() > id.count())".to_string(),
                ),
                constraint_severity: Some("error".to_string()),
            });
            return;
        }

        self.validate_single_choices(obj, children, errors, path);

        // Validate each property
        for (key, val) in obj {
            // Primitive extensions (`_field`): validate shape against the matching
            // sibling primitive element.
            if let Some(sibling) = key.strip_prefix('_') {
                self.validate_primitive_extension(sibling, val, children, obj, errors, path);
                continue;
            }

            // Complex objects can carry Element fields that were not inlined.
            if matches!(key.as_str(), "extension" | "id") && !children.contains_key(key) {
                continue;
            }
            self.validate_object_field(key, val, obj, children, errors, path, root);
        }
    }

    /// Validate Reference element
    fn validate_reference(
        &self,
        value: &JsonValue,
        _targets: &Option<Vec<String>>,
        errors: &mut Vec<ValidationError>,
        path: &str,
    ) {
        let JsonValue::Object(obj) = value else {
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::WrongType.to_string(),
                path: self.path_to_vec(path),
                message: Some("Reference must be an object".to_string()),
                value: None,
                expected: None,
                got: None,
                schema_path: None,
                constraint_key: None,
                constraint_expression: None,
                constraint_severity: None,
            });
            return;
        };

        for key in obj.keys() {
            let name = key.strip_prefix('_').unwrap_or(key);
            if !REFERENCE_ELEMENTS.contains(&name) {
                errors.push(ValidationError {
                    error_type: FhirSchemaErrorCode::UnknownElement.to_string(),
                    path: self.path_to_vec(&format!("{path}.{key}")),
                    message: Some(format!("Unknown element '{key}'")),
                    value: None,
                    expected: None,
                    got: None,
                    schema_path: None,
                    constraint_key: None,
                    constraint_expression: None,
                    constraint_severity: None,
                });
            }
        }

        // Basic structure check - must have reference, identifier, or display, unless an
        // extension stands in for them, as data-absent-reason does.
        let reference = obj.get("reference").and_then(JsonValue::as_str);
        if !self.allow_example_urls
            && let Some(url) = reference
        {
            self.check_example_url(url, errors, &format!("{path}.reference"));
        }
        if reference.is_some_and(malformed_conditional_reference) {
            errors.push(self.structural_issue(
                FhirSchemaErrorCode::InvalidValue,
                &format!("{path}.reference"),
                "A conditional reference requires a search query with name=value pairs",
            ));
        }
        let has_reference = reference.is_some();
        let has_identifier = obj.contains_key("identifier");
        let has_display = obj.get("display").is_some_and(|v| v.is_string());
        let has_extension = obj
            .get("extension")
            .and_then(JsonValue::as_array)
            .is_some_and(|extensions| !extensions.is_empty());

        if !has_reference && !has_identifier && !has_display && !has_extension {
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::CardinalityViolation.to_string(),
                path: self.path_to_vec(path),
                message: Some(
                    "Reference must have at least one of: reference, identifier, display"
                        .to_string(),
                ),
                value: None,
                expected: None,
                got: None,
                schema_path: None,
                constraint_key: None,
                constraint_expression: None,
                constraint_severity: None,
            });
        }
    }

    /// Validate Extension element
    fn validate_extension(&self, value: &JsonValue, errors: &mut Vec<ValidationError>, path: &str) {
        let JsonValue::Object(obj) = value else {
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::WrongType.to_string(),
                path: self.path_to_vec(path),
                message: Some("Extension must be an object".to_string()),
                value: None,
                expected: None,
                got: None,
                schema_path: None,
                constraint_key: None,
                constraint_expression: None,
                constraint_severity: None,
            });
            return;
        };

        // Extension must have url
        if !obj.contains_key("url") {
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::CardinalityViolation.to_string(),
                path: self.path_to_vec(path),
                message: Some("Extension must have url".to_string()),
                value: None,
                expected: None,
                got: None,
                schema_path: None,
                constraint_key: None,
                constraint_expression: None,
                constraint_severity: None,
            });
        }
    }

    /// Choice stems are schema metadata. Only the explicitly listed keys can
    /// satisfy their cardinality in JSON.
    fn required_element_present(
        obj: &serde_json::Map<String, JsonValue>,
        name: &str,
        elements: &HashMap<String, CompiledElement>,
    ) -> bool {
        match elements
            .get(name)
            .and_then(|element| element.choices.as_ref())
        {
            Some(choices) => choices.iter().any(|choice| Self::present(obj, choice)),
            None => Self::present(obj, name),
        }
    }

    fn element_for_key<'a>(
        elements: &'a HashMap<String, CompiledElement>,
        key: &str,
    ) -> Option<&'a CompiledElement> {
        match elements.get(key) {
            Some(element) => element.choices.is_none().then_some(element),
            // Older schemas may list an exact variant on the stem without an
            // expanded element definition for that variant.
            None => elements.values().find(|element| {
                element
                    .choices
                    .as_ref()
                    .is_some_and(|choices| choices.iter().any(|choice| choice == key))
            }),
        }
    }

    /// Whether an element is present: its value, or for a primitive its `_name` sibling alone
    /// (an id or extensions without a value, such as a data-absent-reason; FHIR JSON
    /// "Representations of primitive values").
    fn present(obj: &serde_json::Map<String, JsonValue>, name: &str) -> bool {
        obj.contains_key(name) || obj.contains_key(&format!("_{name}"))
    }

    /// A content reference shares a definition, including required children,
    /// bindings and invariants. Cardinality belongs to the referring field.
    /// Walk the path without allocating. Do not follow further links here,
    /// since recursive definitions must advance through the instance tree.
    fn content<'a>(
        root: &'a HashMap<String, CompiledElement>,
        element: &'a CompiledElement,
    ) -> &'a CompiledElement {
        let Some([_, mut_path @ ..]) = element.element_reference.as_deref() else {
            return element;
        };
        let mut path = mut_path;
        let mut children = root;
        while let [marker, name, rest @ ..] = path {
            if marker != "elements" {
                return element;
            }
            let Some(target) = children.get(name) else {
                return element;
            };
            if rest.is_empty() {
                return target;
            }
            children = &target.children;
            path = rest;
        }
        element
    }

    /// Convert path string to vector for ValidationError
    fn path_to_vec(&self, path: &str) -> Vec<JsonValue> {
        if path.is_empty() {
            vec![]
        } else {
            path.split('.')
                .map(|s| JsonValue::String(s.to_string()))
                .collect()
        }
    }

    /// Validate a primitive extension property `_field`. `sibling` is the
    /// stripped key (e.g. `"active"` for `_active`). The matching schema
    /// element must exist, be primitive, and the value must be Element-shaped
    /// (object for scalars, array of object|null for repeating primitives).
    fn validate_primitive_extension(
        &self,
        sibling: &str,
        value: &JsonValue,
        elements: &HashMap<std::string::String, CompiledElement>,
        parent_obj: &serde_json::Map<std::string::String, JsonValue>,
        errors: &mut Vec<ValidationError>,
        parent_path: &str,
    ) {
        let underscore_path = if parent_path.is_empty() {
            format!("_{}", sibling)
        } else {
            format!("{}._{}", parent_path, sibling)
        };
        let display_key = Self::choice_display_key(sibling, elements);
        let display_path = if parent_path.is_empty() {
            display_key.into_owned()
        } else {
            format!("{parent_path}.{display_key}")
        };

        let Some(element) = Self::element_for_key(elements, sibling) else {
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::UnknownElement.to_string(),
                path: self.path_to_vec(&underscore_path),
                message: Some(format!(
                    "Primitive extension '_{}' has no matching sibling element",
                    sibling
                )),
                value: None,
                expected: None,
                got: None,
                schema_path: None,
                constraint_key: None,
                constraint_expression: None,
                constraint_severity: None,
            });
            return;
        };

        // _field is only valid on primitive elements. An element whose type this
        // schema does not declare cannot say either way, so it defers rather
        // than reporting an error the base schema would contradict.
        if !matches!(
            element.type_info,
            CompiledTypeInfo::Primitive(_) | CompiledTypeInfo::Unspecified
        ) {
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::WrongType.to_string(),
                path: self.path_to_vec(&display_path),
                message: Some(format!(
                    "Primitive extension '_{}' only valid on primitive elements",
                    sibling
                )),
                value: None,
                expected: None,
                got: None,
                schema_path: None,
                constraint_key: None,
                constraint_expression: None,
                constraint_severity: None,
            });
            return;
        }

        // Shape check: array primitive expects array of Element|null;
        // scalar primitive expects a single Element object.
        if element.is_array {
            let JsonValue::Array(arr) = value else {
                errors.push(ValidationError {
                    error_type: FhirSchemaErrorCode::ExpectedArray.to_string(),
                    path: self.path_to_vec(&display_path),
                    message: Some(format!(
                        "_{} must be an array (sibling primitive is repeating)",
                        sibling
                    )),
                    value: None,
                    expected: Some(JsonValue::String("array".to_string())),
                    got: Some(JsonValue::String(self.json_type_name(value).to_string())),
                    schema_path: None,
                    constraint_key: None,
                    constraint_expression: None,
                    constraint_severity: None,
                });
                return;
            };
            if arr.is_empty() {
                errors.push(self.structural_issue(
                    FhirSchemaErrorCode::CardinalityViolation,
                    &display_path,
                    format!("Array element '_{sibling}' must not be empty"),
                ));
                return;
            }
            let values = parent_obj.get(sibling).and_then(JsonValue::as_array);
            if values.is_none() {
                self.validate_repetitions(element, arr.len(), errors, &display_path);
            }
            for (i, item) in arr.iter().enumerate() {
                let slot = values.and_then(|a| a.get(i));
                if item.is_null() {
                    // An explicit null in the main array was already checked in
                    // validate_element_with_underscore. Here check implicit nulls.
                    if slot.is_none() {
                        errors.push(self.structural_issue(
                            FhirSchemaErrorCode::WrongType,
                            &format!("{display_path}[{i}]"),
                            "Missing primitive value and extension at this position",
                        ));
                    }
                    continue;
                }
                let item_path = format!("{}[{}]", display_path, i);
                self.validate_element_object(item, &item_path, errors);
            }
        } else {
            if value.is_array() {
                errors.push(ValidationError {
                    error_type: FhirSchemaErrorCode::UnexpectedArray.to_string(),
                    path: self.path_to_vec(&display_path),
                    message: Some(format!(
                        "_{} must be an Element object, not an array (sibling primitive is scalar)",
                        sibling
                    )),
                    value: None,
                    expected: Some(JsonValue::String("object".to_string())),
                    got: Some(JsonValue::String("array".to_string())),
                    schema_path: None,
                    constraint_key: None,
                    constraint_expression: None,
                    constraint_severity: None,
                });
                return;
            }
            self.validate_element_object(value, &display_path, errors);
        }
    }

    /// Validate a JSON value as a FHIR Element (object with optional id /
    /// extension). Rejects non-objects and unknown keys.
    fn validate_element_object(
        &self,
        value: &JsonValue,
        path: &str,
        errors: &mut Vec<ValidationError>,
    ) {
        let JsonValue::Object(obj) = value else {
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::WrongType.to_string(),
                path: self.path_to_vec(path),
                message: Some("Element subpart must be an object with id/extension".to_string()),
                value: None,
                expected: Some(JsonValue::String("object".to_string())),
                got: Some(JsonValue::String(self.json_type_name(value).to_string())),
                schema_path: None,
                constraint_key: None,
                constraint_expression: None,
                constraint_severity: None,
            });
            return;
        };
        if obj.is_empty() {
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::ConstraintViolation.to_string(),
                path: self.path_to_vec(path),
                message: Some("Element subpart must have content (id or extension)".to_string()),
                value: None,
                expected: None,
                got: None,
                schema_path: None,
                constraint_key: Some("ele-1".to_string()),
                constraint_expression: Some(
                    "hasValue() or (children().count() > id.count())".to_string(),
                ),
                constraint_severity: Some("error".to_string()),
            });
            return;
        }
        for k in obj.keys() {
            if k != "id" && k != "extension" {
                errors.push(ValidationError {
                    error_type: FhirSchemaErrorCode::UnknownElement.to_string(),
                    path: self.path_to_vec(path),
                    message: Some(format!(
                        "Unknown key '{}' in Element (allowed: id, extension)",
                        k
                    )),
                    value: None,
                    expected: None,
                    got: None,
                    schema_path: None,
                    constraint_key: None,
                    constraint_expression: None,
                    constraint_severity: None,
                });
            }
        }
    }

    /// Format an explicitly listed choice variant for diagnostic paths.
    fn choice_display_key<'a>(
        key: &'a str,
        elements: &HashMap<String, CompiledElement>,
    ) -> Cow<'a, str> {
        // FHIR JSON separates the stem and type with the first uppercase byte
        // of the suffix. Try each possible boundary against the schema.
        for (index, byte) in key.bytes().enumerate().skip(1) {
            if byte.is_ascii_uppercase()
                && let Some(stem) = elements.get(&key[..index])
                && stem
                    .choices
                    .as_ref()
                    .is_some_and(|choices| choices.iter().any(|choice| choice == key))
            {
                let (name, suffix) = key.split_at(index);
                let first = byte.to_ascii_lowercase() as char;
                return Cow::Owned(format!("{name}.ofType({first}{})", &suffix[1..]));
            }
        }
        Cow::Borrowed(key)
    }

    /// Get JSON type name for error messages
    fn json_type_name(&self, value: &JsonValue) -> &'static str {
        match value {
            JsonValue::Null => "null",
            JsonValue::Bool(_) => "boolean",
            JsonValue::Number(_) => "number",
            JsonValue::String(_) => "string",
            JsonValue::Array(_) => "array",
            JsonValue::Object(_) => "object",
        }
    }

    // =========================================================================
    // Constraint Validation
    // =========================================================================

    /// Evaluate retained constraints while preserving diagnostic order and text.
    #[allow(clippy::too_many_arguments)]
    async fn validate_constraints(
        &self,
        data: &JsonValue,
        constraints: &[compiled::CompiledConstraint],
        variables: &HashMap<String, Arc<JsonValue>>,
        errors: &mut Vec<ValidationError>,
        path: &str,
        context_type: Option<&str>,
        data_arc_hint: Option<Arc<JsonValue>>,
        cache: &mut Option<prepared::ConstraintRun>,
    ) {
        let (Some(evaluator), Some(run)) = (&self.fhirpath_evaluator, cache.as_mut()) else {
            return;
        };
        if constraints.is_empty() {
            return;
        }
        let results = run
            .evaluate(
                evaluator.as_ref(),
                &self.constraint_plans,
                data,
                context_type,
                variables,
                constraints,
                data_arc_hint,
            )
            .await;
        for (constraint, result) in constraints.iter().zip(results) {
            let message = match result {
                None | Some(Ok(true)) => continue,
                Some(Ok(false)) => format!(
                    "Constraint '{}' failed: {}",
                    constraint.key, constraint.human
                ),
                Some(Err(error)) => format!(
                    "Constraint '{}' evaluation failed: {}",
                    constraint.key, error
                ),
            };
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::ConstraintViolation.to_string(),
                path: self.path_to_vec(path),
                message: Some(message),
                value: None,
                expected: None,
                got: None,
                schema_path: None,
                constraint_key: Some(constraint.key.clone()),
                constraint_expression: Some(constraint.expression.clone()),
                constraint_severity: Some("error".to_string()),
            });
        }
    }

    /// Recursively validate constraints for a resource and all its elements.
    ///
    /// This walks through the compiled schema and evaluates constraints at each level:
    /// - Schema-level constraints on the resource itself
    /// - Element-level constraints on each field
    async fn validate_constraints_recursive(
        &self,
        data: &JsonValue,
        schema: &CompiledSchema,
        variables: &HashMap<String, Arc<JsonValue>>,
        issues: &mut ConstraintIssues<'_>,
        path: &mut String,
        cache: &mut Option<prepared::ConstraintRun>,
    ) {
        // Validate schema-level constraints. `data` is the resource root, which
        // is also stored as the `%rootResource` variable — reuse that Arc to
        // skip a full deep clone of the resource.
        let root_arc = variables.get("rootResource").cloned();
        self.validate_constraints(
            data,
            &schema.constraints,
            variables,
            issues.errors,
            path,
            // The resource root describes itself through `resourceType`.
            None,
            root_arc,
            cache,
        )
        .await;

        // Validate element-level constraints
        let JsonValue::Object(obj) = data else {
            return;
        };

        let context = ConstraintContext {
            root: &schema.elements,
            variables,
            invariants: cache.is_some(),
            bindings: self.check_bindings(),
        };
        self.validate_child_constraints(
            context.fields(obj, &schema.elements, true),
            context,
            issues,
            path,
            cache,
        )
        .await;
    }

    async fn validate_child_constraints<'a>(
        &self,
        fields: impl Iterator<Item = (&'a str, &'a JsonValue, &'a CompiledElement)>,
        context: ConstraintContext<'a>,
        issues: &mut ConstraintIssues<'_>,
        path: &mut String,
        cache: &mut Option<prepared::ConstraintRun>,
    ) {
        let parent_len = path.len();
        for (key, value, element) in fields {
            if parent_len > 0 {
                path.push('.');
            }
            path.push_str(key);
            self.validate_element_constraints(value, element, context, issues, path, cache)
                .await;
            path.truncate(parent_len);
        }
    }

    /// Validate constraints for an element value.
    async fn validate_element_constraints(
        &self,
        value: &JsonValue,
        element: &compiled::CompiledElement,
        context: ConstraintContext<'_>,
        issues: &mut ConstraintIssues<'_>,
        path: &mut String,
        cache: &mut Option<prepared::ConstraintRun>,
    ) {
        // Handle arrays
        if let JsonValue::Array(arr) = value {
            let parent_len = path.len();
            for (i, item) in arr.iter().enumerate() {
                write!(path, "[{i}]").unwrap();
                self.validate_single_element_constraints(
                    item, element, context, issues, path, cache,
                )
                .await;
                path.truncate(parent_len);
            }
        } else {
            self.validate_single_element_constraints(value, element, context, issues, path, cache)
                .await;
        }
    }

    /// Validate constraints for a single (non-array) element value.
    async fn validate_single_element_constraints(
        &self,
        value: &JsonValue,
        element: &compiled::CompiledElement,
        context: ConstraintContext<'_>,
        issues: &mut ConstraintIssues<'_>,
        path: &mut String,
        cache: &mut Option<prepared::ConstraintRun>,
    ) {
        // Validate element-level constraints
        self.validate_constraints(
            value,
            &element.constraints,
            context.variables,
            issues.errors,
            path,
            element.context_type().or(element.invariant_type.as_deref()),
            None,
            cache,
        )
        .await;

        // Validate required ValueSet bindings via the terminology service.
        self.validate_binding(value, element, issues, path).await;

        if !element.children.is_empty()
            && let JsonValue::Object(obj) = value
        {
            // An expanded datatype can have many child definitions but no
            // active rules on the supplied fields. Avoid boxing an empty walk.
            let mut fields = context.fields(obj, &element.children, false).peekable();
            if fields.peek().is_some() {
                Box::pin(self.validate_child_constraints(fields, context, issues, path, cache))
                    .await;
            }
        }
    }

    /// A flat object or scalar array cannot contain an extension or nested
    /// resource. Resource slots still require schema and contained-ID checks
    /// even when the resource itself has no children.
    fn needs_nested_walk(value: &JsonValue, scope: Scope<'_>) -> bool {
        let container = |v: &JsonValue| v.is_object() || v.is_array();
        match value {
            JsonValue::Object(obj) => {
                matches!(scope, Scope::Resource { .. }) || obj.values().any(container)
            }
            JsonValue::Array(items) => {
                matches!(scope, Scope::Resource { contained: true }) || items.iter().any(container)
            }
            _ => false,
        }
    }

    /// Walk the JSON once for embedded resources and extension values,
    /// including extensions on primitive siblings.
    async fn validate_nested(
        &self,
        value: &JsonValue,
        scope: Scope<'_>,
        owner: Option<(&str, usize)>,
        errors: &mut Vec<ValidationError>,
        path: &mut String,
        base_extension: &mut Option<Option<SharedCompiledSchema>>,
    ) {
        let mut stack = Vec::new();
        let mut current = Some((value, scope));
        while let Some((value, scope)) = current {
            let parent_len = path.len();
            let children = match value {
                // Only an embedded resource introduces a new schema lifetime
                // and extension owner. Its descendants get their own walk.
                JsonValue::Object(_) if matches!(scope, Scope::Resource { .. }) => {
                    let embedded = self.embedded_schema(value, errors, path).await;
                    if embedded.is_some() && matches!(scope, Scope::Resource { contained: false }) {
                        self.check_contained_imports(value, errors, path);
                    }
                    let schema = embedded.as_deref();
                    Box::pin(self.validate_nested(
                        value,
                        schema.map_or(Scope::Other, Scope::root),
                        schema.map(|s| (s.type_name.as_str(), parent_len)),
                        errors,
                        path,
                        base_extension,
                    ))
                    .await;
                    None
                }
                JsonValue::Object(obj) => {
                    for field in ["extension", "modifierExtension"] {
                        if let Some(JsonValue::Array(exts)) = obj.get(field) {
                            for (i, ext) in exts.iter().enumerate() {
                                write!(path, ".{field}[{i}]").unwrap();
                                if self.core_release.is_some()
                                    || !self.structure_interfaces.extension_modifiers.is_empty()
                                {
                                    self.check_extension_context(
                                        ext,
                                        field == "modifierExtension",
                                        owner,
                                        &path[..parent_len],
                                        errors,
                                        path,
                                    )
                                    .await;
                                }
                                self.validate_one_extension(ext, errors, path, base_extension)
                                    .await;
                                path.truncate(parent_len);
                            }
                        }
                    }
                    Some(NestedChildren::Fields(obj.iter()))
                }
                JsonValue::Array(arr) => {
                    if matches!(scope, Scope::Resource { contained: true }) {
                        self.check_contained_ids(arr, errors, path);
                    }
                    Some(NestedChildren::Items(arr.iter().enumerate()))
                }
                _ => None,
            };

            if let Some(children) = children {
                let mut frame = NestedFrame {
                    children,
                    scope,
                    path_len: parent_len,
                };
                if let Some(child) = frame.next(path) {
                    stack.push(frame);
                    current = Some(child);
                    continue;
                }
            }
            current = loop {
                let Some(parent) = stack.last_mut() else {
                    break None;
                };
                if let Some(sibling) = parent.next(path) {
                    break Some(sibling);
                }
                stack.pop();
            };
        }
    }

    async fn validate_one_extension(
        &self,
        ext: &JsonValue,
        errors: &mut Vec<ValidationError>,
        path: &str,
        base_extension: &mut Option<Option<SharedCompiledSchema>>,
    ) {
        let JsonValue::Object(obj) = ext else { return };
        let Some(url) = obj.get("url").and_then(JsonValue::as_str) else {
            return;
        };
        if !self.allow_example_urls {
            self.check_example_url(url, errors, &format!("{path}.url"));
        }
        let value_fields = obj
            .keys()
            .filter(|key| key.strip_prefix('_').unwrap_or(key).starts_with("value"))
            .take(2)
            .count();
        if value_fields == 0 {
            return;
        }

        // Unknown extension URLs (including relative nested URLs) are common.
        // Avoid building a failed compilation only to discard its error. Dynamic
        // providers still resolve every URL and all misses use the base rules.
        let profile = match &self.static_index {
            Some(index) if !index.contains_profile(url) => None,
            _ => self.compiler.compile(url).await.ok(),
        };
        let compiled = match profile.as_ref() {
            Some(schema)
                if schema
                    .elements
                    .get("value")
                    .is_some_and(|value| value.choices.is_some()) =>
            {
                schema
            }
            _ => {
                if base_extension.is_none() {
                    *base_extension = Some(self.compiler.compile("Extension").await.ok());
                }
                let Some(Some(schema)) = base_extension else {
                    return;
                };
                schema
            }
        };
        let Some(allowed) = compiled
            .elements
            .get("value")
            .and_then(|value| value.choices.as_ref())
        else {
            return;
        };

        if value_fields > 1 {
            self.validate_single_choices(obj, &compiled.elements, errors, path);
        }
        for key in obj.keys() {
            let field = key.strip_prefix('_').unwrap_or(key);
            if !field.starts_with("value") {
                continue;
            }
            let is_complex_sibling = key.starts_with('_')
                && compiled.elements.get(field).is_some_and(|element| {
                    !matches!(
                        element.type_info,
                        CompiledTypeInfo::Primitive(_) | CompiledTypeInfo::Unspecified
                    )
                });
            if field != "value"
                && !is_complex_sibling
                && allowed.iter().any(|allowed| allowed == field)
            {
                if key == "valueReference"
                    && let Some(targets) = compiled
                        .elements
                        .get(field)
                        .and_then(|e| e.reference_targets.as_deref())
                    && !targets.is_empty()
                    && let Some(reference) = obj[key]["reference"].as_str()
                    && let Some(actual) = reference_type_str(reference)
                    && self.extension_target_mismatch(actual, targets).await
                {
                    errors.push(self.structural_issue(
                        FhirSchemaErrorCode::WrongType,
                        &format!("{path}.{key}.reference"),
                        format!("Reference to {actual} is outside the allowed targets for extension {url}: {}", targets.join(", ")),
                    ));
                }
                continue;
            }
            let allowed_list = allowed.join(", ");
            errors.push(ValidationError {
                error_type: FhirSchemaErrorCode::WrongType.to_string(),
                path: self.path_to_vec(&format!("{path}.{key}")),
                message: Some(format!(
                    "Extension {url} does not allow {key}; allowed value[x]: [{allowed_list}]"
                )),
                value: None,
                expected: Some(JsonValue::String(allowed_list)),
                got: Some(JsonValue::String(key.clone())),
                schema_path: None,
                constraint_key: None,
                constraint_expression: None,
                constraint_severity: Some("error".to_string()),
            });
        }
    }

    // Infer only from types known in the consuming release. An unknown
    // target profile could still allow this type, so it cannot prove a mismatch.
    async fn extension_target_mismatch(&self, actual: &str, targets: &[String]) -> bool {
        let provider = self.compiler.schema_provider();
        let Some(resource) = provider.get_schema(actual).await else {
            return false;
        };
        if resource.kind != "resource" || resource.type_name != actual {
            return false;
        }
        for target in targets {
            let (url, version) = target
                .split_once('|')
                .map_or((target.as_str(), None), |(url, v)| (url, Some(v)));
            let Some(schema) = provider.get_schema_by_url(url).await else {
                return false;
            };
            if schema.kind != "resource"
                || schema.url != url
                || schema.type_name.is_empty()
                || version.is_some_and(|v| schema.version.as_deref() != Some(v))
                || base_type_covers(&schema.type_name, actual)
            {
                return false;
            }
        }
        true
    }

    fn check_bindings(&self) -> bool {
        self.terminology_service.is_some()
            || self
                .local_terminology
                .as_ref()
                .is_some_and(|index| index.has_scopes())
    }

    /// FHIR R4 §4.1.5.1: a required CodeableConcept needs one member of
    /// the ValueSet. Other codings may translate that concept for local use.
    /// Repeating elements reach this method once per occurrence.
    async fn validate_binding(
        &self,
        value: &JsonValue,
        element: &CompiledElement,
        issues: &mut ConstraintIssues<'_>,
        path: &str,
    ) {
        let Some(binding) = &element.binding else {
            return;
        };
        if binding.strength != BindingStrength::Required {
            return;
        }
        // A configured terminology service retains its existing authority.
        let terminology = self.terminology_service.as_ref();
        let local = if terminology.is_none() {
            // A Quantity also has system and code, but unit bindings need
            // quantity-specific semantics. Never infer Coding from JSON keys.
            if !value.is_string()
                && element.type_info != CompiledTypeInfo::Coding
                && !element.children.contains_key("coding")
                && !(element.children.contains_key("concept")
                    && element.children.contains_key("reference"))
            {
                return;
            }
            let Some(scope) = self
                .local_terminology
                .as_ref()
                .and_then(|index| index.explicit_scope(&binding.value_set))
            else {
                return;
            };
            Some(scope)
        } else {
            None
        };

        // In R5+ the binding on a CodeableReference constrains only its
        // CodeableConcept. A reference on its own has no code to check.
        let wrapped =
            element.children.contains_key("concept") && element.children.contains_key("reference");
        let value = if wrapped {
            let Some(concept @ JsonValue::Object(_)) = value.get("concept") else {
                return;
            };
            concept
        } else {
            value
        };

        // A text-only concept has no "coding" key in the instance. Its
        // compiled child definitions still identify it as a concept.
        let (concept, candidates) = match value {
            JsonValue::Object(obj)
                if wrapped
                    || obj.contains_key("coding")
                    || element.children.contains_key("coding") =>
            {
                (
                    true,
                    obj.get("coding")
                        .and_then(JsonValue::as_array)
                        .map(Vec::as_slice)
                        .unwrap_or_default(),
                )
            }
            JsonValue::Object(_) | JsonValue::String(_) => (false, std::slice::from_ref(value)),
            _ => return,
        };

        // Borrow the input and allocate diagnostic data only on failure.
        let mut unavailable = None;
        let mut rejected = None;
        for (index, candidate) in candidates.iter().enumerate() {
            let (code, system) = match candidate {
                JsonValue::String(code) if !concept => (code.as_str(), None),
                JsonValue::Object(fields) => {
                    let Some(code) = fields
                        .get("code")
                        .and_then(JsonValue::as_str)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    (code, fields.get("system").and_then(JsonValue::as_str))
                }
                _ => continue,
            };
            if let Some(scope) = &local {
                if scope.permits(system, candidate["version"].as_str(), code) {
                    return;
                }
                rejected = Some(code);
                continue;
            }
            let Some(terminology) = terminology else {
                return;
            };
            match terminology
                .validate_code(&binding.value_set, code, system)
                .await
            {
                Ok(result) if result.valid => return,
                Ok(_)
                | Err(
                    TerminologyError::CodeNotInValueSet { .. }
                    | TerminologyError::RequiredBindingViolation { .. },
                ) => rejected = Some(code),
                Err(error) => {
                    // A later coding may prove membership. If none does, an
                    // unchecked candidate prevents a definitive rejection.
                    unavailable.get_or_insert((index, error.code()));
                }
            }
        }

        if !concept && rejected.is_none() && unavailable.is_none() {
            return;
        }
        let value_set = &binding.value_set;
        let mut issue = ValidationError {
            path: self.path_to_vec(path),
            expected: Some(JsonValue::String(value_set.clone())),
            error_type: String::new(),
            message: None,
            value: None,
            got: None,
            schema_path: None,
            constraint_key: None,
            constraint_expression: None,
            constraint_severity: None,
        };
        if wrapped {
            issue.path.push(JsonValue::String("concept".into()));
        }
        if let Some((index, reason)) = unavailable {
            // Do not expose service or transport details in resource diagnostics.
            if concept {
                issue
                    .path
                    .push(JsonValue::String(format!("coding[{index}]")));
            }
            issue.error_type = reason.to_string();
            issue.constraint_severity = Some("warning".into());
            issue.message = Some(format!(
                "Could not verify membership in required ValueSet {value_set}"
            ));
            issues.warnings.push(issue);
            return;
        }

        issue.error_type = FhirSchemaErrorCode::BindingViolation.to_string();
        issue.constraint_severity = Some("error".into());
        if concept {
            issue.message = Some(format!(
                "At least one coding must belong to required ValueSet {value_set}"
            ));
        } else if let Some(code) = rejected {
            issue.message = Some(format!(
                "Code '{code}' is not valid in required ValueSet {value_set}"
            ));
            issue.got = Some(JsonValue::String(code.to_owned()));
            issue.value = issue.got.clone();
        }
        issues.errors.push(issue);
    }
}

impl FhirValidator {
    /// Evaluate FHIRPath target constraints from trusted provider forms on
    /// completed or amended responses. Requires a FHIRPath evaluator.
    /// Contained forms are excluded. Disabled by default.
    pub fn with_questionnaire_target_constraints(mut self, enabled: bool) -> Self {
        self.questionnaire_targets = enabled;
        self
    }
}

#[cfg(test)]
mod in_memory_provider_tests {
    use super::*;

    fn schema(url: &str) -> FhirSchema {
        FhirSchema {
            url: url.into(),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn direct_keys_take_precedence_even_after_indexing() {
        let direct = Arc::new(schema("urn:other"));
        let provider = InMemorySchemaProvider::from_map(HashMap::from([
            ("urn:patient".to_owned(), direct.clone()),
            ("Patient".to_owned(), Arc::new(schema("urn:patient"))),
        ]));
        assert!(provider.get_schema_by_url("urn:missing").await.is_none());
        for url in ["urn:patient", "urn:other"] {
            let found = provider.get_schema_by_url(url).await.unwrap();
            assert!(Arc::ptr_eq(&found, &direct));
        }
        assert!(provider.get_schema("urn:other").await.is_none());
        assert!(!provider.has_schema("urn:other"));
        assert_eq!(provider.schema_names().len(), 2);
    }

    #[tokio::test]
    async fn replacing_duplicate_urls_exposes_remaining_match_then_removes_stale_url() {
        let mut provider = InMemorySchemaProvider::new();
        provider.add_schema_owned("a", schema("urn:shared"));
        provider.add_schema("b", Arc::new(schema("urn:shared")));
        let mut entries = provider.schemas.iter();
        let (first, winner) = entries.next().unwrap();
        let (second, other) = entries.next().unwrap();
        let (first, second, other) = (first.clone(), second.clone(), other.clone());
        let found = provider.get_schema_by_url("urn:shared").await.unwrap();
        assert!(Arc::ptr_eq(&found, winner));

        provider.add_schema_owned(first, schema("urn:new"));
        let found = provider.get_schema_by_url("urn:shared").await.unwrap();
        assert!(Arc::ptr_eq(&found, &other));
        assert!(provider.get_schema_by_url("urn:new").await.is_some());

        let replacement = Arc::new(schema("urn:last"));
        provider.add_schema(second, replacement.clone());
        assert!(provider.get_schema_by_url("urn:shared").await.is_none());
        let found = provider.get_schema_by_url("urn:last").await.unwrap();
        assert!(Arc::ptr_eq(&found, &replacement));
    }
}
