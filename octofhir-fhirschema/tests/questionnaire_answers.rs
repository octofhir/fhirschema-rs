//! Questionnaire constraints through the public in-memory validator.

use octofhir_fhirschema::validation::{
    QrStrictness, questionnaire::validate_questionnaire_response,
};
use serde_json::{Value, json};

fn errors(q: Value, qr: Value) -> Vec<String> {
    let mut errors = vec![];
    validate_questionnaire_response(&qr, &q, QrStrictness::java_like(), &mut errors);
    errors
        .into_iter()
        .map(|e| {
            assert_eq!(e.error_type, "FS1016");
            assert!(e.value.is_none());
            let path = e
                .path
                .iter()
                .map(|p| p.as_str().unwrap())
                .collect::<Vec<_>>()
                .join(".");
            format!("{} {}", path, e.message.unwrap())
        })
        .collect()
}

fn check(mut q: Value, answers: Value) -> Vec<String> {
    q["linkId"] = json!("a");
    errors(
        json!({"item":[q]}),
        json!({"item":[{"linkId":"a","answer":answers}]}),
    )
}

#[test]
fn child_requirements_belong_to_their_own_group_or_answer() {
    let child = json!({"type":"integer","linkId":"id","required":true});
    let mut form = json!({"item":[{"linkId":"g","type":"group","repeats":true,"item":[child]}]});
    assert!(errors(form.clone(), json!({})).is_empty());
    let answered = json!({"linkId":"id","answer":[{"valueInteger":0}]});
    let result = errors(
        form.clone(),
        json!({"item":[
            {"linkId":"g","item":[answered]}, {"linkId":"g","item":[{"linkId":"id"}]}
        ]}),
    );
    assert_eq!(result.len(), 1);
    assert!(result[0].contains("item[1].item[0]"));
    form["item"][0]["type"] = json!("boolean");
    let result = errors(
        form,
        json!({"item":[{"linkId":"g","answer":[
            {"valueBoolean":true,"item":[answered]}, {"valueBoolean":false}
        ]}]}),
    );
    assert_eq!(result.len(), 1);
    assert!(result[0].contains("answer[1].item"));
}

#[test]
fn group_display_and_abstract_question_cannot_be_answered() {
    for ty in ["group", "display", "question"] {
        assert_eq!(
            check(json!({"type":ty}), json!([{"valueString":"x"}])).len(),
            1
        );
    }
}

#[test]
fn limits_use_unicode_characters_full_patterns_and_do_not_echo_values() {
    let q = json!({"type":"string","maxLength":2,"extension":[
        {"url":"http://hl7.org/fhir/StructureDefinition/minLength","valueInteger":2},
        {"url":"http://hl7.org/fhir/StructureDefinition/regex","valueString":"é."}
    ]});
    assert!(check(q.clone(), json!([{"valueString":"é🌍"}])).is_empty());
    let violations = check(q.clone(), json!([{"valueString":"é🌍secret"}]));
    assert_eq!(violations.len(), 2);
    assert!(violations.iter().all(|e| !e.contains("secret")));
    assert_eq!(check(q, json!([{"valueString":"é"}])).len(), 2);
}

#[test]
fn inclusive_range_checks_preserve_precision_and_offset() {
    let q = json!({"type":"dateTime","repeats":true,"extension":[
        {"url":"http://hl7.org/fhir/StructureDefinition/minValue","valueDateTime":"2021"},
        {"url":"http://hl7.org/fhir/StructureDefinition/maxValue","valueDateTime":"2022-06-01T12:00:00Z"}
    ]});
    let violations = check(
        q,
        json!([
            {"valueDateTime":"2020"}, {"valueDateTime":"2021"}, {"valueDateTime":"2022-06"},
            {"valueDateTime":"2022-06-01T14:00:00+02:00"}, {"valueDateTime":"2022-06-01T14:00:01+02:00"}
        ]),
    );
    assert_eq!(violations.len(), 2);
    assert!(violations[0].contains("answer[0]"));
    assert!(violations[1].contains("answer[4]"));
    let q = json!({"type":"integer","repeats":true,"extension":[
        {"url":"http://hl7.org/fhir/StructureDefinition/minValue","valueInteger":0},
        {"url":"http://hl7.org/fhir/StructureDefinition/maxValue","valueInteger":2}
    ]});
    assert_eq!(
        check(
            q,
            json!([{"valueInteger":0},{"valueInteger":2},{"valueInteger":3}])
        )
        .len(),
        1
    );
}

#[test]
fn decimal_scale_applies_to_quantity_and_exponents() {
    for ty in ["decimal", "quantity"] {
        let q = json!({"type":ty,"repeats":true,"extension":[
            {"url":"http://hl7.org/fhir/StructureDefinition/maxDecimalPlaces","valueInteger":2}
        ]});
        let values = [-1.23, 0.0, 1e-7, -1.234].map(|n| {
            if ty == "decimal" {
                json!({"valueDecimal":n})
            } else {
                json!({"valueQuantity":{"value":n}})
            }
        });
        assert_eq!(check(q, json!(values)).len(), 2);
    }
}

