//! ALTO and hOCR → one entry per text line, with word boxes scaled to canvas coordinates.
//!
//! Service Workers have no DOMParser, which is why this lives in Rust.

use quick_xml::escape::resolve_xml_entity;
use quick_xml::events::{BytesRef, BytesStart, Event};
use quick_xml::{Reader, XmlVersion};

use crate::{Entry, Fetch, Word};

type Box4 = [f64; 4]; // x, y, w, h in source coordinates

/// A line being collected: its text, word spans, and box.
#[derive(Default)]
struct Line {
    id: String,
    text: String,
    words: Vec<(usize, usize, Box4)>,
    bbox: Option<Box4>,
}

impl Line {
    fn push_word(&mut self, word: &str, bbox: Option<Box4>) {
        let word = word.trim();
        if word.is_empty() {
            return;
        }
        if !self.text.is_empty() && !self.text.ends_with(char::is_whitespace) {
            self.text.push(' ');
        }
        let start = self.text.len();
        self.text.push_str(word);
        if let Some(b) = bbox {
            self.words.push((start, self.text.len(), b));
        }
    }

    /// Finish the line as an entry, scaling source coordinates by `scale` (canvas / page size).
    fn into_entry(self, kind: &str, fetch: &Fetch, scale: (f64, f64)) -> Option<Entry> {
        let text = self.text.trim_end().to_string();
        if text.is_empty() {
            return None;
        }
        let px = |b: Box4| -> [u32; 4] {
            let r = |v: f64| v.max(0.0).round() as u32;
            [r(b[0] * scale.0), r(b[1] * scale.1), r(b[2] * scale.0), r(b[3] * scale.1)]
        };
        let bbox = self.bbox.or_else(|| self.words.iter().map(|w| w.2).reduce(union));
        let canvas = &fetch.canvas;
        let target = match bbox.map(px) {
            Some([x, y, w, h]) => format!("{canvas}#xywh={x},{y},{w},{h}"),
            None => canvas.clone(),
        };
        let words = self.words.into_iter().map(|(start, end, b)| Word { start, end, xywh: px(b) }).collect();
        Some(Entry { id: format!("{canvas}/{kind}/{}", self.id), canvas: canvas.clone(), target, text, words })
    }
}

fn union(a: Box4, b: Box4) -> Box4 {
    let (x0, y0) = (a[0].min(b[0]), a[1].min(b[1]));
    let (x1, y1) = ((a[0] + a[2]).max(b[0] + b[2]), (a[1] + a[3]).max(b[1] + b[3]));
    [x0, y0, x1 - x0, y1 - y0]
}

/// Canvas size / page size, per axis (1.0 when either is unknown).
fn scale(fetch: &Fetch, page: Option<(f64, f64)>) -> (f64, f64) {
    match page {
        Some((w, h)) if w > 0.0 && h > 0.0 && fetch.width > 0 && fetch.height > 0 => {
            (fetch.width as f64 / w, fetch.height as f64 / h)
        }
        _ => (1.0, 1.0),
    }
}

fn reader(body: &str) -> Reader<&[u8]> {
    let mut r = Reader::from_reader(body.as_bytes());
    let cfg = r.config_mut();
    cfg.check_end_names = false; // hOCR is often HTML, not XHTML
    cfg.allow_unmatched_ends = true;
    cfg.allow_dangling_amp = true;
    cfg.expand_empty_elements = true; // `<String/>` arrives as Start + End
    r
}

fn attr(e: &BytesStart, name: &str) -> Option<String> {
    let a = e.attributes().flatten().find(|a| a.key.local_name().as_ref() == name)?;
    Some(a.normalized_value(XmlVersion::Implicit1_0).unwrap_or_else(|_| a.value.clone()).into_owned())
}

fn num(e: &BytesStart, name: &str) -> Option<f64> {
    attr(e, name)?.trim().parse().ok()
}

fn entity(r: &BytesRef) -> String {
    match r.resolve_char_ref() {
        Ok(Some(c)) => c.to_string(),
        _ => match &**r {
            "nbsp" => " ".into(),
            name => resolve_xml_entity(name).map_or_else(|| format!("&{name};"), String::from),
        },
    }
}

/// ALTO (any version): one entry per `TextLine`, a word box per `String`.
pub fn alto(body: &str, fetch: &Fetch) -> Result<Vec<Entry>, String> {
    let mut r = reader(body);
    let mut page = None;
    let mut lines = vec![];
    let mut line: Option<Line> = None;
    loop {
        match r.read_event().map_err(|e| e.to_string())? {
            Event::Start(e) => match e.local_name().as_ref() {
                "Page" if page.is_none() => page = num(&e, "WIDTH").zip(num(&e, "HEIGHT")),
                "TextLine" => {
                    let n = lines.len() + 1;
                    line = Some(Line { id: attr(&e, "ID").unwrap_or_else(|| n.to_string()), ..Line::default() });
                    if let Some(l) = line.as_mut() {
                        l.bbox = alto_box(&e);
                    }
                }
                "String" => {
                    if let (Some(l), Some(content)) = (line.as_mut(), attr(&e, "CONTENT")) {
                        l.push_word(&content, alto_box(&e));
                    }
                }
                // A word broken at the line end: keep its mark, so the index joins the halves.
                "HYP" => {
                    if let Some(l) = line.as_mut() {
                        l.text.push_str(&attr(&e, "CONTENT").unwrap_or_else(|| "-".into()));
                    }
                }
                _ => {}
            },
            Event::End(e) if e.local_name().as_ref() == "TextLine" => lines.extend(line.take()),
            Event::Eof => break,
            _ => {}
        }
    }
    let scale = scale(fetch, page);
    Ok(lines.into_iter().filter_map(|l| l.into_entry("alto", fetch, scale)).collect())
}

