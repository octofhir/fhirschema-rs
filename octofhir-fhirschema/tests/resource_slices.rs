//! Resource restrictions on a polymorphic slot use resourceType. They never
//! create properties such as "resourcePatient".
use octofhir_fhirschema::{FhirSchema, FhirValidator, FhirVersion, get_schemas, translate};
use serde_json::{Value, json};

fn profile(name: &str, kind: &str, elements: Value) -> FhirSchema {
    translate(serde_json::from_value(json!({
        "resourceType":"StructureDefinition","status":"active","name":name,"version":"1",
        "kind":"resource","type":kind,"abstract":false,"derivation":"constraint",
        "url":format!("https://example.org/{name}"),"baseDefinition":format!("http://hl7.org/fhir/StructureDefinition/{kind}"),
        "differential":{"element":elements}
    })).unwrap(),None).unwrap()
}

fn validator(discriminator: &str, patient_types: Value) -> FhirValidator {
    let slice = profile(
        "People",
        "Bundle",
        json!([
            {"path":"Bundle.entry","id":"Bundle.entry","slicing":{"rules":"closed","discriminator":[{"type":discriminator,"path":"resource"}]}},
            {"id":"Bundle.entry:patient","path":"Bundle.entry","sliceName":"patient","min":1,"max":"1"},
            {"id":"Bundle.entry:patient.resource","path":"Bundle.entry.resource","type":patient_types},
            {"id":"Bundle.entry:staff","path":"Bundle.entry","sliceName":"staff","min":1,"max":"2"},
            {"id":"Bundle.entry:staff.resource","path":"Bundle.entry.resource","type":[{"code":"Practitioner"},{"code":"PractitionerRole"}]}
        ]),
    );
    let mut map = get_schemas(FhirVersion::R4).clone();
    for p in [
        slice,
        profile(
            "Active",
            "Patient",
            json!([{"path":"Patient.active","min":1,"fixedBoolean":true}]),
        ),
        profile(
            "Inactive",
            "Patient",
            json!([{"path":"Patient.active","min":1,"fixedBoolean":false}]),
        ),
    ] {
        map.insert(p.url.clone(), p);
    }
    FhirValidator::from_schemas(map, None)
}

async fn check(v: &FhirValidator, resources: &[Value]) -> Vec<String> {
    let entries: Vec<_> = resources
        .iter()
        .enumerate()
        .map(|(i, r)| json!({"resource":r,"fullUrl":format!("https://example.org/records/{i}")}))
        .collect();
    let bundle = json!({"resourceType":"Bundle","type":"collection","entry":entries});
    v.validate(&bundle, vec!["https://example.org/People".into()])
        .await
        .errors
        .into_iter()
        .filter_map(|e| e.message)
        .collect()
}
fn role() -> Value {
    json!({"resourceType":"PractitionerRole","active":true})
}
fn patient() -> Value {
    json!({"resourceType":"Patient","active":true})
}

#[tokio::test]
async fn type_discriminator_accepts_alternatives_and_counts_a_slice_once() {
    let v = validator("type", json!([{"code":"Patient"}]));
    let practitioner = json!({"resourceType":"Practitioner","active":true});
    let errors = check(&v, &[patient(), practitioner.clone(), role()]).await;
    assert!(errors.is_empty(), "{errors:?}");
    let errors = check(&v, &[patient(), role(), practitioner, role()]).await;
    assert!(
        errors
            .iter()
            .any(|s| s.contains("staff") && s.contains("maximum")),
        "{errors:?}"
    );
    let errors = check(
        &v,
        &[
            patient(),
            json!({"resourceType":"Organization","active":true}),
        ],
    )
    .await;
    assert!(
        errors.iter().any(|s| s.contains("closed slicing")),
        "{errors:?}"
    );
    assert!(
        errors
            .iter()
            .any(|s| s.contains("staff") && s.contains("minimum")),
        "{errors:?}"
    );
}

