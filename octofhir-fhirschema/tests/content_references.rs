//! The referring field owns its cardinality. The referenced definition supplies
//! the value rules, including its children and their required fields.
use octofhir_fhirschema::{FhirSchema, FhirValidator, translate};
use serde_json::{Value, json};
use std::collections::HashMap;

const BASE: &str = "https://example.test/StructureDefinition/Tree";
const PROFILE: &str = "https://example.test/StructureDefinition/NamedTree";
const GUIDE: &str = "https://example.test/StructureDefinition/Guide";

fn base() -> FhirSchema {
    serde_json::from_value(json!({
        "url":BASE,"name":"Tree","kind":"resource","class":"resource","type":"Tree",
        "elements":{"root":{
            "type":"BackboneElement","required":["id"],
            "elements":{
                "id":{"type":"string"},
                "title":{"type":"string"},
                "notes":{"type":"string","array":true},
                "branch":{"array":true,"elementReference":[BASE,"elements","root"]}
            }
        }}
    }))
    .unwrap()
}

fn profile(url: &str, elements: Value) -> FhirSchema {
    translate(
        serde_json::from_value(json!({
            "resourceType":"StructureDefinition","url":url,"type":"Tree","name":"TreeProfile",
            "status":"active","version":"1","kind":"resource","baseDefinition":BASE,
            "derivation":"constraint","differential":{"element":elements}
        }))
        .unwrap(),
        None,
    )
    .unwrap()
}

fn link(target: &str) -> Value {
    json!({"path":"Tree.root.branch","extension":[{
        "url":"http://hl7.org/fhir/StructureDefinition/contentReferenceProfile",
        "valueUri":target
    }]})
}

fn validator(schemas: Vec<FhirSchema>) -> FhirValidator {
    FhirValidator::from_schemas(
        schemas
            .into_iter()
            .map(|s| (s.url.clone(), s))
            .collect::<HashMap<_, _>>(),
        None,
    )
}

#[tokio::test]
async fn a_recursive_array_keeps_its_cardinality_and_checks_every_child() {
    let v = validator(vec![base()]);
    let mut tree = json!({"resourceType":"Tree","root":{"id":"root","branch":[
        {"id":"a","title":"a","branch":[{"title":"missing id"}]}
    ]}});
    let result = v.validate(&tree, vec![BASE.into()]).await;
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert_eq!(
        result.errors[0].path,
        json!(["Tree", "root", "branch[0]", "branch[0]"])
            .as_array()
            .unwrap()
            .clone()
    );
    tree["root"]["branch"][0]["branch"][0]["id"] = json!("b");
    assert!(v.validate(&tree, vec![BASE.into()]).await.valid);
}

#[tokio::test]
async fn a_local_overlay_does_not_hide_base_properties_or_leak_to_descendants() {
    let p = profile(GUIDE, json!([{"path":"Tree.root.branch.title","min":1}]));
    let v = validator(vec![base(), p]);
    let mut tree = json!({"resourceType":"Tree","root":{"id":"root","branch":[
        {"id":"a","title":"a","notes":["ok"],"branch":[{"id":"b","notes":["ok"]}]}
    ]}});
    let result = v.validate(&tree, vec![GUIDE.into()]).await;
    assert!(result.valid, "{:?}", result.errors);
    tree["root"]["branch"][0]
        .as_object_mut()
        .unwrap()
        .remove("title");
    let result = v.validate(&tree, vec![GUIDE.into()]).await;
    assert_eq!(result.errors.len(), 1, "{:?}", result.errors);
    assert!(result.errors[0].message.as_ref().unwrap().contains("title"));
}

