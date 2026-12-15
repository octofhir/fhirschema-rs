use octofhir_fhirschema::{FhirValidator, FhirVersion};
use serde_json::json;

#[tokio::test]
async fn string_policy_is_opt_in_and_preserves_narrative() {
    let v = FhirValidator::from_embedded(FhirVersion::R4, None);
    let patient = json!({"resourceType":"Patient",
        "text":{"status":"generated","div":"<div xmlns=\"http://www.w3.org/1999/xhtml\">Example</div>"},
        "name":[{"text":"a < b > c"},{"text":"<span class='a'>private</span>"}]});
    assert!(v.validate(&patient, vec!["Patient".into()]).await.valid);
    let r = v
        .with_no_html_in_strings(true)
        .validate(&patient, vec!["Patient".into()])
        .await;
    assert_eq!(r.errors.len(), 1, "{r:?}");
    assert_eq!(
        r.errors[0].path,
        vec![json!("Patient"), json!("name[1]"), json!("text")]
    );
    assert!(r.errors[0].value.is_none());
    assert!(!format!("{:?}", r.errors[0]).contains("private"));
}

#[cfg(feature = "markdown")]
#[tokio::test]
async fn markdown_policy_distinguishes_literal_code_and_raw_html() {
    let v = FhirValidator::from_embedded(FhirVersion::R4, None).with_no_html_in_strings(true);
    let notes = [
        "Use `<b>`",
        "~~~\n<b>\n~~~",
        "<https://example.org>",
        r"\<i>",
        "<user|system>",
        "a < b",
        "inline <i>one</i> <b>two</b>",
        "<div>\nblock\n</div>",
        "text <!-- comment -->",
    ];
    let input = json!({"resourceType":"Communication","status":"completed",
        "note":notes.map(|text|json!({"text":text}))});
    assert!(v.validate(&input, vec!["Communication".into()]).await.valid);
    let r = v
        .with_no_html_in_markdown(true)
        .validate(&input, vec!["Communication".into()])
        .await;
    assert_eq!(r.errors.len(), 3, "{r:?}");
    for (i, e) in r.errors.iter().enumerate() {
        assert_eq!(e.path[1], json!(format!("note[{}]", i + 6)));
        assert_eq!(e.error_type, "FS1014");
    }
}

#[tokio::test]
async fn example_url_policy_checks_hosts_in_resource_fields_and_primitive_extensions() {
    let v = FhirValidator::from_embedded(FhirVersion::R4, None);
    let patient = json!({"resourceType":"Patient",
        "meta":{"profile":["https://EXAMPLE.NET/fhir/Patient|2"]},
        "identifier":[{"system":"https://id.example.org.:8080/test","value":"abc"}],
        "name":[{"text":"Example https://example.org/"}],
        "_birthDate":{"extension":[{"url":"http://example.com/age","valueString":"text"}]},
        "generalPractitioner":[{"reference":"https://user:secret@clinic.acme.com/Practitioner/1"}]});
    assert!(v.validate(&patient, vec!["Patient".into()]).await.valid);
    let strict = v.with_example_urls_allowed(false);
    let result = strict.validate(&patient, vec!["Patient".into()]).await;
    assert_eq!(result.errors.len(), 4, "{result:?}");
    for field in ["profile[0]", "system", "url", "reference"] {
        assert!(
            result
                .errors
                .iter()
                .any(|issue| issue.path.last() == Some(&json!(field))),
            "{result:?}"
        );
    }
    assert!(!format!("{result:?}").contains("secret"));

    let good = json!({"resourceType":"Patient",
        "identifier":[{"system":"https://notexample.org/","value":"https://example.com"}],
        "generalPractitioner":[{"reference":"Practitioner/1"},{"reference":"https://example.org.clinic.test/path?link=https://example.org"}]});
    let r = strict.validate(&good, vec!["Patient".into()]).await;
    assert!(r.valid, "{r:?}");
}