#[tokio::test]
async fn profile_discriminator_checks_actual_fields_without_trusting_meta_profile() {
    let v = validator(
        "profile",
        json!([{"code":"Patient","profile":["https://example.org/Active|1"]}]),
    );
    let errors = check(&v, &[patient(), role()]).await;
    assert!(errors.is_empty(), "{errors:?}");
    for wrong in [
        json!({"resourceType":"Patient","id":"p"}),
        json!({"resourceType":"Patient","active":false,"meta":{"profile":["https://example.org/Active"]}}),
    ] {
        let errors = check(&v, &[wrong, role()]).await;
        assert!(
            errors
                .iter()
                .any(|s| s.contains("patient") && s.contains("minimum")),
            "{errors:?}"
        );
    }
}

#[tokio::test]
async fn any_available_alternative_suffices_but_a_different_version_does_not() {
    for profile in [
        "https://example.org/Missing",
        "https://example.org/Active|2",
        "https://example.org/Inactive",
    ] {
        let v = validator("profile", json!([{"code":"Patient","profile":[profile]}]));
        let errors = check(&v, &[patient(), role()]).await;
        assert!(!errors.is_empty(), "accepted {profile}");
    }
    let v = validator(
        "profile",
        json!([{"code":"Patient","profile":["https://example.org/Inactive","https://example.org/Active"]}]),
    );
    let errors = check(&v, &[patient(), role()]).await;
    assert!(errors.is_empty(), "{errors:?}");
}

#[tokio::test]
async fn resource_with_a_patient_profile_cannot_match_a_different_resource_type() {
    let v = validator(
        "profile",
        json!([{"code":"Resource","profile":["https://example.org/Active"]}]),
    );
    let errors = check(
        &v,
        &[json!({"resourceType":"Organization","active":true}), role()],
    )
    .await;
    assert!(
        errors
            .iter()
            .any(|msg| msg.contains("patient") && msg.contains("minimum")),
        "{errors:?}"
    );
    let errors = check(&v, &[patient(), role()]).await;
    assert!(errors.is_empty(), "{errors:?}");
}

#[tokio::test]
async fn direct_contained_slices_and_non_sliced_parameters_keep_the_original_property() {
    let contained = profile(
        "Owner",
        "Patient",
        json!([
          {"path":"Patient.contained","id":"Patient.contained","slicing":{"discriminator":[{"type":"type","path":"$this"}],"rules":"closed"}},
          {"path":"Patient.contained","id":"Patient.contained:owner","sliceName":"owner","type":[{"code":"Organization"}],"min":1,"max":"1"}
        ]),
    );
    let params = profile(
        "Args",
        "Parameters",
        json!([
          {"path":"Parameters.parameter.resource","type":[{"code":"Patient"},{"code":"Organization"}]}
        ]),
    );
    let mut map = get_schemas(FhirVersion::R4).clone();
    for p in [contained, params] {
        map.insert(p.url.clone(), p);
    }
    let v = FhirValidator::from_schemas(map, None);
    for kind in ["Patient", "Organization", "Practitioner"] {
        let child = json!({"resourceType":kind,"id":"a"});
        let owner = json!({"resourceType":"Patient","contained":[child],"managingOrganization":{"reference":"#a"}});
        let res = v
            .validate(&owner, vec!["https://example.org/Owner".into()])
            .await;
        assert_eq!(res.valid, kind == "Organization", "{kind} {:?}", res.errors);
        let args = json!({"resourceType":"Parameters","parameter":[{"name":"x","resource":child}]});
        let res = v
            .validate(&args, vec!["https://example.org/Args".into()])
            .await;
        assert_eq!(res.valid, kind != "Practitioner", "{kind} {:?}", res.errors);
    }
}

