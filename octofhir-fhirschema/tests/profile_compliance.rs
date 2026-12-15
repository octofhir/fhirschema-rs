//! A compliesWithProfile claim compares the effective rules of two profiles.
//! Their baseDefinition URLs and local slice names need not be identical.
use octofhir_fhirschema::{FhirValidator, FhirVersion, get_schemas, translate};
use serde_json::{Value, json};

const CLAIM: &str =
    "http://hl7.org/fhir/StructureDefinition/structuredefinition-compliesWithProfile";
const TARGET: &str = "https://example.org/StructureDefinition/Target";

fn profile(name: &str, rows: Value) -> Value {
    json!({
        "resourceType":"StructureDefinition","url":format!("https://example.org/StructureDefinition/{name}"),
        "name":name,"status":"active","kind":"resource","abstract":false,"type":"Patient",
        "baseDefinition":"http://hl7.org/fhir/StructureDefinition/Patient",
        "version":"1.0","derivation":"constraint","differential":{"element":rows}
    })
}

fn validator(profiles: &[Value]) -> FhirValidator {
    let mut schemas = get_schemas(FhirVersion::R5).clone();
    for profile in profiles {
        let schema = translate(serde_json::from_value(profile.clone()).unwrap(), None).unwrap();
        schemas.insert(schema.url.clone(), schema);
    }
    FhirValidator::from_schemas(schemas, None)
}

fn candidate(rows: Value) -> Value {
    let mut sd = profile("Candidate", rows);
    sd["extension"] = json!([{"url": CLAIM,"valueCanonical": TARGET}]);
    sd
}

async fn check(v: &FhirValidator, sd: &Value, violation: Option<&str>) {
    let result = v.validate(sd, vec!["StructureDefinition".into()]).await;
    if let Some(reason) = violation {
        assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
        let error = &result.errors[0];
        assert_eq!(error.error_type, "FS1014");
        assert_eq!(
            error.path,
            [
                json!("StructureDefinition"),
                json!("extension[0]"),
                json!("valueCanonical")
            ]
        );
        let message = error.message.as_deref().unwrap();
        assert!(
            message.contains(TARGET) && message.contains(reason),
            "{message}"
        );
    } else {
        assert!(result.errors.is_empty(), "{:?}", result.errors);
    }
}

#[tokio::test]
async fn inherited_limits_and_versioned_claims() {
    let base = profile("Base", json!([{"path":"Patient.name","min":1,"max":"2"}]));
    let mut target = profile("Target", json!([{"path":"Patient"}]));
    target["baseDefinition"] = base["url"].clone();
    let v = validator(&[base, target]);
    let mut sd = candidate(json!([{"path":"Patient.name","max":"0"}]));
    check(&v, &sd, Some("Patient.name")).await;
    sd["differential"]["element"] = json!([{"path":"Patient.name","min":1,"max":"*"}]);
    check(&v, &sd, Some("maximum")).await;
    sd["extension"][0]["valueCanonical"] = json!(format!("{TARGET}|2.0"));
    check(&v, &sd, None).await;
    sd["extension"][0]["valueCanonical"] = json!(format!("{TARGET}|1.0"));
    check(&v, &sd, Some("maximum")).await;
    sd["differential"]["element"] = json!([{"path":"Patient.name","min":1,"max":"1"}]);
    check(&v, &sd, None).await;
    sd["differential"]["element"] = json!([{"path":"Patient.active","min":1}]);
    check(&v, &sd, Some("minimum")).await;
    sd["baseDefinition"] = json!(TARGET);
    check(&v, &sd, None).await;
    sd["baseDefinition"] = json!("https://example.org/StructureDefinition/Unknown");
    check(&v, &sd, None).await;
}

