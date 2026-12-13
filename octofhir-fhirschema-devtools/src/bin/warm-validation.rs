//! Long-lived R4 worker for benches/warm-validation/run.py.
use anyhow::{Context, Result, ensure};
use octofhir_fhir_model::provider::FhirVersion as ModelVersion;
use octofhir_fhirpath::FhirPathEngine;
use octofhir_fhirschema::{DynamicSchemaProvider, FhirValidator, FhirVersion, get_schemas};
use std::io::{self, BufRead, Write};
use std::sync::Arc;
use std::time::Instant;

async fn count_errors(validator: &FhirValidator, bytes: &[u8]) -> Result<usize> {
    let resource: serde_json::Value = serde_json::from_slice(bytes)?;
    let profile = resource["resourceType"]
        .as_str()
        .context("missing resourceType")?;
    let result = validator
        .validate(&resource, vec![profile.to_owned()])
        .await;
    ensure!(
        result.valid == result.errors.is_empty(),
        "unexpected severity"
    );
    Ok(result.errors.len())
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let manifest = std::env::args_os()
        .nth(1)
        .context("expected a list of paths")?;
    let inputs = std::fs::read_to_string(manifest)?
        .lines()
        .map(std::fs::read)
        .collect::<io::Result<Vec<_>>>()?;
    ensure!(!inputs.is_empty(), "no fixtures");
    let schemas = get_schemas(FhirVersion::R4).clone();
    let provider = Arc::new(DynamicSchemaProvider::new(
        schemas.clone(),
        ModelVersion::R4,
    ));
    let registry = Arc::new(octofhir_fhirpath::create_function_registry());
    let engine = Arc::new(FhirPathEngine::new(registry, provider).await?);
    let validator = FhirValidator::from_schemas(schemas, Some(engine));

    let mut baseline = Vec::new();
    for bytes in &inputs {
        baseline.push(count_errors(&validator, bytes).await?);
    }
    println!("BENCH 0 {baseline:?}");
    io::stdout().flush()?;
    for line in io::stdin().lock().lines() {
        let passes = line?.parse::<usize>()?;
        let start = Instant::now();
        for _ in 0..passes {
            for (bytes, count) in inputs.iter().zip(&baseline) {
                ensure!(
                    count_errors(&validator, bytes).await? == *count,
                    "unstable result"
                );
            }
        }
        let nanos = start.elapsed().as_nanos();
        println!("BENCH {nanos} {baseline:?}");
        io::stdout().flush()?;
    }
    Ok(())
}
