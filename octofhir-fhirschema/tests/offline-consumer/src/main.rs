use octofhir_fhirschema::{EmbeddedSchemaProvider, ModelFhirVersion, ModelProvider};
use serde_json::json;

fn main() {
    for version in [
        ModelFhirVersion::R4,
        ModelFhirVersion::R4B,
        ModelFhirVersion::R5,
        ModelFhirVersion::R6,
    ] {
        let provider = EmbeddedSchemaProvider::new(version);
        assert!(provider.schema_count() > 0);
        let patient = futures::executor::block_on(provider.get_type("Patient"))
            .expect("local type lookup")
            .expect("embedded Patient schema");
        assert!(
            futures::executor::block_on(provider.get_element_type(&patient, "active"))
                .expect("local element lookup")
                .is_some()
        );
        assert!(provider.is_type_derived_from("Patient", "Resource"));
    }

    let provider = EmbeddedSchemaProvider::r4();
    for active in [json!(true), json!("yes")] {
        let input = json!({"resourceType":"Patient","active":active});
        let result = futures::executor::block_on(
            provider.validate_resource_against_resource_type(&input, "Patient"),
        )
        .expect("local Patient validation");
        assert_eq!(result.valid, active.is_boolean(), "{:?}", result.errors);
    }

    // The payloads have the same length. Only the digest distinguishes them.
    for data in ["YWJj", "YWJk"] {
        let input = json!({"resourceType":"Parameters","parameter":[{
            "name":"x","valueAttachment":{
                "contentType":"text/plain","data":data,"size":3,
                "hash":"qZk+NkcGgWq6PiVxeFDCbJzQ2J0="
            }
        }]});
        let result = futures::executor::block_on(
            provider.validate_resource_against_resource_type(&input, "Parameters"),
        )
        .expect("local attachment validation");
        assert_eq!(result.valid, data == "YWJj", "{:?}", result.errors);
        if !result.valid {
            assert!(
                result
                    .errors
                    .iter()
                    .any(|e| e.error_type == "FS1014" && e.path.last() == Some(&json!("hash")))
            );
        }
    }
}
