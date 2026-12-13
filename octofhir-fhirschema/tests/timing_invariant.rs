//! Historical cores put a repeating event on the singleton side of "in".
use octofhir_fhirschema::{
    FhirVersion, InMemorySchemaProvider, get_schemas, validation::SchemaCompiler,
};
use std::sync::Arc;
async fn compiled(version: FhirVersion, replacement: Option<&str>) -> String {
    let mut provider = InMemorySchemaProvider::new();
    for (name, schema) in get_schemas(version) {
        let mut schema = schema.clone();
        if name == "Timing"
            && let Some(replacement) = replacement
        {
            schema
                .elements
                .as_mut()
                .unwrap()
                .get_mut("repeat")
                .unwrap()
                .constraint
                .as_mut()
                .unwrap()
                .get_mut("tim-9")
                .unwrap()
                .expression = replacement.into();
        }
        provider.add_schema_owned(name, schema);
    }
    let schema = SchemaCompiler::new(Arc::new(provider))
        .compile("Timing")
        .await
        .unwrap();
    schema.elements["repeat"]
        .constraints
        .iter()
        .find(|r| r.key == "tim-9")
        .unwrap()
        .expression
        .clone()
}

#[tokio::test]
async fn apply_the_corrected_collection_rule_only_to_unchanged_core_constraints() {
    let expected = compiled(FhirVersion::R5, None).await;
    for version in [FhirVersion::R4, FhirVersion::R4B] {
        assert_eq!(compiled(version, None).await, expected);
        assert_eq!(
            compiled(version, Some("when.exists()")).await,
            "when.exists()"
        );
    }
}