#[tokio::test]
async fn honor_stronger_bindings_and_fixed_values_that_satisfy_a_pattern() {
    let rules = json!([{"path":"Patient.maritalStatus",
        "binding":{"strength":"extensible","valueSet":"https://example.org/ValueSet/Marital"},
        "patternCodeableConcept":{"coding":[{"system":"urn:example","code":"M"}]}}]);
    let v = validator(&[profile("Target", rules.clone())]);
    let mut sd = candidate(rules);
    let row = &mut sd["differential"]["element"][0];
    row["binding"]["strength"] = json!("required");
    row.as_object_mut()
        .unwrap()
        .remove("patternCodeableConcept");
    row["fixedCodeableConcept"] =
        json!({"coding":[{"system":"urn:example","code":"M","version":"2"}]});
    check(&v, &sd, None).await;
    sd["differential"]["element"][0]["binding"]["strength"] = json!("preferred");
    check(&v, &sd, Some("binding")).await;
    sd["differential"]["element"][0]["binding"]["strength"] = json!("required");
    sd["differential"]["element"][0]["fixedCodeableConcept"]["coding"][0]["code"] = json!("S");
    check(&v, &sd, Some("pattern")).await;
    sd["differential"]["element"] = json!([{"path":"Patient.maritalStatus","max":"0"}]);
    check(&v, &sd, None).await;
}

#[tokio::test]
async fn compare_required_invariants_by_expression_and_severity() {
    let rules = json!([{"path":"Patient.name","constraint":[
        {"key":"name-1","expression":"family.exists()","severity":"error","human":"Family required"}
    ]}]);
    let v = validator(&[profile("Target", rules.clone())]);
    let mut sd = candidate(rules);
    sd["differential"]["element"][0]["constraint"][0]["key"] = json!("local-2");
    check(&v, &sd, None).await;
    sd["differential"]["element"][0]["constraint"][0]["severity"] = json!("warning");
    check(&v, &sd, Some("name-1")).await;
}

fn identifiers(rules: &str, name: &str, system: &str, min: u8) -> Value {
    json!([{"path":"Patient.identifier","id":"Patient.identifier","slicing":{
        "discriminator":[{"type":"value","path":"system"}],"rules":rules}},
        {"path":"Patient.identifier","id":format!("Patient.identifier:{name}"),"sliceName":name,
         "min":min,"max":"1"},
        {"path":"Patient.identifier.system","id":format!("Patient.identifier:{name}.system"),
         "patternUri":system}
    ])
}

#[tokio::test]
async fn discriminate_slices_by_value_instead_of_slice_name() {
    let v = validator(&[profile(
        "Target",
        identifiers("open", "primary", "urn:one", 1),
    )]);
    check(
        &v,
        &candidate(identifiers("open", "renamed", "urn:one", 1)),
        None,
    )
    .await;
    check(
        &v,
        &candidate(identifiers("open", "primary", "urn:two", 1)),
        Some("primary"),
    )
    .await;
    check(
        &v,
        &candidate(identifiers("open", "renamed", "urn:one", 0)),
        Some("primary"),
    )
    .await;
    let v = validator(&[profile(
        "Target",
        identifiers("closed", "primary", "urn:one", 0),
    )]);
    check(
        &v,
        &candidate(identifiers("closed", "other", "urn:two", 1)),
        Some("other"),
    )
    .await;
    check(
        &v,
        &candidate(identifiers("open", "primary", "urn:one", 1)),
        Some("closed"),
    )
    .await;
}

#[tokio::test]
async fn a_slice_cannot_exceed_the_maximum_of_its_parent() {
    let v = validator(&[profile(
        "Target",
        identifiers("open", "primary", "urn:one", 0),
    )]);
    let mut rows = identifiers("open", "local", "urn:one", 0);
    rows[1]["max"] = json!("*");
    check(&v, &candidate(rows.clone()), Some("slice maximum")).await;
    rows[0]["max"] = json!("1");
    check(&v, &candidate(rows), None).await;
}

#[tokio::test]
async fn an_unresolved_or_unrelated_claim_does_not_add_an_error() {
    let v = validator(&[profile("Target", json!([{"path":"Patient.name","min":1}]))]);
    let mut sd = candidate(json!([{"path":"Patient.name","min":0}]));
    sd["extension"] = json!([
        {"url":"https://example.org/StructureDefinition/related","valueCanonical":TARGET},
        {"url":CLAIM,"valueCanonical":"https://example.org/StructureDefinition/Unknown"}
    ]);
    check(&v, &sd, None).await;
}

