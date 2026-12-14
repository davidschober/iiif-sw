//! IIIF Content Search 2.0 and 1.0 responses (search and autocomplete).
//!
//! Shapes follow the specs, and match what glamscribe.com's server returns, so viewers see no difference.

use serde_json::{Value, json};

use crate::{Hit, Index};

pub const SEARCH2_CONTEXT: &str = "http://iiif.io/api/search/2/context.json";
pub const SEARCH1_CONTEXT: &str = "http://iiif.io/api/search/1/context.json";
const PRESENTATION2_CONTEXT: &str = "http://iiif.io/api/presentation/2/context.json";

/// Hits per response page.
pub const PER_PAGE: usize = 500;

/// One response page: `url` is the request URL without its `page` parameter.
pub struct Page<'a> {
    pub url: &'a str,
    pub page: usize,
    /// Request parameters this engine does not support (Search 2.0 `ignored`).
    pub ignored: &'a [String],
}

impl Page<'_> {
    fn url_of(&self, page: usize) -> String {
        match page {
            0 => self.url.to_string(),
            n => format!("{}{}page={n}", self.url, if self.url.contains('?') { '&' } else { '?' }),
        }
    }

    /// (this page's hits, start index, last page number)
    fn slice<'h>(&self, hits: &'h [Hit]) -> (&'h [Hit], usize, usize) {
        let last = hits.len().saturating_sub(1) / PER_PAGE;
        let start = (self.page.min(last) * PER_PAGE).min(hits.len());
        (&hits[start..(start + PER_PAGE).min(hits.len())], start, last)
    }
}

fn hit_id(index: &Index, hit: &Hit) -> String {
    format!("{}/match/{}", index.entries[hit.entry].id, hit.start)
}

/// Search 2.0: an AnnotationPage of hit annotations, plus `contextualizing` TextQuoteSelector annotations.
pub fn search2(index: &Index, hits: &[Hit], page: &Page) -> Value {
    let (items, start, last) = page.slice(hits);
    let (mut results, mut quotes) = (vec![], vec![]);
    for hit in items {
        let id = hit_id(index, hit);
        let (prefix, exact, suffix) = index.context(hit);
        quotes.push(json!({
            "id": format!("{id}/hit"),
            "type": "Annotation",
            "motivation": "contextualizing",
            "target": {
                "type": "SpecificResource",
                "source": { "id": id, "type": "Annotation" },
                "selector": [{ "type": "TextQuoteSelector", "prefix": prefix, "exact": exact, "suffix": suffix }]
            }
        }));
        results.push(json!({
            "id": id,
            "type": "Annotation",
            "motivation": "supplementing",
            "body": { "type": "TextualBody", "value": exact, "format": "text/plain" },
            "target": index.target(hit)
        }));
    }
    let current = page.page.min(last);
    let page_ref = |n: usize| json!({ "id": page.url_of(n), "type": "AnnotationPage" });
    let mut out = json!({
        "@context": SEARCH2_CONTEXT,
        "id": page.url_of(current),
        "type": "AnnotationPage",
        "startIndex": start,
        "partOf": {
            "id": page.url,
            "type": "AnnotationCollection",
            "total": hits.len(),
            "first": page_ref(0),
            "last": page_ref(last)
        },
        "items": results,
        "annotations": [{ "type": "AnnotationPage", "items": quotes }]
    });
    if current < last {
        out["next"] = page_ref(current + 1);
    }
    if current > 0 {
        out["prev"] = page_ref(current - 1);
    }
    if !page.ignored.is_empty() {
        out["ignored"] = json!(page.ignored);
    }
    out
}

/// Search 1.0: an `sc:AnnotationList` of resources plus `search:Hit`s with before/after context.
pub fn search1(index: &Index, hits: &[Hit], page: &Page) -> Value {
    let (items, start, last) = page.slice(hits);
    let (mut resources, mut search_hits) = (vec![], vec![]);
    for hit in items {
        let id = hit_id(index, hit);
        let (before, exact, after) = index.context(hit);
        resources.push(json!({
            "@id": id,
            "@type": "oa:Annotation",
            "motivation": "sc:painting",
            "resource": { "@type": "cnt:ContentAsText", "chars": exact },
            "on": index.target(hit)
        }));
        search_hits.push(json!({
            "@type": "search:Hit",
            "annotations": [id],
            "match": exact,
            "before": before,
            "after": after
        }));
    }
    let current = page.page.min(last);
    let mut out = json!({
        "@context": [PRESENTATION2_CONTEXT, SEARCH1_CONTEXT],
        "@id": page.url_of(current),
        "@type": "sc:AnnotationList",
        "startIndex": start,
        "within": { "@type": "sc:Layer", "total": hits.len(), "first": page.url_of(0), "last": page.url_of(last) },
        "resources": resources,
        "hits": search_hits
    });
    if current < last {
        out["next"] = json!(page.url_of(current + 1));
    }
    if current > 0 {
        out["prev"] = json!(page.url_of(current - 1));
    }
    if !page.ignored.is_empty() {
        out["within"]["ignored"] = json!(page.ignored); // Search 1.0 reports it in `within`
    }
    out
}

/// Autocomplete 2.0: a TermPage.
pub fn autocomplete2(terms: &[(String, usize)], url: &str, ignored: &[String]) -> Value {
    let items: Vec<Value> = terms.iter().map(|(value, total)| json!({ "value": value, "total": total })).collect();
    let mut out = json!({ "@context": SEARCH2_CONTEXT, "id": url, "type": "TermPage", "items": items });
    if !ignored.is_empty() {
        out["ignored"] = json!(ignored);
    }
    out
}

/// Autocomplete 1.0: a `search:TermList`, each term linking to its search (`search_id` is the search service id).
pub fn autocomplete1(terms: &[(String, usize)], url: &str, search_id: &str) -> Value {
    let terms: Vec<Value> = terms
        .iter()
        .map(|(term, count)| json!({ "match": term, "url": format!("{search_id}?q={}", encode(term)), "count": count }))
        .collect();
    json!({ "@context": SEARCH1_CONTEXT, "@id": url, "@type": "search:TermList", "terms": terms })
}

/// Percent-encode a query value.
fn encode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}