#[tokio::test]
async fn a_local_reference_must_conform_to_the_sliced_resources_declared_target() {
    let owner = profile(
        "Owner",
        "Patient",
        json!([
            {"path":"Patient.managingOrganization","type":[{"code":"Reference","targetProfile":["https://example.org/ActiveOrganization"]}]}
        ]),
    );
    let organization = profile(
        "ActiveOrganization",
        "Organization",
        json!([{"path":"Organization.active","min":1,"fixedBoolean":true}]),
    );
    let bundle = profile(
        "Directory",
        "Bundle",
        json!([
            {"id":"Bundle.entry","path":"Bundle.entry","slicing":{"rules":"open","discriminator":[{"type":"profile","path":"resource"}]}},
            {"id":"Bundle.entry:owner","path":"Bundle.entry","sliceName":"owner","min":1,"max":"1"},
            {"id":"Bundle.entry:owner.resource","path":"Bundle.entry.resource","type":[{"code":"Patient","profile":["https://example.org/Owner"]}]}
        ]),
    );
    let mut map = get_schemas(FhirVersion::R4).clone();
    for p in [owner, organization, bundle] {
        map.insert(p.url.clone(), p);
    }
    let v = FhirValidator::from_schemas(map, None);
    let mut doc = json!({"resourceType":"Bundle","type":"collection","entry":[
        {"fullUrl":"https://a.example/Patient/p","resource":{"resourceType":"Patient","id":"p","managingOrganization":{"reference":"Organization/o/_history/2"}}},
        {"fullUrl":"https://a.example/Organization/o","resource":{"resourceType":"Organization","id":"o","meta":{"versionId":"2"},"active":false}},
        {"fullUrl":"https://a.example/Organization/o","resource":{"resourceType":"Organization","id":"o","meta":{"versionId":"1"},"active":true}},
        {"fullUrl":"https://b.example/Organization/o","resource":{"resourceType":"Organization","id":"o","meta":{"versionId":"2"},"active":true}}
    ]});
    for (reference, valid) in [
        ("Organization/o/_history/2", false),
        ("Organization/o/_history/1", true),
        ("https://b.example/Organization/o", true),
    ] {
        doc["entry"][0]["resource"]["managingOrganization"]["reference"] = json!(reference);
        let result = v
            .validate(&doc, vec!["https://example.org/Directory".into()])
            .await;
        assert_eq!(result.valid, valid, "{reference} {:?}", result.errors);
    }
}

#[tokio::test]
async fn type_slice_checks_resolved_targets_after_selecting_the_entry() {
    let bundle = profile(
        "Directory",
        "Bundle",
        json!([
            {"id":"Bundle.entry","path":"Bundle.entry","slicing":{"rules":"open","discriminator":[{"type":"type","path":"resource"}]}},
            {"id":"Bundle.entry:owner","path":"Bundle.entry","sliceName":"owner","min":1},
            {"id":"Bundle.entry:owner.resource","path":"Bundle.entry.resource","type":[{"code":"Patient","profile":["https://example.org/Owner"]}]}
        ]),
    );
    let organization = profile(
        "Active",
        "Organization",
        json!([
            {"path":"Organization.active","min":1,"fixedBoolean":true}
        ]),
    );
    for bundled in [true, false] {
        for alternatives in [
            vec!["https://example.org/Missing"],
            vec!["https://example.org/Missing", "https://example.org/Active"],
        ] {
            let owner = profile(
                "Owner",
                "Patient",
                json!([
                    {"path":"Patient.managingOrganization","type":[{"code":"Reference","targetProfile":alternatives,"aggregation":if bundled {vec!["bundled"]}else{vec!["bundled","referenced"]}}]}
                ]),
            );
            let mut schemas = get_schemas(FhirVersion::R4).clone();
            for p in [&bundle, &owner, &organization] {
                schemas.insert(p.url.clone(), p.clone());
            }
            let v = FhirValidator::from_schemas(schemas, None);
            for (reference, active, valid) in [
                ("Organization/o", false, false),
                ("Organization/o", true, alternatives.len() == 2),
                ("Organization/external", false, !bundled),
            ] {
                let doc = json!({"resourceType":"Bundle","type":"collection","entry":[
                    {"fullUrl":"https://example.org/Patient/p","resource":{"resourceType":"Patient","id":"p","managingOrganization":{"reference":reference}}},
                    {"fullUrl":"https://example.org/Organization/o","resource":{"resourceType":"Organization","id":"o","active":active}}
                ]});
                let result = v.validate(&doc, vec![bundle.url.clone()]).await;
                assert_eq!(
                    result.valid, valid,
                    "{reference} {active} {alternatives:?} {:?}",
                    result.errors
                );
            }
        }
    }
}