fn paired(name: &str, use_code: &str, reverse: bool) -> Value {
    let mut rows = identifiers("closed", name, "urn:one", 1);
    let keys = rows[0]["slicing"]["discriminator"].as_array_mut().unwrap();
    keys.push(json!({"type":"value","path":"use"}));
    if reverse {
        keys.reverse();
    }
    rows.as_array_mut().unwrap().push(json!({"path":"Patient.identifier.use","id":format!("Patient.identifier:{name}.use"),"fixedCode":use_code}));
    rows
}

#[tokio::test]
async fn composite_discriminators_match_by_all_values_in_any_order() {
    let v = validator(&[profile("Target", paired("primary", "official", false))]);
    check(&v, &candidate(paired("renamed", "official", true)), None).await;
    check(
        &v,
        &candidate(paired("renamed", "usual", true)),
        Some("primary"),
    )
    .await;
    let mut incomplete = paired("renamed", "usual", false);
    incomplete.as_array_mut().unwrap().pop();
    check(&v, &candidate(incomplete), None).await;
}

fn extension(name: &str, base: &str, url: &str) -> Value {
    let mut sd = profile(
        name,
        json!([{"id":"Extension.url","path":"Extension.url","fixedUri":url}]),
    );
    sd["kind"] = json!("complex-type");
    sd["type"] = json!("Extension");
    sd["baseDefinition"] = json!(base);
    sd
}

async fn rule_paths(v: &FhirValidator, sd: &Value) -> Vec<String> {
    v.validate(sd, vec!["StructureDefinition".into()])
        .await
        .errors
        .into_iter()
        .map(|e| {
            assert_eq!(e.error_type, "FS1014", "{e:?}");
            e.path
                .iter()
                .map(|p| p.as_str().unwrap())
                .collect::<Vec<_>>()
                .join(".")
        })
        .collect()
}

#[tokio::test]
async fn root_extension_url_and_inherited_identity_are_distinct() {
    let core = "http://hl7.org/fhir/StructureDefinition/Extension";
    let base = extension("Target", core, TARGET);
    let v = validator(std::slice::from_ref(&base));
    assert!(rule_paths(&v, &base).await.is_empty());
    let mut wrong = extension("Child", core, TARGET);
    wrong["snapshot"] = wrong["differential"].clone();
    assert_eq!(
        rule_paths(&v, &wrong).await,
        ["StructureDefinition.differential.element[0].fixedUri"]
    );
    let mut child = extension("Child", TARGET, TARGET);
    assert!(rule_paths(&v, &child).await.is_empty());
    child["differential"]["element"][0]["fixedUri"] = child["url"].clone();
    assert_eq!(
        rule_paths(&v, &child).await,
        ["StructureDefinition.differential.element[0].fixedUri"]
    );
    child["baseDefinition"] = json!(format!("{TARGET}|unknown"));
    assert!(rule_paths(&v, &child).await.is_empty());
}

#[tokio::test]
async fn choice_paths_use_the_base_variants() {
    let mut sd = profile(
        "Reading",
        json!([{"id":"Observation.valueQuantity","path":"Observation.valueBla"}]),
    );
    sd["type"] = json!("Observation");
    sd["baseDefinition"] = json!("http://hl7.org/fhir/StructureDefinition/Observation");
    let v = validator(&[]);
    assert_eq!(
        rule_paths(&v, &sd).await,
        ["StructureDefinition.differential.element[0].path"]
    );
    for path in ["Observation.value[x]", "Observation.valueQuantity"] {
        sd["differential"]["element"][0]["path"] = json!(path);
        assert!(rule_paths(&v, &sd).await.is_empty());
    }
}

#[tokio::test]
async fn inherited_patterns_allow_extra_fields_but_fixed_objects_are_exact() {
    let mut sd = profile(
        "Child",
        json!([{
            "path":"Patient.maritalStatus",
            "fixedCodeableConcept":{"coding":[{"system":"urn:example","code":"M"}],"text":"Married"}
        }]),
    );
    sd["baseDefinition"] = json!(TARGET);
    for key in ["patternCodeableConcept", "fixedCodeableConcept"] {
        let base = profile(
            "Target",
            json!([{
                "path":"Patient.maritalStatus", (key):{"coding":[{"system":"urn:example","code":"M"}]}
            }]),
        );
        let v = validator(&[base]);
        let paths = rule_paths(&v, &sd).await;
        if key == "patternCodeableConcept" {
            assert!(paths.is_empty());
        } else {
            assert_eq!(
                paths,
                ["StructureDefinition.differential.element[0].fixedCodeableConcept"]
            );
        }
    }
}

