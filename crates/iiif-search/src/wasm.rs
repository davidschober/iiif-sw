//! JavaScript bindings for the Service Worker (`--features wasm`).
//!
//! JSON strings in and out: the worker parses `extract` results to collect
//! entries and further fetches, caches the entries as JSON, and builds one
//! `Searcher` per manifest from them.

use wasm_bindgen::prelude::*;

use crate::response::{self, Page};
use crate::{Fetch, Index, Kind, Query};

/// `extract(kind, body, url, fetch)` → `{"entries": [...], "fetches": [...]}`.
/// `kind` is manifest|annotations|alto|hocr|vtt|text; `fetch` is the JSON of the
/// fetch the document came from, or "" for a manifest.
#[wasm_bindgen]
pub fn extract(kind: &str, body: &str, url: &str, fetch: &str) -> Result<String, JsError> {
    let kind: Kind =
        serde_json::from_value(serde_json::json!(kind)).map_err(|_| JsError::new(&format!("kind {kind}")))?;
    let fetch: Fetch = match fetch {
        "" => Fetch { canvas: String::new(), width: 0, height: 0, docs: vec![] },
        f => serde_json::from_str(f).map_err(|e| JsError::new(&format!("fetch: {e}")))?,
    };
    let out = crate::extract(kind, body, url, &fetch).map_err(|e| JsError::new(&e))?;
    Ok(serde_json::to_string(&out)?)
}

/// Autocomplete suggestions per response.
const TERMS: usize = 20;

/// The entries of one manifest, ready to answer searches.
#[wasm_bindgen]
pub struct Searcher(Index);

#[wasm_bindgen]
impl Searcher {
    /// From the JSON array of entries collected from `extract` results.
    #[wasm_bindgen(constructor)]
    pub fn new(entries: &str) -> Result<Searcher, JsError> {
        Ok(Searcher(Index::new(serde_json::from_str(entries)?)))
    }

    #[wasm_bindgen(getter)]
    pub fn size(&self) -> usize {
        self.0.entries.len()
    }

    /// A Search `version` (1 or 2) response page. `url` is the request URL without `page`;
    /// `ignored` lists request parameters this engine does not support.
    pub fn search(&self, version: u8, q: &str, url: &str, page: usize, ignored: Vec<String>) -> String {
        let hits = self.0.search(&Query::parse(q));
        let page = Page { url, page, ignored: &ignored };
        let out = match version {
            1 => response::search1(&self.0, &hits, &page),
            _ => response::search2(&self.0, &hits, &page),
        };
        out.to_string()
    }

    /// An autocomplete `version` (1 or 2) response: up to 20 terms seen at least `min` times.
    /// `search_id` is the search service id (Search 1.0 terms link to their searches).
    pub fn autocomplete(
        &self,
        version: u8,
        q: &str,
        url: &str,
        search_id: &str,
        min: usize,
        ignored: Vec<String>,
    ) -> String {
        let terms = self.0.terms(q, min, TERMS);
        let out = match version {
            1 => response::autocomplete1(&terms, url, search_id),
            _ => response::autocomplete2(&terms, url, &ignored),
        };
        out.to_string()
    }
}
