//! IIIF Presentation 3.0 Manifests and W3C Web Annotation pages → entries and fetches.

use serde_json::Value;

use crate::{Doc, Entry, Extracted, Fetch, Kind};

/// A manifest: labels/metadata, inline annotations, and fetches for whatever else each canvas offers.
pub fn manifest(m: &Value) -> Extracted {
    let mut out = Extracted::default();
    let canvases: Vec<&Value> = list(m, "items").filter(|c| str_of(c, "type") == Some("Canvas")).collect();
    let sizes: std::collections::HashMap<&str, (u32, u32)> =
        canvases.iter().filter_map(|c| Some((id(c)?, (dim(c, "width"), dim(c, "height"))))).collect();

    // Manifest label, summary and metadata are hits on the first canvas (viewers navigate to canvases).
    if let Some(first) = canvases.first().and_then(|c| id(c)) {
        let base = id(m).unwrap_or(first);
        descriptive(m, base, first, &mut out.entries);
    }

    for canvas in canvases {
        let Some(cid) = id(canvas) else { continue };
        let (width, height) = (dim(canvas, "width"), dim(canvas, "height"));
        let fetch = |docs: Vec<Doc>| Fetch { canvas: cid.into(), width, height, docs };
        descriptive(canvas, cid, cid, &mut out.entries);
        let described = out.entries.len();

        let mut referenced = vec![];
        for page in list(canvas, "annotations") {
            if page.get("items").is_some() {
                let page_out = annotation_page(page, id(page).unwrap_or(cid));
                out.entries.extend(page_out.entries);
                out.fetches.extend(page_out.fetches);
            } else if let Some(url) = id(page) {
                referenced.push(fetch(vec![Doc { url: url.into(), kind: Kind::Annotations }]));
            }
        }
        let has_annotation_text = out.entries.len() > described;

        // Annotations win; ALTO/hOCR/plain text are only fetched for canvases without any.
        if !referenced.is_empty() {
            out.fetches.extend(referenced);
        } else if !has_annotation_text {
            let docs: Vec<Doc> = [Kind::Alto, Kind::Hocr, Kind::Text]
                .into_iter()
                .filter_map(|kind| linked(canvas, kind).map(|url| Doc { url: url.into(), kind }))
                .collect();
            if !docs.is_empty() {
                out.fetches.push(fetch(docs));
            }
        }
    }

    // Manifest-level annotation pages target canvases themselves.
    for page in list(m, "annotations") {
        if page.get("items").is_some() {
            let page_out = annotation_page(page, id(page).unwrap_or_default());
            out.entries.extend(page_out.entries);
            out.fetches.extend(page_out.fetches);
        } else if let Some(url) = id(page) {
            let docs = vec![Doc { url: url.into(), kind: Kind::Annotations }];
            out.fetches.push(Fetch { canvas: String::new(), width: 0, height: 0, docs });
        }
    }
    crate::box_whole_canvases(&mut out.entries, |canvas| sizes.get(canvas).copied());
    out
}

/// An AnnotationPage: one entry per annotation with textual bodies, and a fetch per WebVTT body.
pub fn annotation_page(page: &Value, page_id: &str) -> Extracted {
    let mut out = Extracted::default();
    for (i, anno) in list(page, "items").enumerate() {
        let Some(target) = target(anno.get("target")) else { continue };
        let canvas = target.split('#').next().unwrap_or_default().to_string();
        let mut texts = vec![];
        let mut vtt = vec![];
        for body in bodies(anno.get("body")) {
            match body {
                Value::String(s) => texts.push(s.clone()),
                _ if str_of(body, "type") == Some("TextualBody") => {
                    if let Some(v) = str_of(body, "value") {
                        let html = str_of(body, "format") == Some("text/html");
                        texts.push(if html { strip_tags(v) } else { v.to_string() });
                    }
                }
                _ if str_of(body, "format") == Some("text/vtt") => vtt.extend(id(body).map(String::from)),
                _ => {}
            }
        }
        let text = texts.iter().map(|t| t.trim()).filter(|t| !t.is_empty()).collect::<Vec<_>>().join("\n");
        if !text.is_empty() {
            let id = id(anno).map(String::from).unwrap_or_else(|| format!("{page_id}/{i}"));
            out.entries.push(Entry { id, canvas: canvas.clone(), target: target.clone(), text, words: vec![] });
        }
        for url in vtt {
            let docs = vec![Doc { url, kind: Kind::Vtt }];
            out.fetches.push(Fetch { canvas: canvas.clone(), width: 0, height: 0, docs });
        }
    }
    out
}

