//! Search a local manifest from the command line and print the Search 2.0 (or 1.0) response.
//!
//!   curl -s https://glamscribe.com/iiif/items/36025a541fdce226/manifest.json > /tmp/m.json
//!   cargo run -p iiif-search --example search -- /tmp/m.json 'the post'
//!   cargo run -p iiif-search --example search -- /tmp/m.json '"by the post"' --v1
//!   cargo run -p iiif-search --example search -- /tmp/m.json 'som' --terms
//!
//! Text that lives outside the manifest (referenced AnnotationPages, ALTO, hOCR,
//! WebVTT, plain text) is listed on stderr but not fetched. Pass those files
//! after the query as `kind=path` to include them, using the canvas each was
//! listed for, e.g. `alto=/tmp/page1.xml@https://example.org/canvas/1`.

use iiif_search::response::{self, Page};
use iiif_search::{Fetch, Index, Kind, Query, extract};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (Some(path), Some(q)) = (args.first(), args.get(1)) else {
        eprintln!("usage: search <manifest.json> <query> [--v1|--terms] [kind=path@canvas ...]");
        std::process::exit(2);
    };
    let read = |p: &str| std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{p}: {e}"));
    let none = Fetch { canvas: String::new(), width: 0, height: 0, docs: vec![] };
    let out = extract(Kind::Manifest, &read(path), path, &none).expect("manifest");
    let mut entries = out.entries;
    for f in &out.fetches {
        let docs: Vec<String> = f.docs.iter().map(|d| format!("{:?} {}", d.kind, d.url)).collect();
        eprintln!("not fetched, for {}: {}", f.canvas, docs.join(" | "));
    }
    for extra in args[2..].iter().filter(|a| a.contains('=')) {
        let (kind, rest) = extra.split_once('=').unwrap();
        let (file, canvas) = rest.split_once('@').unwrap_or((rest, ""));
        let kind = serde_json::from_value(serde_json::json!(kind)).expect("kind: annotations|alto|hocr|vtt|text");
        let fetch = out.fetches.iter().find(|f| f.canvas == canvas).cloned();
        let fetch = fetch.unwrap_or(Fetch { canvas: canvas.into(), ..none.clone() });
        entries.extend(extract(kind, &read(file), file, &fetch).expect("document").entries);
    }

    let index = Index::new(entries);
    let url = format!("search?q={q}");
    let json = if args.iter().any(|a| a == "--terms") {
        response::autocomplete2(&index.terms(q, 1, 20), &url, &[])
    } else {
        let hits = index.search(&Query::parse(q));
        let page = Page { url: &url, page: 0, ignored: &[] };
        if args.iter().any(|a| a == "--v1") {
            response::search1(&index, &hits, &page)
        } else {
            response::search2(&index, &hits, &page)
        }
    };
    println!("{}", serde_json::to_string_pretty(&json).unwrap());
    eprintln!("{} entries indexed", index.entries.len());
}