#[tokio::test]
async fn extension_discriminators_check_simple_fields_once_across_views() {
    let v = FhirValidator::from_embedded(FhirVersion::R5, None);
    for (field, valid) in [
        ("url", true),
        ("extension", true),
        ("id", true),
        ("$this", true),
        ("value.ofType(Coding)", true),
        ("type", false),
    ] {
        let mut sd = profile(
            "Split",
            json!([{"id":"Patient.extension","path":"Patient.extension","slicing":{"rules":"open","discriminator":[{"type":"value","path":field}]}}]),
        );
        sd["snapshot"] = sd["differential"].clone();
        let issues = rule_paths(&v, &sd).await;
        if valid {
            assert!(issues.is_empty(), "{field} {issues:?}");
        } else {
            assert_eq!(
                issues,
                ["StructureDefinition.differential.element[0].slicing.discriminator[0].path"]
            );
        }
    }
}

#[tokio::test]
async fn guide_globals_apply_at_each_resource_boundary_and_honor_version_pins() {
    let target = profile("Target", json!([{"path":"Patient.birthDate","min":1}]));
    let guide = json!({"resourceType":"ImplementationGuide","global":[{"type":"Patient","profile":format!("{TARGET}|1.0")}]});
    let v = validator(std::slice::from_ref(&target))
        .with_implementation_guide(&guide)
        .with_implementation_guide(&guide);
    let patient = json!({"resourceType":"Patient"});
    let result = v
        .validate(&patient, vec!["Patient".into(), TARGET.into()])
        .await;
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    let bundle = json!({"resourceType":"Bundle","type":"collection","entry":[
        {"resource":{"resourceType":"Patient","birthDate":"2000-01-01"}},
        {"resource":{"resourceType":"Organization"}},
        {"resource":patient}
    ]});
    let result = v.validate(&bundle, vec!["Bundle".into()]).await;
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert_eq!(result.errors[0].path[1], json!("entry[2]"));
    assert_eq!(
        result.errors[0].schema_path,
        Some(vec![json!(format!("{TARGET}|1.0"))])
    );
    let mut wrong = guide;
    wrong["global"][0]["profile"] = json!(format!("{TARGET}|9.0"));
    let result = validator(&[target])
        .with_implementation_guide(&wrong)
        .validate(&patient, vec!["Patient".into()])
        .await;
    assert_eq!(result.errors[0].error_type, "FS1002");
}

#[tokio::test]
async fn contained_overlay_inherits_practitioner_fields_and_keeps_resource_checks() {
    let target = profile(
        "Target",
        json!([
            {"path":"Patient.contained","type":[{"code":"Practitioner"}]},
            {"path":"Patient.contained.name","min":1,"max":"1"},
            {"path":"Patient.contained.name.family","min":1}
        ]),
    );
    let v = validator(&[target]);
    let good = json!({"resourceType":"Practitioner","id":"p","active":true,
        "name":[{"family":"Smith","given":["Sam"]}]});
    for (child, valid) in [
        (good.clone(), true),
        (json!({"resourceType":"Practitioner","id":"p"}), false),
        (
            json!({"resourceType":"Practitioner","id":"p","name":[{"given":["Sam"]}]}),
            false,
        ),
        (
            json!({"resourceType":"Practitioner","id":"p","name":[{"family":"A"},{"family":"B"}]}),
            false,
        ),
        (
            json!({"resourceType":"Patient","id":"p","name":[{"family":"Smith"}]}),
            false,
        ),
        (
            {
                let mut bad = good;
                bad["active"] = json!("yes");
                bad
            },
            false,
        ),
    ] {
        let patient = json!({"resourceType":"Patient","contained":[child],"generalPractitioner":[{"reference":"#p"}]});
        let result = v.validate(&patient, vec![TARGET.into()]).await;
        assert_eq!(result.valid, valid, "{patient}: {:?}", result.errors);
    }
}

