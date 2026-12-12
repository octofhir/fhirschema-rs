//! Exercise conversion, profile inheritance and validation without a FHIRPath engine.
use octofhir_fhirschema::{FhirSchema, FhirValidator, translate};
use serde_json::{Value, json};
use std::collections::HashMap;

fn schema(url: &str, elements: Value) -> FhirSchema {
    serde_json::from_value(json!({
        "url":url, "name":url, "kind":"resource", "class":"resource", "type":"Reading",
        "elements":elements
    }))
    .unwrap()
}

fn differential(elements: Value) -> FhirSchema {
    let sd = serde_json::from_value(json!({
        "resourceType":"StructureDefinition", "url":"https://example.org/ReadingProfile",
        "name":"ReadingProfile", "status":"active", "type":"Reading", "kind":"resource",
        "baseDefinition":"Reading", "derivation":"constraint",
        "differential":{"element":elements}
    }))
    .unwrap();
    translate(sd, None).unwrap()
}

async fn violations(base: FhirSchema, overlay: FhirSchema, mut resource: Value) -> Vec<String> {
    let name = overlay.url.clone();
    let validator = FhirValidator::from_schemas(
        HashMap::from([(base.url.clone(), base), (name.clone(), overlay)]),
        None,
    );
    resource["resourceType"] = json!("Reading");
    validator
        .validate(&resource, vec![name])
        .await
        .errors
        .iter()
        .map(|e| {
            assert_eq!(e.error_type, "FS1014", "unexpected diagnostic: {e:?}");
            assert!(e.value.is_none() && e.got.is_none());
            e.path
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(".")
        })
        .collect()
}

#[tokio::test]
async fn scalar_bounds_survive_conversion_and_serialization() {
    let profile = differential(json!([
        {"path":"Reading.when","minValueDate":"2020-02-29","maxValueDate":"2022-03"},
        {"path":"Reading.samples","minValueInteger":-2,"maxValueInteger":2},
        {"path":"Reading.notes","maxLength":2}
    ]));
    let packed = serde_json::to_value(&profile).unwrap();
    assert_eq!(
        packed["elements"]["when"]["minValue"],
        json!({"type":"date","value":"2020-02-29"})
    );
    assert_eq!(packed["elements"]["notes"]["maxLength"], 2);
    let base = schema(
        "Reading",
        json!({
            "when":{"type":"date"},"samples":{"type":"integer","array":true},"notes":{"type":"string"}
        }),
    );
    let valid = json!({"when":"2022-03-31","samples":[-2,0,2],"notes":"à🌍"});
    assert!(violations(base.clone(), profile, valid).await.is_empty());
    let roundtrip = serde_json::from_value(packed).unwrap();
    let result = violations(
        base,
        roundtrip,
        json!({
            "when":"2020-02-28","samples":[-3,0,3],"notes":"à🌍a"
        }),
    )
    .await;
    assert_eq!(result.len(), 4, "{result:?}");
    for name in ["samples[0]", "samples[2]", "when", "notes"] {
        assert!(result.iter().any(|p| p.ends_with(name)), "{result:?}");
    }
}

#[tokio::test]
async fn upper_limit_preserves_inherited_lower_limit_and_date_precision() {
    let base = schema(
        "Reading",
        json!({
            "at":{"type":"instant","minValue":{"type":"instant","value":"2026-01-01T12:00:00Z"}}
        }),
    );
    let overlay =
        differential(json!([{"path":"Reading.at","maxValueInstant":"2026-01-01T12:00:01Z"}]));
    for (at, count) in [
        ("2026-01-01T13:59:59+02:00", 1),
        ("2026-01-01T14:00:00+02:00", 0),
        ("2026-01-01T12:00:01.0Z", 0),
        ("2026-01-01T12:00:01.1Z", 1),
    ] {
        assert_eq!(
            violations(base.clone(), overlay.clone(), json!({"at":at}))
                .await
                .len(),
            count,
            "{at}"
        );
    }
}

#[tokio::test]
async fn integer64_checks_use_integer_precision_above_two_to_the_53() {
    let base = schema("Reading", json!({"counter":{"type":"integer64"}}));
    let overlay =
        differential(json!([{"path":"Reading.counter","minValueInteger64":"9007199254740993"}]));
    for (n, count) in [("9007199254740992", 1), ("9007199254740993", 0)] {
        assert_eq!(
            violations(base.clone(), overlay.clone(), json!({"counter":n}))
                .await
                .len(),
            count
        );
    }
}

#[tokio::test]
async fn values_on_typed_choices_use_their_own_bound() {
    let base = schema(
        "Reading",
        json!({"value":{"choices":["valueTime","valueString"]},
        "valueTime":{"type":"time","choiceOf":"value"},
        "valueString":{"type":"string","choiceOf":"value"}}),
    );
    let overlay = differential(json!([{"path":"Reading.value[x]","type":[{"code":"time"}],
        "minValueTime":"01:00:00","maxValueTime":"03:00:00"}]));
    for (time, count) in [
        ("00:59:59", 1),
        ("01:00:00", 0),
        ("03:00:00", 0),
        ("03:00:00.01", 1),
    ] {
        assert_eq!(
            violations(base.clone(), overlay.clone(), json!({"valueTime":time}))
                .await
                .len(),
            count
        );
    }
}

#[cfg(feature = "ucum")]
#[tokio::test]
async fn coded_quantity_limits_are_inclusive_across_scales() {
    let base = schema(
        "Reading",
        json!({"mass":{"type":"Quantity","elements":{
            "value":{"type":"decimal"},"system":{"type":"uri"},"code":{"type":"code"}
        }}}),
    );
    let overlay = differential(json!([{"path":"Reading.mass",
        "maxValueQuantity":{"value":0.5,"system":"http://unitsofmeasure.org","code":"g"}}]));
    for (n, count) in [(500, 0), (501, 1)] {
        let value = json!({"mass":{"value":n,"system":"http://unitsofmeasure.org","code":"mg"}});
        assert_eq!(
            violations(base.clone(), overlay.clone(), value).await.len(),
            count
        );
    }
}
