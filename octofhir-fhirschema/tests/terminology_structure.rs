//! Structural checks on terminology resources need no terminology server.
use octofhir_fhirschema::{FhirValidator, FhirVersion};
use serde_json::{Value, json};

async fn paths(validator: &FhirValidator, resource: &Value) -> Vec<String> {
    let kind = resource["resourceType"].as_str().unwrap();
    let result = validator.validate(resource, vec![kind.to_owned()]).await;
    let mut paths = result
        .errors
        .iter()
        .map(|issue| {
            assert_eq!(issue.error_type, "FS1014", "{issue:?}");
            issue
                .path
                .iter()
                .map(|part| part.as_str().unwrap())
                .collect::<Vec<_>>()
                .join(".")
        })
        .collect::<Vec<_>>();
    paths.sort();
    paths
}

#[tokio::test]
async fn included_and_excluded_systems_require_absolute_uris_even_when_contained() {
    for version in [
        FhirVersion::R4,
        FhirVersion::R4B,
        FhirVersion::R5,
        FhirVersion::R6,
    ] {
        let validator = FhirValidator::from_embedded(version, None);
        let mut values = json!({
            "resourceType":"ValueSet","status":"active",
            "contained":[{"resourceType":"CodeSystem","id":"local","status":"active",
                "url":"https://example.org/cs","content":"complete"}],
            "compose":{
                "include":[
                    {"system":"https://example.org/cs","_system":{"extension":[{
                        "url":"http://hl7.org/fhir/StructureDefinition/valueset-system","valueCanonical":"#local"
                    }]}},
                    {"valueSet":["https://example.org/vs"]}
                ],
                "exclude":[{"system":"urn:oid:1.2.3.4"}]
            }
        });
        assert_eq!(
            paths(&validator, &values).await,
            Vec::<String>::new(),
            "{version:?}"
        );
        values["compose"]["include"][0]["system"] = json!("#local");
        values["compose"]["exclude"][0]["system"] = json!("CodeSystem/local");
        assert_eq!(
            paths(&validator, &values).await,
            [
                "ValueSet.compose.exclude[0].system",
                "ValueSet.compose.include[0].system"
            ],
            "{version:?}"
        );
    }
}

#[tokio::test]
async fn terminology_canonical_urls_are_checked_on_the_resource_and_its_children() {
    let validator = FhirValidator::from_embedded(FhirVersion::R4, None);
    let mut vs = json!({
        "resourceType":"ValueSet","url":"ValueSet/example","status":"active",
        "contained":[{"resourceType":"CodeSystem","id":"local","status":"active",
            "url":"local","content":"not-present"}],
        "compose":{"include":[{"system":"#local"}]}
    });
    let invalid = [
        "ValueSet.compose.include[0].system",
        "ValueSet.contained[0].url",
        "ValueSet.url",
    ];
    assert_eq!(paths(&validator, &vs).await, invalid);
    vs["url"] = json!("urn:uuid:6a2ee390-978e-42c6-8f88-c17dff3bd8a");
    vs["contained"][0]["url"] = json!("urn:uuid:f3b2bd36-199b-4591-b4db-f49db0912b6");
    assert_eq!(paths(&validator, &vs).await, invalid);
    vs["url"] = json!("urn:uuid:6a2ee390-978e-42c6-8f88-c17dff3bd8a3");
    vs["contained"][0]["url"] = json!("urn:uuid:f3b2bd36-199b-4591-b4db-f49db0912b62");
    vs["compose"]["include"][0]["system"] = vs["contained"][0]["url"].clone();
    assert!(paths(&validator, &vs).await.is_empty());
}

#[tokio::test]
async fn a_code_system_supplement_cannot_declare_complete_content() {
    for version in [
        FhirVersion::R4,
        FhirVersion::R4B,
        FhirVersion::R5,
        FhirVersion::R6,
    ] {
        let validator = FhirValidator::from_embedded(version, None);
        let mut cs = json!({"resourceType":"CodeSystem","status":"active","content":"complete"});
        assert!(paths(&validator, &cs).await.is_empty());
        cs["supplements"] = json!("http://loinc.org");
        assert_eq!(paths(&validator, &cs).await, ["CodeSystem.content"]);
        cs["content"] = json!("supplement");
        assert!(paths(&validator, &cs).await.is_empty());
    }
}

#[tokio::test]
async fn a_supplement_needs_its_base_system_without_a_fhirpath_evaluator() {
    for version in [FhirVersion::R4, FhirVersion::R5, FhirVersion::R6] {
        let v = FhirValidator::from_embedded(version, None);
        let cs = json!({"resourceType":"CodeSystem","status":"draft","content":"supplement"});
        let result = v.validate(&cs, vec!["CodeSystem".into()]).await;
        assert_eq!(result.errors.len(), 1, "{result:?}");
        assert_eq!(result.errors[0].error_type, "FS1011");
        assert_eq!(
            result.errors[0].path,
            [json!("CodeSystem"), json!("supplements")]
        );
    }
}