#[test]
fn count_limits_apply_per_question_and_per_group() {
    let q = json!({"type":"integer","repeats":true,"extension":[
        {"url":"http://hl7.org/fhir/StructureDefinition/questionnaire-minOccurs","valueInteger":1},
        {"url":"http://hl7.org/fhir/StructureDefinition/questionnaire-maxOccurs","valueInteger":2}
    ]});
    assert_eq!(check(q.clone(), json!([])).len(), 1);
    assert!(check(q.clone(), json!([{"valueInteger":1}])).is_empty());
    assert_eq!(
        check(
            q.clone(),
            json!([{"valueInteger":1},{"valueInteger":2},{"valueInteger":3}])
        )
        .len(),
        1
    );
    let mut group = q;
    group["linkId"] = json!("g");
    group["type"] = json!("group");
    assert_eq!(
        errors(
            json!({"item":[group]}),
            json!({"item":[{"linkId":"g"},{"linkId":"g"},{"linkId":"g"}]})
        )
        .len(),
        1
    );
}

#[test]
fn exclusive_choices_and_free_text_are_independent() {
    let mut q = json!({"type":"choice","repeats":true,"answerOption":[
        {"valueCoding":{"code":"none"},"extension":[
            {"url":"http://hl7.org/fhir/StructureDefinition/questionnaire-optionExclusive","valueBoolean":true}
        ]},{"valueCoding":{"code":"a"}}
    ]});
    let none = json!({"valueCoding":{"code":"none","display":"None"}});
    assert!(check(q.clone(), json!([none])).is_empty());
    assert_eq!(
        check(q.clone(), json!([none,{"valueCoding":{"code":"a"}}])).len(),
        1
    );
    let other = json!([{"valueString":"other"}]);
    assert_eq!(check(q.clone(), other.clone()).len(), 1);
    q["answerConstraint"] = json!("optionsOrString");
    assert!(check(q.clone(), other).is_empty());
    q["answerConstraint"] = json!("optionsOrType");
    assert!(check(q, json!([{"valueCoding":{"code":"other"}}])).is_empty());
}

#[test]
fn only_closed_contained_sets_can_reject_an_unknown_code_offline() {
    let mut form = json!({"contained":[{"resourceType":"ValueSet","id":"s","compose":{
        "include":[{"system":"https://example.org","concept":[{"code":"a"}]}]}}],
        "item":[{"linkId":"x","type":"open-choice","answerValueSet":"#s"}]});
    let qr = json!({"item":[{"linkId":"x","answer":[{"valueCoding":{"system":"https://example.org","code":"b"}}]}]});
    assert_eq!(errors(form.clone(), qr.clone()).len(), 1);
    form["item"][0]["extension"] = json!([{"url":"http://hl7.org/fhir/5.0/StructureDefinition/extension-Questionnaire.item.answerConstraint","valueCode":"optionsOrType"}]);
    assert!(errors(form.clone(), qr.clone()).is_empty());
    form["item"][0].as_object_mut().unwrap().remove("extension");
    form["contained"][0]["compose"]["include"][0]["filter"] = json!([{}]);
    assert!(errors(form, qr).is_empty());
}

#[test]
fn reference_limits_check_typed_targets_without_fetching() {
    let q = json!({"type":"reference","repeats":true,"extension":[
        {"url":"http://hl7.org/fhir/StructureDefinition/questionnaire-referenceResource","valueCode":"Patient"}
    ]});
    let result = check(
        q,
        json!([
            {"valueReference":{"reference":"https://example.org/Patient/42/_history/1"}},
            {"valueReference":{"reference":"#contained"}},
            {"valueReference":{"reference":"Organization/1"}}
        ]),
    );
    assert_eq!(result.len(), 1);
    assert!(result[0].contains("answer[2]"));
}

#[cfg(feature = "ucum")]
#[test]
fn compare_coded_quantities_after_conversion_even_at_the_boundary() {
    let q = json!({"type":"quantity","repeats":true,"extension":[
        {"url":"http://hl7.org/fhir/uv/sdc/StructureDefinition/sdc-questionnaire-minQuantity",
         "valueQuantity":{"value":0.5,"system":"http://unitsofmeasure.org","code":"g"}}
    ]});
    let values = [(500,"mg"),(499,"mg"),(1,"g"),(500,"m")].map(|(n,c)|json!({
        "valueQuantity":{"value":n,"code":c,"unit":"display","system":"http://unitsofmeasure.org"}
    }));
    let result = check(q, json!(values));
    assert_eq!(result.len(), 2, "{result:?}");
    assert!(result[0].contains("answer[1]"));
    assert!(result[1].contains("answer[3]"));
}

