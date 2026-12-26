use octofhir_fhirschema::{
    FhirValidator, FhirVersion, StructureDefinition, get_schemas, translate,
};
use serde_json::{Value, json};

const URL: &str = "https://example.org/StructureDefinition/attachment";
const CORE: &str = "http://hl7.org/fhir/StructureDefinition/";

fn range(bound: &str, code: &str) -> Value {
    json!({"extension":[{"url":format!("{CORE}version-specific-use"),"extension":[{"url":bound,"valueCode":code}]}]})
}

fn definition() -> Value {
    json!({"resourceType":"StructureDefinition","url":URL,"name":"AttachmentReference","status":"active",
    "kind":"complex-type","type":"Extension","baseDefinition":format!("{CORE}Extension"),"derivation":"constraint",
    "differential":{"element":[{"path":"Extension.value[x]","type":[{"code":"Reference",
      "targetProfile":[format!("{CORE}Binary"),format!("{CORE}Media"),format!("{CORE}DocumentReference")],
      "_targetProfile":[null,range("endFhirVersion","4.3"),range("startFhirVersion","5.0")]}]}]}})
}

fn validator(version: FhirVersion, doc: Value) -> FhirValidator {
    let sd: StructureDefinition = StructureDefinition::from_json_for_version(doc, version).unwrap();
    let schema = translate(sd, None).unwrap();
    let mut schemas = get_schemas(version).clone();
    schemas.insert(URL.into(), schema);
    FhirValidator::from_schemas(schemas, None)
}

async fn check(v: &FhirValidator, reference: &str, valid: bool) {
    let patient = json!({"resourceType":"Patient","extension":[{"url":URL,"valueReference":{"reference":reference}}]});
    let result = v.validate(&patient, vec!["Patient".into()]).await;
    assert_eq!(
        result.errors.is_empty(),
        valid,
        "{reference}: {:?}",
        result.errors
    );
    if !valid {
        assert_eq!(result.errors.len(), 1);
        assert_eq!(
            result.errors[0].path,
            [
                json!("Patient"),
                json!("extension[0]"),
                json!("valueReference"),
                json!("reference")
            ]
        );
    }
}

#[tokio::test]
async fn reject_only_provable_target_mismatches() {
    let v = validator(FhirVersion::R4, definition());
    check(&v, "Binary/example", true).await;
    check(&v, "Media/example", true).await;
    check(&v, "Patient/123", false).await;
    check(
        &v,
        "https://example.org/fhir/DocumentReference/doc/_history/2",
        false,
    )
    .await;
    check(&v, "urn:uuid:cac5343d-8dde-47dc-9cc3-d7ec09b25510", true).await;
    let mut doc = definition();
    doc["differential"]["element"][0]["type"][0]["targetProfile"][0] =
        json!("https://example.org/unknown");
    check(&validator(FhirVersion::R5, doc), "Patient/123", true).await;
}

#[test]
fn version_limits_are_inclusive_and_keep_primitive_positions() {
    for (version, expected) in [
        (FhirVersion::R4, "Media"),
        (FhirVersion::R4B, "Media"),
        (FhirVersion::R5, "DocumentReference"),
        (FhirVersion::R6, "DocumentReference"),
    ] {
        let mut doc = definition();
        doc["snapshot"] = doc["differential"].clone();
        let parsed = StructureDefinition::from_json_for_version(doc, version).unwrap();
        let parsed = serde_json::to_value(parsed).unwrap();
        for view in ["snapshot", "differential"] {
            assert_eq!(
                parsed[view]["element"][0]["type"][0]["targetProfile"],
                json!([format!("{CORE}Binary"), format!("{CORE}{expected}")])
            );
        }
    }
}

#[tokio::test]
async fn unknown_resource_types_and_unsupported_bounds_remain_inconclusive() {
    let mut doc = definition();
    doc["differential"]["element"][0]["type"][0]["_targetProfile"] = json!([
        null,
        range("endFhirVersion", "4.3"),
        range("startFhirVersion", "unknown")
    ]);
    let v = validator(FhirVersion::R5, doc);
    check(&v, "Media/old", true).await;
    check(&v, "DocumentReference/example", true).await;
    check(&v, "Patient/123", false).await;
}

#[tokio::test]
async fn nested_extensions_use_both_named_profiles_and_base_choices() {
    let version = FhirVersion::R4;
    let sd = StructureDefinition::from_json_for_version(definition(), version).unwrap();
    let mut schemas = get_schemas(version).clone();
    schemas.insert("AttachmentReference".into(), translate(sd, None).unwrap());
    let v = FhirValidator::from_schemas(schemas, None);
    let patient = json!({"resourceType":"Patient","_active":{"extension":[{
        "url":"https://example.org/outer",
        "extension":[
            {"url":"sub","valueString":"ok"},
            {"url":URL,"valueReference":{"reference":"Patient/1"}},
            {"url":"sub","valueUnknown":"bad"},
            {"url":"AttachmentReference","valueReference":{"reference":"Patient/2"}},
            {"url":"sub","valueUnknown":"bad"}
        ]
    }]}});
    let result = v.validate(&patient, vec!["Patient".into()]).await;
    assert_eq!(result.errors.len(), 4, "{result:?}");
    for (i, issue) in result.errors.iter().enumerate() {
        assert_eq!(issue.path[3], json!(format!("extension[{}]", i + 1)));
        let field = if i % 2 == 0 {
            "valueReference"
        } else {
            "valueUnknown"
        };
        assert_eq!(issue.path[4], json!(field));
    }
}

#[tokio::test]
async fn transient_profile_miss_does_not_disable_later_dynamic_checks() {
    use octofhir_fhirschema::{FhirSchema, FhirSchemaModelProvider, SchemaProvider};
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    struct Dynamic {
        base: FhirSchemaModelProvider,
        profile: Arc<FhirSchema>,
        requested: AtomicBool,
    }
    #[async_trait::async_trait]
    impl SchemaProvider for Dynamic {
        async fn get_schema(&self, name: &str) -> Option<Arc<FhirSchema>> {
            if name == URL {
                return self
                    .requested
                    .swap(true, Ordering::Relaxed)
                    .then(|| self.profile.clone());
            }
            SchemaProvider::get_schema(&self.base, name).await
        }
    }
    let version = FhirVersion::R4;
    let sd = StructureDefinition::from_json_for_version(definition(), version).unwrap();
    let v = FhirValidator::new(Arc::new(Dynamic {
        base: FhirSchemaModelProvider::from_embedded(version),
        profile: Arc::new(translate(sd, None).unwrap()),
        requested: AtomicBool::new(false),
    }));
    let extension = json!({"url":URL, "valueReference":{"reference":"Patient/1"}});
    let patient = json!({"resourceType":"Patient","extension":[extension, extension]});
    let result = v.validate(&patient, vec!["Patient".into()]).await;
    assert_eq!(result.errors.len(), 1, "{result:?}");
    assert_eq!(result.errors[0].path[1], json!("extension[1]"));
    assert_eq!(result.errors[0].path[3], json!("reference"));
}
