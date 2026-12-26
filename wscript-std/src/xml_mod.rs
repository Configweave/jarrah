//! `xml` — parse/serialize XML via the shared `Value` type (PRD §7).
//!
//! **Documented mapping convention (decided, PRD §7):** XML does not fit a
//! JSON-shaped value model; this module uses a lossy-but-predictable
//! convention:
//!
//! - the document maps to `Map { root_name: <element> }`;
//! - an element with attributes/children maps to a `Map` with attributes
//!   under the `"@attrs"` key (a `Map[string, Value]`) and text content
//!   under `"#text"`;
//! - repeated child elements collapse into a `List` under their shared
//!   name;
//! - an element with only text maps to a plain `String`, an empty element
//!   to `Null`;
//! - comments and processing instructions are dropped.
//!
//! Serialization inverts the convention; the top level must be a map with
//! exactly one (root) key, and that key must give exactly one element.
//!
//! Both directions return an `Err` for elements nested deeper than
//! [`MAX_DEPTH`] and for names that XML does not allow. Parsing also rejects
//! an element that is not closed, a second root element, and text outside
//! the root element.

use std::collections::HashMap;

use quick_xml::events::Event;
use quick_xml::{Reader, XmlVersion};
use wscript_core::Module;

use crate::value::DynValue;

/// How deep elements can be nested; the root element is level 1. The reader
/// and the writer recurse once per level, and the text can come from outside,
/// so without a limit a document could overflow the native stack.
/// `serde_json` has the same limit for JSON.
const MAX_DEPTH: usize = 128;

struct Element {
    attrs: Vec<(String, String)>,
    children: Vec<(String, Element)>,
    text: String,
}

fn check_depth(depth: usize) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err(format!("XML elements are nested deeper than {MAX_DEPTH}"));
    }
    Ok(())
}

/// The `Name` production of XML 1.0 (fifth edition).
fn is_xml_name(name: &str) -> bool {
    fn is_start(c: char) -> bool {
        matches!(c,
            ':' | '_' | 'A'..='Z' | 'a'..='z'
            | '\u{C0}'..='\u{D6}' | '\u{D8}'..='\u{F6}' | '\u{F8}'..='\u{2FF}'
            | '\u{370}'..='\u{37D}' | '\u{37F}'..='\u{1FFF}'
            | '\u{200C}'..='\u{200D}' | '\u{2070}'..='\u{218F}'
            | '\u{2C00}'..='\u{2FEF}' | '\u{3001}'..='\u{D7FF}'
            | '\u{F900}'..='\u{FDCF}' | '\u{FDF0}'..='\u{FFFD}'
            | '\u{10000}'..='\u{EFFFF}')
    }
    fn is_rest(c: char) -> bool {
        is_start(c)
            || matches!(c,
                '-' | '.' | '0'..='9' | '\u{B7}'
                | '\u{300}'..='\u{36F}' | '\u{203F}'..='\u{2040}')
    }
    let mut chars = name.chars();
    chars.next().is_some_and(is_start) && chars.all(is_rest)
}

/// `kind` is `element` or `attribute`, for the message.
fn check_name(kind: &str, name: &str) -> Result<(), String> {
    if is_xml_name(name) {
        Ok(())
    } else {
        Err(format!("{name:?} is not a valid XML {kind} name"))
    }
}