#[tokio::test]
async fn a_system_version_is_separate_and_ordinary_uri_fields_can_still_be_relative() {
    let v = FhirValidator::from_embedded(FhirVersion::R5, None);
    let mut set = json!({"resourceType":"ValueSet","status":"active",
        "compose":{"include":[{"system":"http://loinc.org","version":"2.78"}]}});
    assert!(paths(&v, &set).await.is_empty());
    for invalid in [
        "http://loinc.org|2.78",
        "https://example.org/missing space",
        "urn:uuid:FB486BE5-9BBA-49FB-9328-DABAC17E0C60",
    ] {
        set["compose"]["include"][0]["system"] = json!(invalid);
        assert_eq!(
            paths(&v, &set).await,
            ["ValueSet.compose.include[0].system"]
        );
    }
    let params =
        json!({"resourceType":"Parameters","parameter":[{"name":"link","valueUri":"#fragment"}]});
    assert!(paths(&v, &params).await.is_empty());
}

#[tokio::test]
async fn duplicate_code_system_properties_report_the_later_declaration() {
    let v = FhirValidator::from_embedded(FhirVersion::R4, None);
    let mut cs = json!({"resourceType":"CodeSystem","status":"active","content":"complete",
        "property":[{"code":"rank","uri":"urn:test:rank","type":"integer"},
                    {"code":"Rank","uri":"urn:test:other","type":"integer"},
                    {"code":"active","type":"boolean"}]});
    assert!(paths(&v, &cs).await.is_empty());
    cs["property"][1]["uri"] = json!("urn:test:rank");
    cs["property"][2]["code"] = json!("rank");
    assert_eq!(
        paths(&v, &cs).await,
        ["CodeSystem.property[1].uri", "CodeSystem.property[2].code"]
    );
}

#[tokio::test]
async fn declared_property_types_apply_to_descendants_and_primitive_extensions() {
    let v = FhirValidator::from_embedded(FhirVersion::R5, None);
    let mut cs = json!({"resourceType":"CodeSystem","status":"active","content":"complete",
    "property":[{"code":"rank","type":"integer"},{"code":"label","type":"code"},
                {"code":"alias","type":"Coding"}],
    "concept":[{"code":"top","concept":[{"code":"child","property":[
        {"code":"rank","valueInteger":1},{"code":"label","valueCode":"abc"},
        {"code":"alias","valueCoding":{"code":"other"}},{"code":"undeclared","valueString":"open"}
    ]}]}]});
    assert!(paths(&v, &cs).await.is_empty());
    cs["concept"][0]["concept"][0]["property"] = json!([
        {"code":"rank","valueString":"1"},{"code":"label","valueString":"abc"},
        {"code":"alias","valueCode":"other"},
        {"code":"rank","_valueBoolean":{"extension":[{"url":"https://example.org/missing","valueString":"unknown"}]}}
    ]);
    assert_eq!(
        paths(&v, &cs).await,
        [
            "CodeSystem.concept[0].concept[0].property[0].valueString",
            "CodeSystem.concept[0].concept[0].property[1].valueString",
            "CodeSystem.concept[0].concept[0].property[2].valueCode",
            "CodeSystem.concept[0].concept[0].property[3]._valueBoolean"
        ]
    );
}

fn parameterized_set() -> Value {
    json!({"resourceType":"ValueSet","status":"active",
        "extension":[{"url":"http://hl7.org/fhir/tools/StructureDefinition/valueset-parameter",
            "extension":[{"url":"name","valueCode":"include-old"},{"url":"documentation","valueMarkdown":"Include historical codes"}]}],
        "compose":{"include":[{"system":"urn:test:cs"}],
            "exclude":[{"system":"urn:test:cs","filter":[{"op":"=","property":"retired",
                "_value":{"extension":[{"url":"http://hl7.org/fhir/StructureDefinition/cqf-expression",
                    "valueExpression":{"language":"text/fhirpath","expression":"%include-old"}}]}}]}]}})
}