/// `label`, `summary` and `metadata` values of a manifest or canvas, as entries on `canvas`.
fn descriptive(resource: &Value, base: &str, canvas: &str, entries: &mut Vec<Entry>) {
    let mut push = |suffix: String, map: Option<&Value>| {
        let text = language_map(map);
        if !text.is_empty() {
            entries.push(Entry {
                id: format!("{base}/{suffix}"),
                canvas: canvas.into(),
                target: canvas.into(),
                text,
                words: vec![],
            });
        }
    };
    push("label".into(), resource.get("label"));
    push("summary".into(), resource.get("summary"));
    for (i, md) in list(resource, "metadata").enumerate() {
        push(format!("metadata/{i}"), md.get("value"));
    }
}

/// All strings of a language map (`{"en": ["a", "b"]}`), one per line.
fn language_map(map: Option<&Value>) -> String {
    let Some(Value::Object(map)) = map else { return String::new() };
    let values = map.values().flat_map(|v| v.as_array().into_iter().flatten()).filter_map(Value::as_str);
    values.map(strip_tags).collect::<Vec<_>>().join("\n").trim().to_string()
}

/// The URL of a canvas's ALTO / hOCR `seeAlso`, or its plain-text `rendering`.
fn linked(canvas: &Value, kind: Kind) -> Option<&str> {
    let (field, wanted): (&str, fn(&str, &str) -> bool) = match kind {
        Kind::Alto => ("seeAlso", |format, profile| format == "application/alto+xml" || profile.contains("alto")),
        Kind::Hocr => ("seeAlso", |format, profile| format == "text/vnd.hocr+html" || profile.contains("hocr")),
        Kind::Text => ("rendering", |format, _| format == "text/plain"),
        _ => return None,
    };
    list(canvas, field)
        .find(|r| wanted(str_of(r, "format").unwrap_or_default(), str_of(r, "profile").unwrap_or_default()))
        .and_then(id)
}

/// An annotation target as a string: `canvas`, `canvas#xywh=…`, or a SpecificResource
/// with a FragmentSelector, flattened to `source#value`. Arrays use their first target.
fn target(t: Option<&Value>) -> Option<String> {
    match t? {
        Value::String(s) => Some(s.clone()),
        Value::Array(a) => target(a.first()),
        t @ Value::Object(_) => {
            let source = match t.get("source") {
                Some(Value::String(s)) => s.as_str(),
                Some(s) => id(s)?,
                None => return id(t).map(String::from),
            };
            let fragment = bodies(t.get("selector"))
                .find(|s| str_of(s, "type") == Some("FragmentSelector"))
                .and_then(|s| str_of(s, "value"));
            Some(match fragment {
                Some(f) => format!("{source}#{f}"),
                None => source.to_string(),
            })
        }
        _ => None,
    }
}

/// A body (or selector) value as a flat list: arrays and `Choice` items are expanded.
fn bodies(v: Option<&Value>) -> Box<dyn Iterator<Item = &Value> + '_> {
    match v {
        None => Box::new(std::iter::empty()),
        Some(Value::Array(a)) => Box::new(a.iter().flat_map(|b| bodies(Some(b)))),
        Some(b) if str_of(b, "type") == Some("Choice") => bodies(b.get("items")),
        Some(b) => Box::new(std::iter::once(b)),
    }
}

fn list<'a>(v: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    v.get(key).and_then(Value::as_array).into_iter().flatten()
}

fn id(v: &Value) -> Option<&str> {
    str_of(v, "id").or_else(|| str_of(v, "@id"))
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

fn dim(v: &Value, key: &str) -> u32 {
    v.get(key).and_then(Value::as_f64).map_or(0, |n| n as u32)
}

/// Drop `<…>` tags (HTML bodies and language-map values may carry simple markup).
fn strip_tags(s: &str) -> String {
    if !s.contains('<') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut in_tag = false;
    for c in s.chars() {
        match c {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(c),
            _ => {}
        }
    }
    out
}
