//! A canonical target must implement CanonicalResource, directly or via an interface.
use octofhir_fhirschema::{
    FhirValidator, FhirVersion, StructureInterfaces, get_schemas, translate,
};
use serde_json::{Value, json};

const CORE: &str = "http://hl7.org/fhir/StructureDefinition/";
const LOCAL: &str = "https://example.org/StructureDefinition/";

fn declaration(name: &str, links: &[&str]) -> Value {
    let links: Vec<_> = links
        .iter()
        .map(|url| json!({"url":format!("{CORE}structuredefinition-implements"),"valueUri":url}))
        .collect();
    let mut sd = json!({
        "resourceType":"StructureDefinition","url":format!("{LOCAL}{name}"),"version":"1.0.0",
        "name":name,"status":"active","kind":"resource","abstract":false,"type":name,
        "baseDefinition":format!("{CORE}DomainResource"), "derivation":"specialization",
        "differential":{"element":[{"id":name,"path":name,"min":0,"max":"*"}]}
    });
    if !links.is_empty() {
        sd["extension"] = json!(links);
    }
    sd
}

fn profile(code: &str, targets: &[&str]) -> Value {
    let mut sd = declaration("Profile", &[]);
    sd["type"] = json!("Library");
    sd["baseDefinition"] = json!(format!("{CORE}Library"));
    sd["derivation"] = json!("constraint");
    sd["fhirVersion"] = json!("5.0.0");
    sd["differential"]["element"] = json!([{"id":"Library.relatedArtifact.resource","path":"Library.relatedArtifact.resource","type":[{"code":code, "targetProfile":targets}]}]);
    sd
}

fn validator(definitions: &[Value]) -> FhirValidator {
    let mut schemas = get_schemas(FhirVersion::R5).clone();
    let mut interfaces = StructureInterfaces::default();
    for definition in definitions {
        interfaces.register(definition);
        let schema = translate(serde_json::from_value(definition.clone()).unwrap(), None).unwrap();
        schemas.insert(schema.url.clone(), schema);
    }
    FhirValidator::from_schemas(schemas, None).with_structure_interfaces(interfaces)
}

async fn issues(v: &FhirValidator, sd: &Value) -> Vec<String> {
    let result = v.validate(sd, vec!["StructureDefinition".into()]).await;
    result
        .errors
        .into_iter()
        .map(|e| {
            assert_eq!(e.error_type, "FS1014", "{e:?}");
            assert!(e.message.unwrap().contains("CanonicalResource"));
            e.path
                .iter()
                .map(|p| p.as_str().unwrap())
                .collect::<Vec<_>>()
                .join(".")
        })
        .collect()
}

#[tokio::test]
async fn canonical_targets_check_each_alternative_and_respect_versions() {
    let v = validator(&[]);
    let library = format!("{CORE}Library|5.0.0");
    let patient = format!("{CORE}Patient|5.0.0");
    let mut sd = profile("canonical", &[&library, &patient]);
    sd["snapshot"] = sd["differential"].clone();
    assert_eq!(
        issues(&v, &sd).await,
        ["StructureDefinition.differential.element[0].type[0].targetProfile[1]"]
    );
    for t in [
        "CanonicalResource",
        "MetadataResource",
        "MedicationKnowledge",
        "Resource",
        "Patient|0.0.0",
    ] {
        assert!(
            issues(&v, &profile("canonical", &[&format!("{CORE}{t}")]))
                .await
                .is_empty(),
            "{t}"
        );
    }
    for t in ["Device", "Composition", "Patient"] {
        assert_eq!(
            issues(&v, &profile("canonical", &[&format!("{CORE}{t}")]))
                .await
                .len(),
            1,
            "{t}"
        );
    }
    assert!(
        issues(&v, &profile("Reference", &[&patient]))
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn cyclic_branches_terminate_and_a_second_branch_can_supply_the_interface() {
    let a = format!("{LOCAL}One");
    let b = format!("{LOCAL}Two");
    let metadata = format!("{CORE}MetadataResource");
    let sd = profile("canonical", &[&a]);
    let one = declaration("One", &[&b]);
    let two = declaration("Two", &[&a]);
    let v = validator(&[one.clone(), two]);
    assert_eq!(issues(&v, &sd).await.len(), 1);
    let v = validator(&[one.clone(), declaration("Two", &[&a, &metadata])]);
    assert!(issues(&v, &sd).await.is_empty());
    let v = validator(&[one]);
    assert!(issues(&v, &sd).await.is_empty());
}

#[tokio::test]
async fn constraints_inherit_canonical_status_and_unknown_targets_remain_unproven() {
    for (parent, errors) in [("Library", 0), ("Patient", 1)] {
        let mut base = declaration("Local", &[]);
        base["type"] = json!(parent);
        base["baseDefinition"] = json!(format!("{CORE}{parent}"));
        base["derivation"] = json!("constraint");
        base["differential"]["element"] = json!([{"id":parent,"path":parent}]);
        let v = validator(&[base]);
        assert_eq!(
            issues(&v, &profile("canonical", &[&format!("{LOCAL}Local")]))
                .await
                .len(),
            errors
        );
        assert!(
            issues(&v, &profile("canonical", &[&format!("{LOCAL}Missing")]))
                .await
                .is_empty()
        );
    }
}