fn alto_box(e: &BytesStart) -> Option<Box4> {
    Some([num(e, "HPOS")?, num(e, "VPOS")?, num(e, "WIDTH")?, num(e, "HEIGHT")?])
}

/// Elements whose text forms one entry. The innermost one wins, so a paragraph
/// of `ocr_line`s gives one entry per line, and a paragraph without lines (as in
/// region-only hOCR) gives one entry for the paragraph.
const HOCR_UNITS: &[&str] = &["ocr_line", "ocr_textfloat", "ocr_header", "ocr_caption", "ocr_par"];
/// An open hOCR element: an entry being collected (`unit`), or a word (`word`: its box, NaN if none).
struct Open {
    name: String,
    unit: Option<Line>,
    word: Option<Box4>,
}

const VOID: &[&str] = &["br", "meta", "link", "img", "hr", "input", "area", "base", "col", "wbr"];

/// hOCR: one entry per line (or paragraph), a word box per `ocrx_word`.
pub fn hocr(body: &str, fetch: &Fetch) -> Result<Vec<Entry>, String> {
    let mut r = reader(body);
    let mut page = None;
    let mut stack: Vec<Open> = vec![];
    let mut lines = vec![];
    let mut word = String::new(); // text of the open ocrx_word, if any
    loop {
        match r.read_event().map_err(|e| e.to_string())? {
            Event::Start(e) => {
                let name = e.local_name().as_ref().to_ascii_lowercase();
                if VOID.contains(&name.as_str()) {
                    if name == "br" {
                        text_into(&mut stack, "\n");
                    }
                    continue;
                }
                let class = attr(&e, "class").unwrap_or_default();
                let classes: Vec<&str> = class.split_whitespace().collect();
                let bbox = attr(&e, "title").and_then(|t| hocr_bbox(&t));
                if classes.contains(&"ocr_page") && page.is_none() {
                    page = bbox.map(|b| (b[0] + b[2], b[1] + b[3]));
                }
                let unit = classes.iter().any(|c| HOCR_UNITS.contains(c)).then(|| Line {
                    id: attr(&e, "id").unwrap_or_else(|| (lines.len() + 1).to_string()),
                    bbox,
                    ..Line::default()
                });
                let is_word = classes.contains(&"ocrx_word");
                if is_word {
                    word.clear();
                }
                stack.push(Open { name, unit, word: if is_word { bbox.or(Some([f64::NAN; 4])) } else { None } });
            }
            Event::End(e) => {
                let name = e.local_name().as_ref().to_ascii_lowercase();
                let Some(pos) = stack.iter().rposition(|o| o.name == name) else { continue };
                while stack.len() > pos {
                    let open = stack.pop().expect("non-empty");
                    if let Some(b) = open.word {
                        let bbox = (!b[0].is_nan()).then_some(b);
                        if let Some(unit) = stack.iter_mut().rev().find_map(|o| o.unit.as_mut()) {
                            unit.push_word(&word, bbox);
                        }
                        word.clear();
                    }
                    lines.extend(open.unit);
                }
            }
            Event::Text(t) => text_or_word(&mut stack, &mut word, &t),
            Event::GeneralRef(g) => text_or_word(&mut stack, &mut word, &entity(&g)),
            Event::Eof => break,
            _ => {}
        }
    }
    let scale = scale(fetch, page);
    Ok(lines.into_iter().filter_map(|l| l.into_entry("hocr", fetch, scale)).collect())
}

/// Inside an `ocrx_word`, text accumulates in `word` (pushed with its box on close); otherwise into the unit.
fn text_or_word(stack: &mut [Open], word: &mut String, t: &str) {
    if stack.iter().any(|o| o.word.is_some()) {
        word.push_str(t);
    } else {
        text_into(stack, t);
    }
}

/// Text into the innermost unit: whitespace runs become one space (none at the start); `<br>` is `"\n"`.
fn text_into(stack: &mut [Open], t: &str) {
    let Some(unit) = stack.iter_mut().rev().find_map(|o| o.unit.as_mut()) else { return };
    let text = &mut unit.text;
    if t == "\n" {
        if text.ends_with(' ') {
            text.pop();
        }
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        return;
    }
    for c in t.chars() {
        if !c.is_whitespace() {
            text.push(c);
        } else if !text.is_empty() && !text.ends_with(char::is_whitespace) {
            text.push(' ');
        }
    }
}

/// `bbox x0 y0 x1 y1` from an hOCR `title` → x, y, w, h.
fn hocr_bbox(title: &str) -> Option<Box4> {
    let spec = title.split(';').map(str::trim).find_map(|p| p.strip_prefix("bbox "))?;
    let n: Vec<f64> = spec.split_whitespace().filter_map(|v| v.parse().ok()).collect();
    let [x0, y0, x1, y1] = n[..] else { return None };
    Some([x0, y0, x1 - x0, y1 - y0])
}