#[test]
fn repeated_groups_resolve_siblings_in_the_current_repetition() {
    let form = json!({"item":[{"linkId":"group","type":"group","repeats":true,"item":[
        {"linkId":"flag","type":"boolean"},
        {"linkId":"why","type":"string","required":true,
         "enableWhen":[{"question":"flag","operator":"=","answerBoolean":true}]}
    ]}]});
    let mut response = json!({"item":[
        {"linkId":"group","item":[
            {"linkId":"flag","answer":[{"valueBoolean":true}]},
            {"linkId":"why","answer":[{"valueString":"yes"}]}
        ]},
        {"linkId":"group","item":[{"linkId":"flag","answer":[{"valueBoolean":false}]}]}
    ]});
    assert!(errors(form.clone(), response.clone()).is_empty());
    response["item"][1]["item"][0]["answer"][0]["valueBoolean"] = json!(true);
    let result = errors(form, response);
    assert_eq!(result.len(), 1);
    assert!(result[0].contains("item[1].item"));
}

#[tokio::test]
async fn r4_enable_behavior_correction_is_scoped_to_the_original_core_rule() {
    use octofhir_fhirschema::types::FhirSchema;
    use octofhir_fhirschema::validation::{InMemorySchemaProvider, SchemaCompiler};
    use std::{collections::HashMap, sync::Arc};
    let original = "enableWhen.count() > 2 implies enableBehavior.exists()";
    for (url, expression, expected) in [
        (
            "http://hl7.org/fhir/StructureDefinition/Questionnaire",
            original,
            "enableWhen.count() > 1 implies enableBehavior.exists()",
        ),
        (
            "http://hl7.org/fhir/StructureDefinition/Questionnaire",
            "custom",
            "custom",
        ),
        ("https://example.org/custom", original, original),
    ] {
        let schema: FhirSchema=serde_json::from_value(json!({
            "url":url,"name":"Questionnaire","kind":"resource","class":"resource","type":"Questionnaire","version":"4.0.1",
            "elements":{"item":{"type":"BackboneElement","constraint":{"que-12":{
                "expression":expression,"human":"enableBehavior","severity":"error"
            }}}}
        })).unwrap();
        let provider = InMemorySchemaProvider::from_map(HashMap::from([(
            "Questionnaire".into(),
            Arc::new(schema),
        )]));
        let compiled = SchemaCompiler::new(Arc::new(provider))
            .compile("Questionnaire")
            .await
            .unwrap();
        assert_eq!(
            compiled.elements["item"].constraints[0].expression,
            expected
        );
    }
}

#[test]
fn a_nested_condition_resolves_the_nearest_parent_repetition() {
    let form = json!({"item":[{"linkId":"g","type":"group","repeats":true,"item":[
        {"linkId":"flag","type":"boolean"},
        {"linkId":"inner","type":"group","item":[
            {"linkId":"why","type":"string","required":true,
             "enableWhen":[{"question":"flag","operator":"=","answerBoolean":true}]}
        ]}
    ]}]});
    let response = json!({"item":[
        {"linkId":"g","item":[
            {"linkId":"flag","answer":[{"valueBoolean":true}]},
            {"linkId":"inner","item":[{"linkId":"why","answer":[{"valueString":"yes"}]}]}
        ]},
        {"linkId":"g","item":[
            {"linkId":"flag","answer":[{"valueBoolean":false}]},
            {"linkId":"inner","item":[{"linkId":"why"}]}
        ]}
    ]});
    assert!(errors(form, response).is_empty());
}

#[test]
fn an_in_progress_form_can_be_incomplete_but_answer_types_still_apply() {
    let form = json!({"item":[{"linkId":"a","type":"string","required":true}]});
    let mut qr = json!({"status":"in-progress"});
    assert!(errors(form.clone(), qr.clone()).is_empty());
    qr["item"] = json!([{"linkId":"a","answer":[{"valueInteger":1}]}]);
    assert_eq!(errors(form, qr).len(), 1);
}

#[tokio::test]
async fn form_reference_checks_rest_types_only() {
    use octofhir_fhirschema::{FhirValidator, FhirVersion};
    let v = FhirValidator::from_embedded(FhirVersion::R4, None);
    for (reference, valid) in [
        ("https://example.org/Chicken/example", false),
        ("Patient/123/_history/4", true),
        ("urn:uuid:da627a0e-7f52-4080-92ea-6268e5bb18da", true),
    ] {
        let qr = json!({"resourceType":"QuestionnaireResponse","status":"completed","questionnaire":"#q",
        "contained":[{"resourceType":"Questionnaire","id":"q","status":"active","item":[{"linkId":"a","type":"reference"}]}],
        "item":[{"linkId":"a","answer":[{"valueReference":{"reference":reference}}]}]});
        let result = v.validate(&qr, vec!["QuestionnaireResponse".into()]).await;
        assert_eq!(result.valid, valid, "{reference}: {:?}", result.errors);
        if !valid {
            assert_eq!(result.errors[0].error_type, "FS1016");
        }
    }
}
