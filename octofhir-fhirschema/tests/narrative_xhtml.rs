//! Structural narrative checks work offline, even without a FHIRPath evaluator.
use octofhir_fhirschema::{FhirValidator, FhirVersion};
use serde_json::json;

fn narrative(body: &str) -> String {
    format!(r#"<div xmlns="http://www.w3.org/1999/xhtml">{body}</div>"#)
}

async fn issues(v: &FhirValidator, div: &str) -> Vec<String> {
    let patient = json!({"resourceType":"Patient","text":{"status":"generated","div":div}});
    v.validate(&patient, vec!["Patient".into()])
        .await
        .errors
        .into_iter()
        .map(|e| {
            assert_eq!(e.error_type, "FS1014", "{e:?}");
            assert_eq!(e.path, [json!("Patient"), json!("text"), json!("div")]);
            e.message.unwrap()
        })
        .collect()
}

#[tokio::test]
async fn a_narrative_is_one_well_formed_xhtml_div() {
    let v = FhirValidator::from_embedded(FhirVersion::R4, None);
    let prefixed = r#"<x:div xmlns:x="http://www.w3.org/1999/xhtml"><x:p>ok</x:p></x:div>"#;
    for div in [
        prefixed,
        &narrative("<!-- &unknown; --><p>&amp; &quot; &lt; &gt; &apos; &#169; &#xA9;</p>"),
    ] {
        assert!(issues(&v, div).await.is_empty(), "{div}");
    }
    for div in [
        "<div>Wrong namespace</div>",
        r#"<p xmlns="http://www.w3.org/1999/xhtml">Wrong root</p>"#,
        &narrative("<p>unclosed"),
        &narrative("<span xmlns='urn:other'>mixed</span>"),
        &narrative("A&reg;B"),
        &narrative("<p title='&reg;'>hello</p>"),
        &narrative("<script>void(0)</script>"),
        &narrative("<p onClick='void(0)'>text</p>"),
        &narrative("A & B"),
        &narrative("<!DOCTYPE div>Text"),
        &format!("{prefixed}{prefixed}"),
    ] {
        assert!(!issues(&v, div).await.is_empty(), "{div}");
    }
}

#[tokio::test]
async fn link_checks_use_the_decoded_attribute_and_ignore_text_and_comments() {
    let v = FhirValidator::from_embedded(FhirVersion::R5, None);
    for url in [
        "JaVaScript:void(0)",
        "VBscript:void(0)",
        "&#106;avascript:void(0)",
        "java&#9;script:void(0)",
        "https://example.org/a b",
        "http://example.org/{invalid}",
        "&#106avascript:bad",
    ] {
        let html = narrative(&format!(r#"<a href="{url}">open</a>"#));
        assert!(!issues(&v, &html).await.is_empty(), "{url}");
    }
    let text = r#"<p>javascript:void(0)</p><!-- <a href='javascript:void(0)'>bad</a> -->
        <a href="guide.html?a=1&amp;b=2">guide</a><img alt="ok" src="data:image/png;base64,YQ=="/>"#;
    assert!(issues(&v, &narrative(text)).await.is_empty());
}

#[tokio::test]
async fn forward_links_resolve_utf8_fragments_once_and_only_inside_their_div() {
    let v = FhirValidator::from_embedded(FhirVersion::R5, None);
    let valid = r##"<a href="#caf%C3%A9">go</a><a href="#step%20one">next</a><p id="café">start</p><a name="step one">end</a>"##;
    assert!(issues(&v, &narrative(valid)).await.is_empty());
    for link in ["#caf%C3%A9", "#step%2520one", "#step one", "#unknown"] {
        let html = narrative(&format!(
            r#"<a href="{link}">go</a><a name="step one">end</a>"#
        ));
        assert_eq!(issues(&v, &html).await.len(), 1, "{link}");
    }
}
