//! Just-in-time IIIF Content Search (1.0 and 2.0) over one Manifest.
//!
//! Pure functions, no I/O. The caller (the Service Worker) fetches documents and
//! hands each one to [`extract`]; that returns text [`Entry`]s plus any further
//! [`Fetch`]es to make. The caller keeps the entries (they are the whole index:
//! a book of text scans in milliseconds) and answers queries with an [`Index`]
//! and the response builders in [`response`].
//!
//! Where text comes from, per canvas, first available wins:
//!   1. annotations with a `TextualBody` (inline or referenced AnnotationPages, any motivation)
//!   2. ALTO, then hOCR, from the canvas `seeAlso` (word boxes when the file has them)
//!   3. a `text/plain` canvas `rendering` (whole-canvas hits)
//!
//! WebVTT bodies (AV canvases) and labels/summaries/metadata are always added.

mod ocr;
mod presentation;
mod query;
pub mod response;
mod vtt;
#[cfg(feature = "wasm")]
mod wasm;

use serde::{Deserialize, Serialize};

pub use query::{Hit, Index, Query};

/// One searchable piece of text and where it sits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    /// Stable id; hit ids are `{id}/match/{byte offset}`.
    pub id: String,
    /// Canvas id, without a fragment.
    pub canvas: String,
    /// What a hit on this text targets, e.g. `{canvas}#xywh=1,2,3,4` or `{canvas}#t=5,9`.
    pub target: String,
    pub text: String,
    /// Word boxes (byte spans of `text`), when the source has them: hits then target the matched words.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<Word>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Word {
    pub start: usize,
    pub end: usize,
    /// Canvas coordinates: x, y, w, h.
    pub xywh: [u32; 4],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Manifest,
    Annotations,
    Alto,
    Hocr,
    Vtt,
    Text,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Doc {
    pub url: String,
    pub kind: Kind,
}

/// Documents to fetch for one canvas: try `docs` in order and keep the first that yields entries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fetch {
    pub canvas: String,
    pub width: u32,
    pub height: u32,
    pub docs: Vec<Doc>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Extracted {
    pub entries: Vec<Entry>,
    pub fetches: Vec<Fetch>,
}

/// Turn one fetched document into entries. `fetch` is the [`Fetch`] it came from
/// (canvas id and size, for targets and scaling OCR coordinates); pass
/// `Fetch { canvas: "", width: 0, height: 0, docs: vec![] }` for a manifest.
pub fn extract(kind: Kind, body: &str, url: &str, fetch: &Fetch) -> Result<Extracted, String> {
    let json = || serde_json::from_str::<serde_json::Value>(body).map_err(|e| format!("{url}: {e}"));
    let mut out = match kind {
        Kind::Manifest => return Ok(presentation::manifest(&json()?)),
        Kind::Annotations => presentation::annotation_page(&json()?, url),
        Kind::Alto => entries(ocr::alto(body, fetch).map_err(|e| format!("{url}: {e}"))?),
        Kind::Hocr => entries(ocr::hocr(body, fetch).map_err(|e| format!("{url}: {e}"))?),
        Kind::Vtt => entries(vtt::cues(body, &fetch.canvas)),
        Kind::Text => entries(plain_text(body, &fetch.canvas)),
    };
    let size = (fetch.width, fetch.height);
    box_whole_canvases(&mut out.entries, |canvas| (canvas == fetch.canvas).then_some(size));
    Ok(out)
}

/// Give entries that target a whole canvas the canvas's full box, `#xywh=0,0,w,h`, where its size
/// is known. Viewers expect a fragment on every hit: Universal Viewer reads the canvas id as the
/// part of the target before `#`, and fails on a hit without one.
pub(crate) fn box_whole_canvases(entries: &mut [Entry], size: impl Fn(&str) -> Option<(u32, u32)>) {
    for e in entries.iter_mut().filter(|e| !e.target.contains('#')) {
        if let Some((w, h)) = size(&e.target).filter(|&(w, h)| w > 0 && h > 0) {
            e.target = format!("{}#xywh=0,0,{w},{h}", e.target);
        }
    }
}

fn entries(entries: Vec<Entry>) -> Extracted {
    Extracted { entries, fetches: vec![] }
}

fn plain_text(body: &str, canvas: &str) -> Vec<Entry> {
    let text = body.trim();
    if text.is_empty() {
        return vec![];
    }
    vec![Entry {
        id: format!("{canvas}/text"),
        canvas: canvas.into(),
        target: canvas.into(),
        text: text.into(),
        words: vec![],
    }]
}