fn result_validator(duplicate: bool) -> FhirValidator {
    let mut schemas = get_schemas(FhirVersion::R4).clone();
    for p in [
        profile(
            "Report",
            "DiagnosticReport",
            json!([
                {"id":"DiagnosticReport.result","path":"DiagnosticReport.result","slicing":{"rules":"closed","discriminator":[{"type":"profile","path":"resolve()"}]}},
                {"id":"DiagnosticReport.result:first","sliceName":"first","path":"DiagnosticReport.result","min":1,"max":"1","type":[{"code":"Reference","targetProfile":["https://example.org/First|1"]}]},
                {"id":"DiagnosticReport.result:second","sliceName":"second","path":"DiagnosticReport.result","type":[{"code":"Reference","targetProfile":["https://example.org/Second"]}]}
            ]),
        ),
        profile(
            "First",
            "Observation",
            json!([{"path":"Observation.status","fixedCode":"final"}]),
        ),
        profile(
            "Second",
            "Observation",
            json!([{"path":"Observation.status","fixedCode":if duplicate{"final"}else{"preliminary"}}]),
        ),
    ] {
        schemas.insert(p.url.clone(), p);
    }
    let resources=[("a","final"),("b","preliminary"),("other","cancelled")].map(|(id,status)|{
        (format!("Observation/{id}"),std::sync::Arc::new(json!({"resourceType":"Observation","id":id,"status":status,"code":{"text":"X"},"meta":{"profile":["https://example.org/Second"]}})))
    });
    FhirValidator::from_schemas(schemas, None).with_slice_targets(resources.into())
}

async fn result_errors(v: &FhirValidator, ids: &[&str]) -> Vec<String> {
    let refs: Vec<_> = ids
        .iter()
        .map(|id| json!({"reference":format!("Observation/{id}")}))
        .collect();
    let report = json!({"resourceType":"DiagnosticReport","status":"final","code":{"text":"X"},"result":refs});
    v.validate(&report, vec!["https://example.org/Report".into()])
        .await
        .errors
        .into_iter()
        .map(|e| format!("{} {:?}", e.error_type, e.message))
        .collect()
}

#[tokio::test]
async fn resolve_profile_uses_target_structure_and_preserves_cardinalities() {
    let v = result_validator(false);
    let errors = result_errors(&v, &["a", "b"]).await;
    assert!(errors.is_empty(), "{errors:?}");
    for ids in [vec!["b"], vec!["a", "a"]] {
        let errors = result_errors(&v, &ids).await;
        assert!(errors.iter().any(|e| e.starts_with("FS1009")), "{errors:?}");
    }
    let errors = result_errors(&v, &["other"]).await;
    assert!(errors.iter().any(|e| e.starts_with("FS1007")), "{errors:?}");
    let errors = result_errors(&v, &["external"]).await;
    assert!(errors.is_empty(), "{errors:?}");
}
#[tokio::test]
async fn real_overlap_after_resolve_is_still_an_error() {
    let errors = result_errors(&result_validator(true), &["a"]).await;
    assert!(errors.iter().any(|e| e.starts_with("FS1008")), "{errors:?}");
}