#[tokio::test]
async fn a_profiled_reference_combines_inherited_and_local_restrictions() {
    let target = profile(
        PROFILE,
        json!([
            {"path":"Tree.root.title","min":1}, link(&format!("{PROFILE}#Tree.root"))
        ]),
    );
    let guide = profile(
        GUIDE,
        json!([
            link(&format!("{PROFILE}|1#Tree.root")),{"path":"Tree.root.branch.notes","max":"0"}
        ]),
    );
    let v = validator(vec![base(), target, guide]);
    let mut tree = json!({"resourceType":"Tree","root":{"id":"root","branch":[
        {"id":"a","title":"first","branch":[{"id":"b","title":"second","notes":["allowed"]}]}
    ]}});
    let result = v.validate(&tree, vec![GUIDE.into()]).await;
    assert!(result.valid, "{:?}", result.errors);
    tree["root"]["branch"][0]["notes"] = json!(["prohibited"]);
    tree["root"]["branch"][0]["branch"][0]
        .as_object_mut()
        .unwrap()
        .remove("title");
    let result = v.validate(&tree, vec![GUIDE.into()]).await;
    assert_eq!(result.errors.len(), 2, "{:?}", result.errors);
    assert!(
        result
            .errors
            .iter()
            .any(|e| e.message.as_ref().unwrap().contains("title"))
    );
    assert!(
        result
            .errors
            .iter()
            .any(|e| e.message.as_ref().unwrap().contains("notes"))
    );
}

#[tokio::test]
async fn malformed_missing_or_wrong_version_profile_links_are_diagnosed_at_the_occurrence() {
    for reference in [
        "#Tree.root".to_owned(),
        "Tree.root".to_owned(),
        format!("{BASE}#Tree.missing"),
        format!("{PROFILE}#Tree.root"),
        format!("{BASE}#Other.root"),
        format!("{BASE}|2#Tree.root"),
    ] {
        let guide = profile(GUIDE, json!([link(&reference)]));
        let v = validator(vec![base(), guide]);
        let mut tree = json!({"resourceType":"Tree","root":{"id":"root","title":"first"}});
        assert!(v.validate(&tree, vec![GUIDE.into()]).await.valid);
        tree["root"]["branch"] = json!([{"id":"ok","title":"child"}]);
        let result = v.validate(&tree, vec![GUIDE.into()]).await;
        assert_eq!(result.errors.len(), 1, "{reference}: {:?}", result.errors);
        assert!(
            result.errors[0]
                .message
                .as_ref()
                .unwrap()
                .contains("contentReferenceProfile")
        );
    }
}

#[tokio::test]
async fn wrong_root_cannot_reuse_a_cached_link_with_the_same_child_name() {
    let mut root = base();
    let children = root
        .elements
        .as_mut()
        .unwrap()
        .get_mut("root")
        .unwrap()
        .elements
        .as_mut()
        .unwrap();
    let branch = children["branch"].clone();
    for name in ["one", "two", "three", "four", "five", "six"] {
        children.insert(name.to_owned(), branch.clone());
    }
    let paths = ["one", "two", "three", "four", "five", "six"]
        .into_iter()
        .enumerate()
        .map(|(i, name)| {
            let kind = if i % 2 == 0 { "Tree" } else { "Other" };
            let mut item = link(&format!("{BASE}#{kind}.root"));
            item["path"] = json!(format!("Tree.root.{name}"));
            item
        })
        .collect::<Vec<_>>();
    let v = validator(vec![root, profile(GUIDE, json!(paths))]);
    let tree = json!({"resourceType":"Tree","root":{"id":"top","one":[{"id":"a","title":"ok"}],"two":[{"id":"b","title":"ok"}],
        "three":[{"id":"c","title":"ok"}],"four":[{"id":"d","title":"ok"}],"five":[{"id":"e","title":"ok"}],"six":[{"id":"f","title":"ok"}]}});
    let result = v.validate(&tree, vec![GUIDE.into()]).await;
    assert_eq!(result.errors.len(), 3, "{:?}", result.errors);
    for name in ["two", "four", "six"] {
        assert!(
            result
                .errors
                .iter()
                .any(|e| e.path.last() == Some(&json!(format!("{name}[0]"))))
        );
    }
}
