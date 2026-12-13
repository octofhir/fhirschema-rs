//! Offline narrative structure and link checks. Only anchors in this div
//! participate in fragment resolution. No external resources are fetched.
use quick_xml::{
    NsReader, XmlVersion,
    escape::resolve_xml_entity,
    events::Event,
    name::{Namespace, ResolveResult},
};
use std::collections::HashSet;

const XHTML: &str = "http://www.w3.org/1999/xhtml";
const MALFORMED: &str = "Malformed narrative XHTML";

// URI fragments use UTF-8 percent escapes. Decode once. A literal '+' stays '+'.
fn decode_fragment(fragment: &str) -> Option<String> {
    let mut bytes = fragment.bytes();
    let mut decoded = Vec::with_capacity(fragment.len());
    while let Some(byte) = bytes.next() {
        if byte == b'%' {
            let hi = char::from(bytes.next()?).to_digit(16)?;
            let lo = char::from(bytes.next()?).to_digit(16)?;
            decoded.push((hi * 16 + lo) as u8);
        } else {
            decoded.push(byte);
        }
    }
    String::from_utf8(decoded).ok()
}

fn url_issue(value: &str) -> Option<&'static str> {
    if value.chars().any(|c| {
        c.is_whitespace()
            || c.is_control()
            || matches!(c, '<' | '>' | '"' | '{' | '}' | '|' | '\\' | '^' | '`')
    }) {
        return Some("Invalid character in an XHTML URL");
    }
    if let Some((scheme, _)) = value.split_once(':')
        && (scheme.eq_ignore_ascii_case("javascript") || scheme.eq_ignore_ascii_case("vbscript"))
    {
        return Some("Active scripting schemes are not allowed in XHTML URLs");
    }
    None
}

pub(super) fn check(text: &str, report: &mut impl FnMut(&'static str)) -> Result<(), &'static str> {
    let mut reader = NsReader::from_str(text);
    reader.config_mut().expand_empty_elements = true;
    reader.config_mut().check_comments = true;
    let mut anchors = HashSet::new();
    let mut fragments = Vec::new();
    let mut root = false;
    let mut depth = 0usize;

    loop {
        let (namespace, event) = reader.read_resolved_event().map_err(|_| MALFORMED)?;
        match event {
            Event::Start(tag) => {
                if namespace != ResolveResult::Bound(Namespace(XHTML)) {
                    return Err("Narrative elements must use the XHTML namespace");
                }
                let name = tag.local_name().into_inner();
                if depth == 0 {
                    if root || name != "div" {
                        return Err("A narrative must have one XHTML div root");
                    }
                    root = true;
                }
                if name.eq_ignore_ascii_case("script") {
                    return Err("Scripts are not allowed in XHTML narratives");
                }
                depth += 1;
                for attr in tag.attributes() {
                    let attr = attr.map_err(|_| MALFORMED)?;
                    // Restrict even non-URL attributes to predefined XML entities,
                    // regardless of the consumer's other quick-xml features.
                    let value = attr
                        .normalized_value_with(XmlVersion::Implicit1_0, 1, resolve_xml_entity)
                        .map_err(|_| MALFORMED)?;
                    let key = attr.key.0;
                    if key
                        .get(..2)
                        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("on"))
                    {
                        return Err("Event handlers are not allowed in XHTML narratives");
                    }
                    if key == "id"
                        || key == "xml:id"
                        || (key == "name" && matches!(name, "a" | "map"))
                    {
                        anchors.insert(value.into_owned());
                    } else if matches!(key, "href" | "src" | "longdesc" | "usemap" | "cite") {
                        if let Some(message) = url_issue(&value) {
                            report(message);
                        } else if key == "href"
                            && let Some(fragment) =
                                value.strip_prefix('#').filter(|f| !f.is_empty())
                        {
                            fragments.push(
                                decode_fragment(fragment).ok_or("Invalid XHTML fragment escape")?,
                            );
                        }
                    }
                }
            }
            Event::End(_) => depth = depth.checked_sub(1).ok_or(MALFORMED)?,
            Event::GeneralRef(reference) => {
                if depth == 0
                    || (resolve_xml_entity(reference.as_ref()).is_none()
                        && reference
                            .resolve_char_ref()
                            .map_err(|_| MALFORMED)?
                            .is_none())
                {
                    return Err("Invalid XML entity in XHTML");
                }
            }
            Event::DocType(_) | Event::PI(_) | Event::Decl(_) => {
                return Err(
                    "Declarations and processing instructions are not allowed in narrative XHTML",
                );
            }
            Event::Text(t) if depth == 0 && !t.trim().is_empty() => return Err(MALFORMED),
            Event::CData(_) if depth == 0 => return Err(MALFORMED),
            Event::Eof if !root || depth != 0 => return Err(MALFORMED),
            Event::Eof => break,
            _ => {}
        }
    }
    for target in fragments {
        if !anchors.contains(&target) {
            report("XHTML link does not resolve to an anchor in the narrative");
        }
    }
    Ok(())
}
