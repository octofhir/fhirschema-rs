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