/// Read the content of `parent` up to its end tag. `open` is the name of
/// `parent`, or `None` for the document itself, and `depth` is its level.
fn parse_children(
    reader: &mut Reader<&[u8]>,
    parent: &mut Element,
    open: Option<&str>,
    depth: usize,
) -> Result<(), String> {
    loop {
        let event = reader.read_event().map_err(|e| e.to_string())?;
        if open.is_none() {
            check_outside_root(&event, parent)?;
        }
        match event {
            Event::Start(start) => {
                check_depth(depth + 1)?;
                let name = start.name().as_ref().to_owned();
                let mut child = element_from_start(&start)?;
                parse_children(reader, &mut child, Some(&name), depth + 1)?;
                parent.children.push((name, child));
            }
            Event::Empty(start) => {
                check_depth(depth + 1)?;
                let name = start.name().as_ref().to_owned();
                let child = element_from_start(&start)?;
                parent.children.push((name, child));
            }
            Event::Text(t) => {
                parent.text.push_str(&t.xml10_content());
            }
            // Entity references (`&amp;`, `&#65;`) arrive as their own event;
            // resolve them back into the surrounding text run.
            Event::GeneralRef(r) => {
                let raw = format!("&{};", &*r);
                let text = quick_xml::escape::unescape(&raw).map_err(|e| e.to_string())?;
                parent.text.push_str(&text);
            }
            Event::CData(c) => {
                parent.text.push_str(&c);
            }
            // The reader itself rejects an end tag that does not match.
            Event::End(_) => return Ok(()),
            Event::Eof => {
                return match open {
                    Some(name) => Err(format!("element `{name}` is not closed")),
                    None => Ok(()),
                };
            }
            // Comments, PIs, decls and doctypes are dropped (documented).
            _ => {}
        }
    }
}

/// Outside the root element, a document has only whitespace and markup that
/// is dropped, and it has one root element.
fn check_outside_root(event: &Event, doc: &Element) -> Result<(), String> {
    match event {
        Event::Start(start) | Event::Empty(start) if !doc.children.is_empty() => Err(format!(
            "document has a second root element `{}`",
            start.name().as_ref()
        )),
        Event::Text(t)
            if t.xml10_content()
                .chars()
                .all(|c| matches!(c, ' ' | '\t' | '\r' | '\n')) =>
        {
            Ok(())
        }
        Event::Text(_) | Event::GeneralRef(_) | Event::CData(_) => {
            Err("document has text outside the root element".into())
        }
        _ => Ok(()),
    }
}

fn element_from_start(start: &quick_xml::events::BytesStart) -> Result<Element, String> {
    check_name("element", start.name().as_ref())?;
    let mut attrs = Vec::new();
    for attr in start.attributes() {
        let attr = attr.map_err(|e| e.to_string())?;
        check_name("attribute", attr.key.as_ref())?;
        attrs.push((
            attr.key.as_ref().to_owned(),
            attr.normalized_value(XmlVersion::Implicit1_0)
                .map_err(|e| e.to_string())?
                .into_owned(),
        ));
    }
    Ok(Element {
        attrs,
        children: Vec::new(),
        text: String::new(),
    })
}

fn element_to_value(el: &Element) -> DynValue {
    let text = el.text.trim();
    if el.attrs.is_empty() && el.children.is_empty() {
        return if text.is_empty() {
            DynValue::Null
        } else {
            DynValue::String(text.to_string())
        };
    }
    let mut map: HashMap<String, DynValue> = HashMap::new();
    if !el.attrs.is_empty() {
        map.insert(
            "@attrs".to_string(),
            DynValue::Map(
                el.attrs
                    .iter()
                    .map(|(k, v)| (k.clone(), DynValue::String(v.clone())))
                    .collect(),
            ),
        );
    }
    if !text.is_empty() {
        map.insert("#text".to_string(), DynValue::String(text.to_string()));
    }
    // Group children by name; repeated names collapse to lists.
    let mut grouped: Vec<(String, Vec<DynValue>)> = Vec::new();
    for (name, child) in &el.children {
        let value = element_to_value(child);
        match grouped.iter_mut().find(|(n, _)| n == name) {
            Some((_, items)) => items.push(value),
            None => grouped.push((name.clone(), vec![value])),
        }
    }
    for (name, mut items) in grouped {
        if items.len() == 1 {
            map.insert(name, items.pop().unwrap());
        } else {
            map.insert(name, DynValue::List(items));
        }
    }
    DynValue::Map(map)
}