#[tokio::test]
async fn invariant_focus_uses_the_type_inherited_from_the_embedded_resource() {
    use octofhir_fhirschema::{InMemorySchemaProvider, validation::SchemaCompiler};
    use std::sync::Arc;
    let rule = json!([{"key":"focus","severity":"error","human":"Check type","expression":"%context.type().name.exists()"}]);
    let doc = profile(
        "Target",
        json!([
            {"path":"Patient.contained","type":[{"code":"Practitioner"}]},
            {"path":"Patient.contained.name","constraint":rule},
            {"path":"Patient.generalPractitioner","constraint":rule}
        ]),
    );
    let mut provider = InMemorySchemaProvider::new();
    for (key, schema) in get_schemas(FhirVersion::R5) {
        provider.add_schema_owned(key.clone(), schema.clone());
    }
    provider.add_schema_owned(
        TARGET,
        translate(serde_json::from_value(doc).unwrap(), None).unwrap(),
    );
    let compiler = SchemaCompiler::new(Arc::new(provider));
    let schema = compiler.compile(TARGET).await.unwrap();
    let name = &schema.elements["contained"].children["name"];
    assert!(name.is_array);
    assert_eq!(name.invariant_type.as_deref(), Some("HumanName"));
    assert_eq!(
        schema.elements["generalPractitioner"]
            .invariant_type
            .as_deref(),
        Some("Reference")
    );
}

#[tokio::test]
async fn contained_required_bindings_use_their_own_profile_scope() {
    use octofhir_fhirschema::StructureInterfaces;
    let rows = json!([{"id":"Patient.gender","path":"Patient.gender","binding":{"strength":"required","valueSet":"#local"}}]);
    let mut base = profile("Target", rows.clone());
    base["contained"] = json!([{"resourceType":"ValueSet","id":"local","status":"active",
        "compose":{"include":[{"system":"http://hl7.org/fhir/administrative-gender",
            "concept":[{"code":"male"},{"code":"female"}]}]}}]);
    let mut interfaces = StructureInterfaces::default();
    interfaces.register(&base);
    let v = validator(std::slice::from_ref(&base)).with_structure_interfaces(interfaces);
    let mut sd = candidate(rows);
    sd["contained"] = base["contained"].clone();
    check(&v, &sd, None).await;
    sd["contained"][0]["compose"]["include"][0]["concept"] = json!([{"code":"female"}]);
    check(&v, &sd, None).await;
    sd["contained"][0]["compose"]["include"][0]["concept"] =
        json!([{"code":"female"},{"code":"other"}]);
    check(&v, &sd, Some("outside the claimed required ValueSet")).await;
    sd["contained"][0]["compose"]["include"][0]["version"] = json!("2");
    check(&v, &sd, None).await;
    sd["contained"][0]["compose"]["include"][0]
        .as_object_mut()
        .unwrap()
        .remove("version");
    sd["contained"][0]["compose"]["exclude"] = json!([{"system":"http://hl7.org/fhir/administrative-gender","concept":[{"code":"other"}]}]);
    check(&v, &sd, None).await;
}

#[tokio::test]
async fn explicit_non_bindable_type_slice_is_distinct_from_inherited_snapshot_binding() {
    let v = FhirValidator::from_embedded(FhirVersion::R4, None);
    for (ty, declared, expected) in [
        ("boolean", true, 1),
        ("boolean", false, 0),
        ("Range", true, 0),
        ("string", true, 0),
    ] {
        let row = json!({"id":"Observation.value[x]:typed","path":"Observation.value[x]","sliceName":"typed",
            "type":[{"code":ty}],"binding":{"strength":"required","valueSet":"http://example.org/ValueSet/test"}});
        let mut sd = profile("Test", json!([row]));
        sd["type"] = json!("Observation");
        sd["baseDefinition"] = json!("http://hl7.org/fhir/StructureDefinition/Observation");
        sd["snapshot"] = json!({"element":[row]});
        if !declared {
            sd["differential"]["element"][0]
                .as_object_mut()
                .unwrap()
                .remove("binding");
        }
        let result = v.validate(&sd, vec!["StructureDefinition".into()]).await;
        assert_eq!(result.errors.len(), expected, "{result:?}");
        if expected == 1 {
            assert_eq!(result.errors[0].path.last(), Some(&json!("binding")));
        }
    }
}