#[tokio::test]
async fn filter_expressions_use_local_parameter_names_and_fhirpath() {
    let v = FhirValidator::from_embedded(FhirVersion::R4, None);
    let mut vs = parameterized_set();
    assert!(paths(&v, &vs).await.is_empty());
    let pointer = "/compose/exclude/0/filter/0/_value/extension/0/valueExpression";
    vs.pointer_mut(pointer).unwrap()["expression"] = json!("%include-new");
    assert_eq!(
        paths(&v, &vs).await,
        ["ValueSet.compose.exclude[0].filter[0]._value.extension[0].valueExpression.expression"]
    );
    vs.pointer_mut(pointer).unwrap()["language"] = json!("text/cql");
    assert_eq!(
        paths(&v, &vs).await,
        ["ValueSet.compose.exclude[0].filter[0]._value.extension[0].valueExpression.language"]
    );
    vs["compose"]["exclude"][0]["filter"][0]["_value"]["extension"][0]["url"] =
        json!("https://example.org/other");
    assert!(paths(&v, &vs).await.is_empty());
}

#[tokio::test]
async fn filter_parameters_are_scoped_to_the_value_set_even_inside_a_bundle() {
    let v = FhirValidator::from_embedded(FhirVersion::R4, None);
    let mut vs = parameterized_set();
    let field = "/compose/exclude/0/filter/0/_value/extension/0/valueExpression/expression";
    for expression in [
        "%include-old and true",
        "%`include-old`",
        "('%literal' = 'ok') /* %comment */",
        "%resource.exists()",
    ] {
        *vs.pointer_mut(field).unwrap() = json!(expression);
        assert!(paths(&v, &vs).await.is_empty(), "{expression}");
    }
    *vs.pointer_mut(field).unwrap() = json!("%include-old and %missing");
    assert_eq!(
        paths(&v, &vs).await,
        ["ValueSet.compose.exclude[0].filter[0]._value.extension[0].valueExpression.expression"]
    );
    let mut bundle = json!({"resourceType":"Bundle","type":"collection","entry":[
        {"fullUrl":"https://example.org/ValueSet/first","resource":parameterized_set()},
        {"fullUrl":"https://example.org/ValueSet/second","resource":parameterized_set()}
    ]});
    bundle["entry"][1]["resource"]
        .as_object_mut()
        .unwrap()
        .remove("extension");
    assert_eq!(
        paths(&v, &bundle).await,
        [
            "Bundle.entry[1].resource.compose.exclude[0].filter[0]._value.extension[0].valueExpression.expression"
        ]
    );
}

#[tokio::test]
async fn supplement_identity_is_independent_of_base_version() {
    let v = FhirValidator::from_embedded(FhirVersion::R5, None);
    let mut cs = json!({"resourceType":"CodeSystem","status":"active","url":"https://test.org/base","version":"2","content":"supplement"});
    for reference in ["https://test.org/base", "https://test.org/base|1"] {
        cs["supplements"] = json!(reference);
        assert_eq!(paths(&v, &cs).await, ["CodeSystem.url"]);
    }
    cs["url"] = json!("https://test.org/base-supplement");
    assert!(paths(&v, &cs).await.is_empty());
}

#[tokio::test]
async fn local_value_set_imports_resolve_siblings_and_preserve_indexes() {
    let v = FhirValidator::from_embedded(FhirVersion::R5, None);
    let mut vs = json!({"resourceType":"ValueSet","status":"active",
    "compose":{"include":[{"valueSet":["#first"]}]},
    "contained":[
        {"resourceType":"ValueSet","id":"first","status":"active",
         "compose":{"include":[{"system":"https://example.org/cs"}],
                    "exclude":[{"valueSet":["https://example.org/other#remote","#second"]}]}},
        {"resourceType":"ValueSet","id":"second","status":"active"}
    ]});
    assert!(paths(&v, &vs).await.is_empty());
    vs["contained"][0]["compose"]["exclude"][0]["valueSet"][1] = json!("#missing");
    assert_eq!(
        paths(&v, &vs).await,
        ["ValueSet.contained[0].compose.exclude[0].valueSet[1]"]
    );
}

#[tokio::test]
async fn local_value_set_imports_are_scoped_to_each_bundle_entry() {
    let v = FhirValidator::from_embedded(FhirVersion::R5, None);
    let vs = json!({"resourceType":"ValueSet","status":"active",
        "compose":{"include":[{"valueSet":["#local"]}]}});
    assert_eq!(
        paths(&v, &vs).await,
        ["ValueSet.compose.include[0].valueSet[0]"]
    );
    let mut bundle = json!({"resourceType":"Bundle","type":"collection","entry":[
        {"fullUrl":"https://example.org/ValueSet/a","resource":vs},
        {"fullUrl":"https://example.org/ValueSet/b","resource":vs}
    ]});
    bundle["entry"][0]["resource"]["contained"] = json!([
        {"resourceType":"ValueSet","status":"active","id":"local"}
    ]);
    assert_eq!(
        paths(&v, &bundle).await,
        ["Bundle.entry[1].resource.compose.include[0].valueSet[0]"]
    );
}
