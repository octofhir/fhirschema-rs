//! Checks apply to declared FHIR types and unambiguous, local definitions only.
use octofhir_fhirschema::{FhirValidator, FhirVersion, LocalTerminology, get_schemas};
use serde_json::{Value, json};
use std::sync::Arc;
const SYSTEM: &str = "https://example.org/cs";
const SCOPE: &str = "https://example.org/vs";

fn system() -> Value {
    json!({"resourceType":"CodeSystem","content":"complete","caseSensitive":true,"url":SYSTEM,
    "version":"1","concept":[{"code":"parent","concept":[{"code":"A"}]}]})
}
fn validator(version: FhirVersion, resources: &[Value]) -> FhirValidator {
    let mut local = LocalTerminology::default();
    for r in resources {
        local.register(r);
    }
    FhirValidator::from_schemas(get_schemas(version).clone(), None)
        .with_local_terminology(Arc::new(local))
}
async fn issues(v: &FhirValidator, resource: Value) -> Vec<String> {
    let report = v
        .validate(
            &resource,
            vec![resource["resourceType"].as_str().unwrap().to_owned()],
        )
        .await;
    report
        .errors
        .iter()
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
fn observation(coding: Value) -> Value {
    json!({"resourceType":"Observation","status":"final","code":{"coding":[coding]}})
}

#[tokio::test]
async fn checks_nested_codes_and_only_coding_fields() {
    let v = validator(FhirVersion::R4, &[system()]);
    assert!(
        issues(&v, observation(json!({"system":SYSTEM,"code":"A"})))
            .await
            .is_empty()
    );
    assert_eq!(
        issues(&v, observation(json!({"system":SYSTEM,"code":"a"}))).await,
        ["Observation.code.coding[0].code"]
    );
    let mut obs = observation(json!({"system":"https://other.org","code":"other"}));
    obs["valueQuantity"] = json!({"value":3,"system":SYSTEM,"code":"missing"});
    assert!(issues(&v, obs).await.is_empty());
}
#[tokio::test]
async fn supplements_cannot_introduce_codes_or_be_used_as_systems() {
    let mut supplement = system();
    supplement["url"] = json!("https://example.org/supplement");
    supplement["supplements"] = json!(SYSTEM);
    supplement["concept"] = json!([{"code":"extra"}]);
    let v = validator(FhirVersion::R4, &[system(), supplement]);
    assert_eq!(
        issues(
            &v,
            observation(json!({"system":"https://example.org/supplement","code":"extra"}))
        )
        .await,
        ["Observation.code.coding[0].system"]
    );
    assert_eq!(
        issues(&v, observation(json!({"system":SYSTEM,"code":"extra"}))).await,
        ["Observation.code.coding[0].code"]
    );
}
#[tokio::test]
async fn fragment_unknown_version_and_ambiguous_references_are_inconclusive() {
    let mut fragment = system();
    fragment["version"] = json!("2");
    fragment["content"] = json!("fragment");
    let v = validator(FhirVersion::R5, &[system(), fragment]);
    for version in [None, Some("2"), Some("3")] {
        let mut c = json!({"system":SYSTEM,"code":"unknown"});
        if let Some(pin) = version {
            c["version"] = json!(pin);
        }
        assert!(issues(&v, observation(c)).await.is_empty());
    }
    assert_eq!(
        issues(
            &v,
            observation(json!({"system":SYSTEM,"version":"1","code":"unknown"}))
        )
        .await,
        ["Observation.code.coding[0].code"]
    );
}
fn explicit_set() -> Value {
    json!({"resourceType":"ValueSet","url":SCOPE,"version":"2","compose":{"include":[{"system":SYSTEM,"concept":[{"code":"A"}]}]}})
}
fn mapping() -> Value {
    json!({"resourceType":"ConceptMap","status":"draft","sourceScopeCanonical":format!("{SCOPE}|2"),"targetScopeCanonical":format!("{SCOPE}|2"),
 "group":[{"source":format!("{SYSTEM}|1"),"target":format!("{SYSTEM}|1"),"element":[{"code":"parent","target":[{"code":"parent","relationship":"equivalent"}]}]}]})
}
#[tokio::test]
async fn source_and_target_scopes_resolve_independently() {
    let v = validator(FhirVersion::R5, &[system(), explicit_set()]);
    let mut map = mapping();
    assert_eq!(
        issues(&v, map.clone()).await,
        [
            "ConceptMap.group[0].element[0].code",
            "ConceptMap.group[0].element[0].target[0].code"
        ]
    );
    map["sourceScopeCanonical"] = json!(format!("{SCOPE}|3"));
    assert_eq!(
        issues(&v, map.clone()).await,
        ["ConceptMap.group[0].element[0].target[0].code"]
    );
    map["group"][0]["element"][0]["target"][0]["code"] = json!("A");
    assert!(issues(&v, map).await.is_empty());
}
#[tokio::test]
async fn filters_and_other_unresolved_inclusions_are_not_closed_lists() {
    let mut vs = explicit_set();
    vs["compose"]["include"].as_array_mut().unwrap().push(
        json!({"system":SYSTEM,"filter":[{"property":"concept","op":"is-a","value":"parent"}]}),
    );
    let v = validator(FhirVersion::R5, &[system(), vs]);
    assert!(issues(&v, mapping()).await.is_empty());
}
#[tokio::test]
async fn insensitive_codes_work_for_membership_and_explicit_scopes() {
    let mut cs = system();
    cs["caseSensitive"] = json!(false);
    let v = validator(FhirVersion::R5, &[cs, explicit_set()]);
    assert!(
        issues(&v, observation(json!({"system":SYSTEM,"code":"a"})))
            .await
            .is_empty()
    );
    let mut map = mapping();
    let e = &mut map["group"][0]["element"][0];
    e["code"] = json!("a");
    e["target"][0]["code"] = json!("a");
    assert!(issues(&v, map).await.is_empty());
}

fn filters(value: &str) -> Value {
    json!({"resourceType":"ValueSet","status":"draft","compose":{
      "include":[{"system":"https://example.org/parent","filter":[{"property":"kind","op":"=","value":value}]}],
      "exclude":[{"system":"https://example.org/parent","filter":[{"property":"kind","op":"=","value":value}]}]
    }})
}

fn parent() -> Value {
    json!({"resourceType":"CodeSystem","url":"https://example.org/parent","content":"fragment",
        "property":[{"code":"kind","type":"Coding"},{"code":"label","type":"string"}]})
}

#[tokio::test]
async fn coding_filter_checks_syntax_membership_and_version_on_both_sides() {
    let v = validator(FhirVersion::R4, &[parent(), system()]);
    for bad in [
        "A",
        "https://example.org/cs#",
        "https://example.org/cs|#A",
        "https://example.org/cs|1#a",
        "https://example.org/cs#absent",
        "https://example.org/cs|absent",
        "https://example.org/cs|1|A",
    ] {
        assert_eq!(
            issues(&v, filters(bad)).await,
            [
                "ValueSet.compose.include[0].filter[0].value",
                "ValueSet.compose.exclude[0].filter[0].value"
            ],
            "{bad}"
        );
    }
    for good in [
        "https://example.org/cs#A",
        "https://example.org/cs|A",
        "https://example.org/cs|1#parent",
        "https://example.org/cs|2#unknown",
        "urn:oid:1.2.3#two words",
    ] {
        assert!(issues(&v, filters(good)).await.is_empty(), "{good}");
    }
}

#[tokio::test]
async fn coding_filter_needs_a_matching_property_and_literal_equality() {
    let v = validator(FhirVersion::R4, &[parent(), system()]);
    let mut vs = filters("true");
    vs["compose"]["include"][0]["filter"][0]["op"] = json!("exists");
    vs["compose"]["exclude"][0]["filter"][0]["property"] = json!("label");
    assert!(issues(&v, vs).await.is_empty());
    let mut vs = filters("unqualified");
    vs["compose"]["include"][0]["version"] = json!("unknown");
    vs["compose"]["exclude"][0]["system"] = json!("https://example.org/missing");
    assert!(issues(&v, vs).await.is_empty());
}

fn bound(vs: Value, kind: &str) -> FhirValidator {
    let schema = serde_json::from_value(json!({
       "url":"https://example.org/StructureDefinition/Choice","name":"Choice","type":"Choice",
       "class":"resource","kind":"resource","elements":{"state":{"type":kind,
       "binding":{"strength":"required","valueSet":format!("{SCOPE}|2")}}}
    }))
    .unwrap();
    let mut local = LocalTerminology::default();
    local.register(&vs);
    local.register(&system());
    let mut schemas = get_schemas(FhirVersion::R4).clone();
    schemas.insert("Choice".into(), schema);
    FhirValidator::from_schemas(schemas, None).with_local_terminology(Arc::new(local))
}
#[tokio::test]
async fn explicit_required_binding_works_without_fhirpath_or_network() {
    let v = bound(explicit_set(), "code");
    let result = v
        .validate(
            &json!({"resourceType":"Choice","state":"parent"}),
            vec!["Choice".into()],
        )
        .await;
    assert_eq!(result.errors.len(), 1);
    assert_eq!(result.errors[0].expected, Some(json!(format!("{SCOPE}|2"))));
    assert!(
        v.validate(
            &json!({"resourceType":"Choice","state":"A"}),
            vec!["Choice".into()]
        )
        .await
        .valid
    );
    let mut vs = explicit_set();
    vs["compose"]["include"][0]["filter"] = json!([{"property":"x","op":"=","value":"1"}]);
    assert!(
        bound(vs, "code")
            .validate(
                &json!({"resourceType":"Choice","state":"parent"}),
                vec!["Choice".into()]
            )
            .await
            .valid
    );
}

#[tokio::test]
async fn registered_service_stays_authoritative_for_required_bindings() {
    let mut service = octofhir_fhirschema::InMemoryTerminologyService::new();
    service.add_code(&format!("{SCOPE}|2"), "parent", None, None);
    let v = bound(explicit_set(), "code").with_terminology_service(Arc::new(service));
    for (state, valid) in [("parent", true), ("A", false)] {
        let report = v
            .validate(
                &json!({"resourceType":"Choice","state":state}),
                vec!["Choice".into()],
            )
            .await;
        assert_eq!(report.valid, valid, "{report:?}");
    }
}

#[tokio::test]
async fn one_matching_coding_satisfies_a_local_required_binding() {
    let v = bound(explicit_set(), "CodeableConcept");
    for (system, valid) in [(SYSTEM, true), ("https://example.org/unrelated", false)] {
        let report = v
            .validate(
                &json!({"resourceType":"Choice","state":{"coding":[
                    {"system":SYSTEM,"code":"parent"},{"system":system,"code":"A"}
                ]}}),
                vec!["Choice".into()],
            )
            .await;
        assert_eq!(report.valid, valid, "{report:?}");
    }
}

#[tokio::test]
async fn local_bindings_do_not_treat_quantities_as_codings() {
    let v = bound(explicit_set(), "Quantity");
    let result = v
        .validate(
            &json!({"resourceType":"Choice","state":{"value":2,"system":SYSTEM,"code":"parent"}}),
            vec!["Choice".into()],
        )
        .await;
    assert!(result.valid, "{result:?}");
}

#[tokio::test]
async fn whole_system_binding_honors_activity_and_version() {
    let mut cs = system();
    cs["caseSensitive"] = json!(false);
    cs["concept"][0]["concept"] = json!([
        {"code":"A","property":[{"code":"inactive","valueBoolean":true}]},
        {"code":"B","property":[{"code":"status","valueCode":"retired"}]},
        {"code":"C","property":[{"code":"inactive","valueBoolean":false}]}
    ]);
    for (flag, version, code, valid) in [
        (Some(false), "1", "a", false),
        (Some(false), "1", "B", false),
        (Some(false), "1", "C", true),
        (Some(true), "1", "A", true),
        (None, "1", "A", true),
        (Some(false), "2", "B", true),
        (Some(true), "1", "unknown", false),
    ] {
        let mut vs = explicit_set();
        vs["compose"] = json!({"include":[{"system":SYSTEM,"version":version}]});
        if let Some(flag) = flag {
            vs["compose"]["inactive"] = json!(flag);
        }
        let mut terms = LocalTerminology::default();
        terms.register(&vs);
        terms.register(&cs);
        let v = bound(vs, "code").with_local_terminology(Arc::new(terms));
        let report = v
            .validate(
                &json!({"resourceType":"Choice","state":code}),
                vec!["Choice".into()],
            )
            .await;
        assert_eq!(report.valid, valid, "{flag:?} {version} {code}: {report:?}");
    }
}

#[tokio::test]
async fn concept_map_activity_checks_require_a_resolved_release() {
    let mut first = system();
    first["concept"][0]["property"] = json!([{"code":"inactive","valueBoolean":true}]);
    let mut second = system();
    second["version"] = json!("2");
    for include in [
        json!({"system":SYSTEM}),
        json!({"system":SYSTEM,"concept":[{"code":"parent"}]}),
    ] {
        let mut vs = explicit_set();
        vs["compose"] = json!({"inactive":false,"include":[include]});
        let v = validator(FhirVersion::R5, &[first.clone(), second.clone(), vs]);
        let mut map = mapping();
        map["group"][0]["target"] = json!(format!("{SYSTEM}|2"));
        assert_eq!(
            issues(&v, map.clone()).await,
            ["ConceptMap.group[0].element[0].code"]
        );
        map["group"][0]["source"] = json!(SYSTEM);
        assert!(issues(&v, map).await.is_empty());
    }
}

#[tokio::test]
async fn standard_boolean_filters_work_without_a_terminology_index() {
    for version in [
        FhirVersion::R4,
        FhirVersion::R4B,
        FhirVersion::R5,
        FhirVersion::R6,
    ] {
        let v = FhirValidator::from_embedded(version, None);
        for value in ["1", "False", "0", "true", "false"] {
            let mut vs = filters(value);
            vs["compose"]["include"][0]["filter"][0]["property"] = json!("notSelectable");
            vs["compose"]["exclude"][0]["filter"][0]["op"] = json!("exists");
            let errors = issues(&v, vs).await;
            if matches!(value, "true" | "false") {
                assert!(errors.is_empty(), "{errors:?}");
            } else {
                assert_eq!(
                    errors,
                    [
                        "ValueSet.compose.include[0].filter[0].value",
                        "ValueSet.compose.exclude[0].filter[0].value"
                    ]
                );
            }
        }
    }
}

#[tokio::test]
async fn local_boolean_filters_respect_versions_and_other_operators() {
    let mut first = parent();
    first["version"] = json!("1");
    first["property"] =
        json!([{"code":"kind","type":"boolean"},{"code":"inactive","type":"string"}]);
    let mut second = first.clone();
    second["version"] = json!("2");
    second["property"][0]["type"] = json!("string");
    let v = validator(FhirVersion::R4, &[first, second]);
    let mut vs = filters("1");
    assert!(issues(&v, vs.clone()).await.is_empty());
    vs["compose"]["include"][0]["version"] = json!("1");
    vs["compose"]["exclude"][0]["version"] = json!("2");
    assert_eq!(
        issues(&v, vs.clone()).await,
        ["ValueSet.compose.include[0].filter[0].value"]
    );
    vs["compose"]["include"][0]["filter"][0]["op"] = json!("regex");
    assert!(issues(&v, vs.clone()).await.is_empty());
    vs["compose"]["include"][0]["filter"][0] = json!({"property":"inactive","op":"=","value":"1"});
    assert!(issues(&v, vs).await.is_empty());
}

#[tokio::test]
async fn core_codings_are_opt_in_release_scoped_and_respect_local_overrides() {
    const ITEM: &str = "http://hl7.org/fhir/item-type";
    let bad = observation(json!({"system":ITEM,"code":"invalid-code"}));
    let default = FhirValidator::from_embedded(FhirVersion::R4, None);
    assert!(issues(&default, bad.clone()).await.is_empty());
    for version in [
        FhirVersion::R4,
        FhirVersion::R4B,
        FhirVersion::R5,
        FhirVersion::R6,
    ] {
        let v = FhirValidator::from_embedded(version, None).with_core_codings(version, false);
        assert_eq!(
            issues(&v, bad.clone()).await,
            ["Observation.code.coding[0].code"]
        );
        for coding in [
            json!({"system":ITEM,"code":"string","display":"Local name"}),
            json!({"system":ITEM,"code":"invalid-code","version":"unknown"}),
            json!({"system":"https://example.org/not-installed","code":"x"}),
        ] {
            assert!(issues(&v, observation(coding)).await.is_empty());
        }
    }
    let mut local = system();
    local["url"] = json!(ITEM);
    let v = validator(FhirVersion::R4, &[local]).with_core_codings(FhirVersion::R4, true);
    assert!(
        issues(&v, observation(json!({"system":ITEM,"code":"A"})))
            .await
            .is_empty()
    );
    assert_eq!(
        issues(&v, observation(json!({"system":ITEM,"code":"string"}))).await,
        ["Observation.code.coding[0].code"]
    );
}

#[tokio::test]
async fn strict_core_displays_match_designations_and_preserve_issue_paths() {
    let v = FhirValidator::from_embedded(FhirVersion::R4, None)
        .with_core_codings(FhirVersion::R4, true);
    let coding = json!({"system":"http://hl7.org/fhir/item-type","code":"string","version":"4.0.1","display":"Australia"});
    assert_eq!(
        issues(&v, observation(coding)).await,
        ["Observation.code.coding[0].display"]
    );
    for display in ["intact", "Intact"] {
        let coding = json!({"system":"http://hl7.org/fhir/animal-genderstatus","code":"intact","display":display});
        assert!(issues(&v, observation(coding)).await.is_empty());
    }
}

fn immunization(status: &str) -> Value {
    json!({"resourceType":"Immunization","status":status,"patient":{"reference":"Patient/1"},
        "vaccineCode":{"text":"Vaccine"},"occurrenceDateTime":"2025-05-01"})
}

#[tokio::test]
async fn core_primitive_bindings_apply_in_bundles_and_restrict_system_membership() {
    let v = FhirValidator::from_embedded(FhirVersion::R4, None)
        .with_core_codings(FhirVersion::R4, false);
    let bundle = json!({"resourceType":"Bundle","type":"collection","entry":[
        {"resource":immunization("completed")},{"resource":immunization("Completed")},
        {"resource":immunization("in-progress")},{"resource":immunization("not-done")}]});
    // in-progress belongs to event-status but is not an immunization status.
    assert_eq!(
        issues(&v, bundle).await,
        [
            "Bundle.entry[1].resource.status",
            "Bundle.entry[2].resource.status"
        ]
    );
}

#[tokio::test]
async fn local_valueset_takes_priority_over_core_enumeration() {
    let set = json!({"resourceType":"ValueSet","url":"http://hl7.org/fhir/ValueSet/immunization-status",
        "version":"4.0.1","compose":{"include":[{"system":"http://hl7.org/fhir/event-status","concept":[{"code":"in-progress"}]}]}});
    let v = validator(FhirVersion::R4, &[set]).with_core_codings(FhirVersion::R4, true);
    assert!(issues(&v, immunization("in-progress")).await.is_empty());
    let report = v
        .validate(&immunization("completed"), vec!["Immunization".into()])
        .await;
    assert_eq!(report.errors.len(), 1);
    assert_eq!(report.errors[0].error_type, "FS1012");
    assert_eq!(
        report.errors[0].path,
        [json!("Immunization"), json!("status")]
    );
}