fn xml_to_value(s: &str) -> Result<DynValue, String> {
    // No `trim_text`: it trims each Text event, and an entity reference
    // splits a text run into several, so `x &amp; y` would come back as
    // `x&y`. `element_to_value` trims the assembled run instead.
    // The reader gives a byte order mark as text, which is not allowed there.
    let mut reader = Reader::from_str(s.strip_prefix('\u{FEFF}').unwrap_or(s));
    let mut doc = Element {
        attrs: Vec::new(),
        children: Vec::new(),
        text: String::new(),
    };
    parse_children(&mut reader, &mut doc, None, 0)?;
    let Some((name, root)) = doc.children.first() else {
        return Err("document has no root element".into());
    };
    let mut map = HashMap::new();
    map.insert(name.clone(), element_to_value(root));
    Ok(DynValue::Map(map))
}

fn escape_xml(s: &str, out: &mut String) {
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            other => out.push(other),
        }
    }
}

fn scalar_text(v: &DynValue) -> Option<String> {
    match v {
        DynValue::Null => Some(String::new()),
        DynValue::Bool(b) => Some(b.to_string()),
        DynValue::Int(n) => Some(n.to_string()),
        DynValue::Float(f) => Some(f.to_string()),
        DynValue::String(s) => Some(s.clone()),
        _ => None,
    }
}

/// The elements that `v` stands for under one name: a list gives one for each
/// item, and a list in a list is flattened. It uses no recursion, so only
/// [`MAX_DEPTH`] limits how deep the writer recurses.
fn elements(v: &DynValue) -> Vec<&DynValue> {
    let mut found = Vec::new();
    let mut pending = vec![v];
    while let Some(v) = pending.pop() {
        match v {
            DynValue::List(items) => pending.extend(items.iter().rev()),
            element => found.push(element),
        }
    }
    found
}

/// Write one element. `v` is not a list: see [`elements`].
fn write_element(
    name: &str,
    v: &DynValue,
    out: &mut String,
    indent: usize,
    pretty: bool,
) -> Result<(), String> {
    check_depth(indent + 1)?;
    check_name("element", name)?;
    let pad = if pretty {
        "  ".repeat(indent)
    } else {
        String::new()
    };
    let nl = if pretty { "\n" } else { "" };
    match v {
        DynValue::Map(entries) => {
            out.push_str(&pad);
            out.push('<');
            out.push_str(name);
            if let Some(DynValue::Map(attrs)) = entries.get("@attrs") {
                let mut keys: Vec<&String> = attrs.keys().collect();
                keys.sort();
                for k in keys {
                    check_name("attribute", k)?;
                    let text = scalar_text(&attrs[k])
                        .ok_or_else(|| format!("attribute `{k}` must be a scalar"))?;
                    out.push(' ');
                    out.push_str(k);
                    out.push_str("=\"");
                    escape_xml(&text, out);
                    out.push('"');
                }
            }
            let mut keys: Vec<&String> = entries
                .keys()
                .filter(|k| *k != "@attrs" && *k != "#text")
                .collect();
            keys.sort();
            let text = entries.get("#text").and_then(scalar_text);
            if keys.is_empty() && text.is_none() {
                out.push_str("/>");
                out.push_str(nl);
                return Ok(());
            }
            out.push('>');
            if let Some(t) = &text {
                escape_xml(t, out);
            }
            if !keys.is_empty() {
                out.push_str(nl);
                for k in keys {
                    for element in elements(&entries[k]) {
                        write_element(k, element, out, indent + 1, pretty)?;
                    }
                }
                out.push_str(&pad);
            }
            out.push_str("</");
            out.push_str(name);
            out.push('>');
            out.push_str(nl);
            Ok(())
        }
        scalar => {
            let text = scalar_text(scalar).expect("scalars always render");
            out.push_str(&pad);
            if text.is_empty() {
                out.push('<');
                out.push_str(name);
                out.push_str("/>");
            } else {
                out.push('<');
                out.push_str(name);
                out.push('>');
                escape_xml(&text, out);
                out.push_str("</");
                out.push_str(name);
                out.push('>');
            }
            out.push_str(nl);
            Ok(())
        }
    }
}

fn value_to_xml(v: &DynValue, pretty: bool) -> Result<String, String> {
    let DynValue::Map(entries) = v else {
        return Err("XML documents serialize from a map with exactly one root key".into());
    };
    if entries.len() != 1 {
        return Err(format!(
            "XML documents need exactly one root element, found {} keys",
            entries.len()
        ));
    }
    let (name, root) = entries.iter().next().unwrap();
    let roots = elements(root);
    let [root] = roots[..] else {
        return Err(format!(
            "XML documents need exactly one root element, `{name}` is a list of {}",
            roots.len()
        ));
    };
    let mut out = String::new();
    write_element(name, root, &mut out, 0, pretty)?;
    if !pretty && out.ends_with('\n') {
        out.pop();
    }
    Ok(out)
}

pub fn xml() -> Module {
    let mut m = Module::new("xml");
    m.doc(
        "XML parsing and serialization (shared Value type; attributes under \
         \"@attrs\", text under \"#text\", repeated children become lists)",
    );
    m.fn_("parse", |s: &str| -> Result<DynValue, String> {
        xml_to_value(s)
    });
    m.fn_("to_string", |v: DynValue| -> Result<String, String> {
        value_to_xml(&v, false)
    });
    m.fn_(
        "to_string_pretty",
        |v: DynValue| -> Result<String, String> { value_to_xml(&v, true) },
    );
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The documented limit, written out so that a change of it is a
    /// decision and not a side effect.
    const LIMIT: usize = 128;

    fn map(entries: &[(&str, DynValue)]) -> DynValue {
        DynValue::Map(
            entries
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
        )
    }

    fn text(s: &str) -> DynValue {
        DynValue::String(s.to_string())
    }

    /// `depth` elements, each inside the one before it.
    fn nested(depth: usize) -> String {
        format!("{}{}", "<a>".repeat(depth), "</a>".repeat(depth))
    }

    /// The value of `nested(depth)`.
    fn nested_value(depth: usize) -> DynValue {
        (0..depth).fold(DynValue::Null, |v, _| map(&[("a", v)]))
    }

    fn assert_parse_err(doc: &str, part: &str) {
        let err = xml_to_value(doc).expect_err(doc);
        assert!(err.contains(part), "{doc}: {err}");
    }

    fn assert_write_err(v: &DynValue, part: &str) {
        for pretty in [false, true] {
            let err = value_to_xml(v, pretty).expect_err(part);
            assert!(err.contains(part), "{err}");
        }
    }

    #[test]
    fn parse_accepts_the_depth_limit() {
        assert_eq!(xml_to_value(&nested(LIMIT)), Ok(nested_value(LIMIT)));
        // An empty element is a level too.
        let doc = nested(LIMIT - 1).replacen("</a>", "<a/></a>", 1);
        assert_eq!(xml_to_value(&doc), Ok(nested_value(LIMIT)));
    }

    #[test]
    fn parse_rejects_one_level_above_the_depth_limit() {
        assert_parse_err(&nested(LIMIT + 1), "deeper than 128");
        let doc = nested(LIMIT).replacen("</a>", "<a/></a>", 1);
        assert_parse_err(&doc, "deeper than 128");
    }

    #[test]
    fn parse_rejects_very_deep_input() {
        assert_parse_err(&"<a>".repeat(200_000), "deeper than 128");
    }

    #[test]
    fn write_accepts_the_depth_limit() {
        assert_eq!(
            value_to_xml(&nested_value(LIMIT), false),
            Ok(nested(LIMIT).replacen("<a></a>", "<a/>", 1))
        );
    }

    #[test]
    fn write_rejects_one_level_above_the_depth_limit() {
        assert_write_err(&nested_value(LIMIT + 1), "deeper than 128");
    }

    #[test]
    fn repeated_children_at_the_depth_limit_round_trip() {
        // Each level is a list in a map, so the value nests twice as deep
        // as the document.
        let mut doc = "<a/>".to_string();
        for _ in 1..LIMIT {
            doc = format!("<a>{doc}<a/></a>");
        }
        let v = xml_to_value(&doc).unwrap();
        assert_eq!(value_to_xml(&v, false), Ok(doc));
    }

    #[test]
    fn lists_in_lists_flatten_in_order() {
        let inner = DynValue::List(vec![text("2"), text("3")]);
        let items = DynValue::List(vec![text("1"), inner, text("4")]);
        assert_eq!(
            value_to_xml(&map(&[("r", map(&[("i", items)]))]), false),
            Ok("<r><i>1</i><i>2</i><i>3</i><i>4</i></r>".to_string())
        );
    }

    #[test]
    fn parse_rejects_an_unclosed_element() {
        assert_parse_err("<a><b>", "`b` is not closed");
        assert_parse_err("<a><b></b>", "`a` is not closed");
        assert_parse_err("<a>text", "`a` is not closed");
    }

    #[test]
    fn parse_rejects_a_second_root() {
        assert_parse_err("<a></a><b></b>", "second root element `b`");
        assert_parse_err("<a/><a/>", "second root element `a`");
    }

    #[test]
    fn parse_rejects_text_outside_the_root() {
        for doc in ["x<a/>", "<a/>x", "<a/>&amp;", "<a/><![CDATA[x]]>"] {
            assert_parse_err(doc, "outside the root element");
        }
    }

    #[test]
    fn parse_rejects_bad_names() {
        for doc in ["<1/>", "<a<b/>", "<a><@attrs/></a>", "<></>"] {
            assert_parse_err(doc, "not a valid XML element name");
        }
        assert_parse_err("<a 1=\"x\"/>", "not a valid XML attribute name");
    }

    #[test]
    fn parse_keeps_correct_documents() {
        let doc = "\u{feff}<?xml version=\"1.0\"?>\n<!DOCTYPE a>\n<!-- c -->\n\
                   <a x:y=\"1\"><é.b-c_1/>t</a>\r\n\t<!-- c --><?pi x?>\n";
        let attrs = map(&[("x:y", text("1"))]);
        assert_eq!(
            xml_to_value(doc),
            Ok(map(&[(
                "a",
                map(&[
                    ("@attrs", attrs),
                    ("é.b-c_1", DynValue::Null),
                    ("#text", text("t")),
                ])
            )]))
        );
    }

    #[test]
    fn write_rejects_bad_element_names() {
        for name in ["a><b", "", "1", "-a", "a b", "a/", "@attrs", "#text"] {
            assert_write_err(
                &map(&[(name, text("1"))]),
                "not a valid XML element name",
            );
        }
        assert_write_err(
            &map(&[("r", map(&[("a><b", text("1"))]))]),
            "not a valid XML element name",
        );
    }

    #[test]
    fn write_rejects_bad_attribute_names() {
        for name in ["x=\"1\" y", "a b", "", "x>"] {
            let attrs = map(&[(name, text("1"))]);
            assert_write_err(
                &map(&[("r", map(&[("@attrs", attrs)]))]),
                "not a valid XML attribute name",
            );
        }
    }

    #[test]
    fn write_needs_exactly_one_root_element() {
        let two = DynValue::List(vec![text("1"), text("2")]);
        assert_write_err(&map(&[("r", two)]), "exactly one root element");
        let none = DynValue::List(Vec::new());
        assert_write_err(&map(&[("r", none)]), "exactly one root element");
        let one = DynValue::List(vec![text("1")]);
        assert_eq!(
            value_to_xml(&map(&[("r", one)]), false),
            Ok("<r>1</r>".to_string())
        );
    }
}
