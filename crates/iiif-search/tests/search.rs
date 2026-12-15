use iiif_search::response::{self, PER_PAGE, Page};
use iiif_search::{Doc, Entry, Extracted, Fetch, Index, Kind, Query, extract};
use serde_json::{Value, json};

const CANVAS: &str = "https://glamscribe.com/iiif/items/36025a541fdce226/canvas/0";
const SEARCH: &str = "https://glamscribe.com/iiif/items/36025a541fdce226/search/2";

fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
}

fn manifest(m: &Value) -> Extracted {
    extract(Kind::Manifest, &m.to_string(), "m", &no_fetch()).unwrap()
}

fn no_fetch() -> Fetch {
    Fetch { canvas: String::new(), width: 0, height: 0, docs: vec![] }
}

fn glam_canvas() -> Fetch {
    Fetch { canvas: CANVAS.into(), width: 5855, height: 8848, docs: vec![] }
}

fn glamscribe() -> Index {
    let out = extract(Kind::Manifest, &fixture("glamscribe-manifest.json"), "m", &no_fetch()).unwrap();
    assert!(out.fetches.is_empty(), "inline annotations: nothing else to fetch");
    Index::new(out.entries)
}

/// (matched text, target) for each hit.
fn find(index: &Index, q: &str) -> Vec<(String, String)> {
    let hits = index.search(&Query::parse(q));
    hits.iter().map(|h| (index.context(h).1, index.target(h))).collect()
}

#[test]
fn glamscribe_manifest_inline_annotations() {
    let index = glamscribe();
    // label + 5 metadata values + canvas label + 9 annotations
    assert_eq!(index.entries.len(), 16);
    assert_eq!(find(&index, "bearer"), vec![("bearer".into(), format!("{CANVAS}#xywh=1007,257,3864,1088"))]);
    let hit = index.search(&Query::parse("bearer"))[0];
    assert_eq!(
        index.context(&hit),
        ("Please to let the ".into(), "bearer".into(), ", Mr Minnocks have a copy of the".into())
    );
}

#[test]
fn prefix_case_and_accents() {
    let index = glamscribe();
    // Unquoted terms match word starts, in metadata too (a hit on the whole canvas: its full box).
    let whole = format!("{CANVAS}#xywh=0,0,5855,8848");
    assert_eq!(find(&index, "CORRESP"), vec![("correspondence".into(), whole)]);
    let index = Index::new(vec![entry("Le Café de Paris")]);
    assert_eq!(find(&index, "cafe").len(), 1);
    assert_eq!(find(&index, "CAFÉ").len(), 1);
}

#[test]
fn every_term_must_appear_on_the_canvas() {
    let index = glamscribe();
    // In different annotations, on the same canvas: both are hits.
    let hits = find(&index, "bearer receipt");
    assert_eq!(hits.iter().map(|h| h.0.as_str()).collect::<Vec<_>>(), ["bearer", "receipt"]);
    assert!(find(&index, "bearer zebra").is_empty());
}

#[test]
fn quoted_phrases_match_whole_words() {
    let index = glamscribe();
    assert_eq!(find(&index, r#""the post""#).len(), 1);
    assert_eq!(find(&index, r#""by the Post""#)[0].0, "by the Post");
    assert!(find(&index, r#""the pos""#).is_empty());
    // Across a line break inside one annotation.
    assert_eq!(find(&index, r#""copy of the additional report""#).len(), 1);
    // A term with punctuation is a phrase of its words: "Maldon's" -> maldon, s.
    assert_eq!(find(&index, "maldon's")[0].0, "Maldon's");
}

#[test]
fn alto_word_boxes() {
    let out = extract(Kind::Alto, &fixture("glamscribe-alto.xml"), "alto", &glam_canvas()).unwrap();
    assert_eq!(out.entries[0].text, "Please to let the bearer, Mr");
    let index = Index::new(out.entries);
    assert_eq!(find(&index, "minnocks"), vec![("Minnocks".into(), format!("{CANVAS}#xywh=1007,529,1145,272"))]);
    // A phrase spans its words' boxes.
    assert_eq!(find(&index, r#""let the""#)[0].1, format!("{CANVAS}#xywh=2387,257,966,272"));
}

#[test]
fn alto_scales_to_the_canvas() {
    let half = Fetch { width: 5855 / 2 + 1, height: 8848 / 2, ..glam_canvas() };
    let index = Index::new(extract(Kind::Alto, &fixture("glamscribe-alto.xml"), "alto", &half).unwrap().entries);
    assert_eq!(find(&index, "minnocks")[0].1, format!("{CANVAS}#xywh=504,265,573,136"));
}

#[test]
fn hocr_paragraphs_without_words() {
    let out = extract(Kind::Hocr, &fixture("glamscribe-hocr.html"), "hocr", &glam_canvas()).unwrap();
    assert_eq!(out.entries.len(), 9);
    let index = Index::new(out.entries);
    assert_eq!(find(&index, "hertfordshire")[0].1, format!("{CANVAS}#xywh=1792,3619,2646,752"));
    assert!(
        index.entries[3].text.starts_with("Sir J. Steuart incloses a draft\nfor Miss. Hunt & requests"),
        "entities decoded"
    );
    assert_eq!(find(&index, r#""james' place""#).len(), 1);
}

#[test]
fn hocr_lines_and_words_in_plain_html() {
    // HTML, not XHTML: unclosed <br> and <meta>, &nbsp;.
    let html = r#"<html><head><meta charset="utf-8"></head><body>
      <div class="ocr_page" title="bbox 0 0 1000 2000">
        <p class="ocr_par" title="bbox 10 10 900 100">
          <span class="ocr_line" id="line_1" title="bbox 10 10 900 50">
            <span class="ocrx_word" title="bbox 10 10 100 50; x_wconf 90">Salt</span>
            <span class="ocrx_word" title="bbox 120 10 300 50">&amp;&nbsp;pepper</span>
          </span><br>
          <span class="ocr_line" id="line_2" title="bbox 10 60 900 100"><span class="ocrx_word" title="bbox 10 60 200 100">Mustard</span></span>
        </p></div></body></html>"#;
    let fetch = Fetch { canvas: "c".into(), width: 500, height: 1000, docs: vec![] };
    let out = extract(Kind::Hocr, html, "h", &fetch).unwrap();
    let texts: Vec<&str> = out.entries.iter().map(|e| e.text.as_str()).collect();
    assert_eq!(texts, ["Salt & pepper", "Mustard"]);
    let index = Index::new(out.entries);
    assert_eq!(find(&index, "pepper")[0].1, "c#xywh=60,5,90,20");
    assert_eq!(find(&index, "mustard")[0].1, "c#xywh=5,30,95,20");
}

#[test]
fn canvases_without_annotations_fall_back_in_order() {
    let m = json!({
        "id": "m", "type": "Manifest",
        "items": [{
            "id": "c1", "type": "Canvas", "width": 100, "height": 200,
            "rendering": [{ "id": "c1.txt", "type": "Text", "format": "text/plain" }],
            "seeAlso": [
                { "id": "c1.hocr", "type": "Dataset", "format": "text/vnd.hocr+html" },
                { "id": "c1.alto", "type": "Dataset", "profile": "http://www.loc.gov/standards/alto/ns-v4#" }
            ]
        }, {
            "id": "c2", "type": "Canvas",
            "annotations": [{ "id": "c2-page.json", "type": "AnnotationPage" }],
            "seeAlso": [{ "id": "c2.alto", "type": "Dataset", "format": "application/alto+xml" }]
        }]
    });
    let out = manifest(&m);
    let doc = |url: &str, kind| Doc { url: url.into(), kind };
    assert_eq!(
        out.fetches,
        vec![
            Fetch {
                canvas: "c1".into(),
                width: 100,
                height: 200,
                docs: vec![doc("c1.alto", Kind::Alto), doc("c1.hocr", Kind::Hocr), doc("c1.txt", Kind::Text)]
            },
            // Referenced annotations win over ALTO.
            Fetch { canvas: "c2".into(), width: 0, height: 0, docs: vec![doc("c2-page.json", Kind::Annotations)] },
        ]
    );
    let text = extract(Kind::Text, "  Plain page text \n", "c1.txt", &out.fetches[0]).unwrap();
    assert_eq!(text.entries[0].target, "c1#xywh=0,0,100,200", "whole canvas: its full box");
}

#[test]
fn every_hit_targets_a_fragment() {
    // Universal Viewer takes the canvas id from the part of a hit's target before '#'.
    let index = glamscribe();
    for q in ["item", "corresp", "getty", "the"] {
        let hits = index.search(&Query::parse(q));
        assert!(!hits.is_empty(), "{q}");
        assert!(hits.iter().all(|h| index.target(h).contains("#xywh=")), "{q}: label, metadata and annotations alike");
    }
    // A canvas of unknown size keeps its bare id: there's no box to give.
    let m = json!({"items": [{"id": "c", "type": "Canvas", "label": {"en": ["Plate"]}}]});
    assert_eq!(manifest(&m).entries[0].target, "c");
}

#[test]
fn annotation_pages_any_motivation_and_body_shape() {
    let page = json!({
        "id": "p", "type": "AnnotationPage",
        "items": [
            { "id": "a1", "type": "Annotation", "motivation": "commenting",
              "body": { "type": "TextualBody", "format": "text/html", "value": "<p>A <b>bold</b> remark</p>" },
              "target": { "type": "SpecificResource", "source": { "id": "c1", "type": "Canvas" },
                          "selector": { "type": "FragmentSelector", "value": "xywh=1,2,3,4" } } },
            { "id": "a2", "type": "Annotation", "motivation": "tagging",
              "body": { "type": "Choice", "items": [
                  { "type": "TextualBody", "language": "en", "value": "ship" },
                  { "type": "TextualBody", "language": "fr", "value": "navire" } ] },
              "target": ["c2#xywh=5,6,7,8"] },
            { "id": "a3", "type": "Annotation", "motivation": "painting",
              "body": { "id": "pic.jpg", "type": "Image" }, "target": "c3" }
        ]
    });
    let out = extract(Kind::Annotations, &page.to_string(), "p", &no_fetch()).unwrap();
    let index = Index::new(out.entries);
    assert_eq!(index.entries.len(), 2, "image bodies have no text");
    assert_eq!(find(&index, "bold"), vec![("bold".into(), "c1#xywh=1,2,3,4".into())]);
    assert_eq!(find(&index, "navire"), vec![("navire".into(), "c2#xywh=5,6,7,8".into())]);
}

#[test]
fn webvtt_for_av_canvases() {
    let m = json!({
        "id": "m", "type": "Manifest",
        "items": [{
            "id": "av", "type": "Canvas", "duration": 60,
            "annotations": [{ "id": "av/page", "type": "AnnotationPage", "items": [{
                "id": "av/captions", "type": "Annotation", "motivation": "supplementing",
                "body": { "id": "captions.vtt", "type": "Text", "format": "text/vtt" }, "target": "av"
            }] }]
        }]
    });
    let out = manifest(&m);
    assert_eq!(out.fetches[0].docs, vec![Doc { url: "captions.vtt".into(), kind: Kind::Vtt }]);
    let vtt = "WEBVTT\n\n1\n00:00:01.500 --> 00:00:04.000\n<v Narrator>The harbour at dawn.\n\n00:01:02.000 --> 00:01:05.250 align:start\nNets are <i>mended</i>.\n";
    let index = Index::new(extract(Kind::Vtt, vtt, "captions.vtt", &out.fetches[0]).unwrap().entries);
    assert_eq!(find(&index, "harbour"), vec![("harbour".into(), "av#t=1.5,4".into())]);
    assert_eq!(find(&index, "mended"), vec![("mended".into(), "av#t=62,65.25".into())]);
}

#[test]
fn search2_response() {
    let index = glamscribe();
    let hits = index.search(&Query::parse("bearer"));
    let url = format!("{SEARCH}?q=bearer");
    let ignored = vec!["motivation".to_string()];
    let r = response::search2(&index, &hits, &Page { url: &url, page: 0, ignored: &ignored });
    assert_eq!(r["@context"], response::SEARCH2_CONTEXT);
    assert_eq!(r["type"], "AnnotationPage");
    assert_eq!(r["partOf"]["total"], 1);
    assert_eq!(r["ignored"], json!(["motivation"]));
    assert!(r.get("next").is_none());
    let item = &r["items"][0];
    let id = format!("{CANVAS}/annotation/r2/match/18");
    assert_eq!(item["id"], id);
    assert_eq!(item["motivation"], "supplementing");
    assert_eq!(item["target"], format!("{CANVAS}#xywh=1007,257,3864,1088"));
    let quote = &r["annotations"][0]["items"][0];
    assert_eq!(quote["motivation"], "contextualizing");
    assert_eq!(quote["target"]["source"]["id"], id);
    assert_eq!(quote["target"]["selector"][0]["exact"], "bearer");
}

#[test]
fn search1_response() {
    let index = glamscribe();
    let hits = index.search(&Query::parse("bearer"));
    let url = format!("{SEARCH}?q=bearer");
    let ignored = vec!["user".to_string()];
    let r = response::search1(&index, &hits, &Page { url: &url, page: 0, ignored: &ignored });
    assert_eq!(r["@type"], "sc:AnnotationList");
    assert_eq!(r["within"]["ignored"], json!(["user"]));
    assert_eq!(r["within"]["total"], 1);
    assert_eq!(r["resources"][0]["on"], format!("{CANVAS}#xywh=1007,257,3864,1088"));
    assert_eq!(r["resources"][0]["resource"]["chars"], "bearer");
    assert_eq!(r["hits"][0]["annotations"][0], r["resources"][0]["@id"]);
    assert_eq!(r["hits"][0]["before"], "Please to let the ");
}

#[test]
fn paging() {
    let index = Index::new((0..PER_PAGE + 3).map(|i| Entry { id: format!("e{i}"), ..entry("word") }).collect());
    let hits = index.search(&Query::parse("word"));
    let r = response::search2(&index, &hits, &Page { url: "s?q=word", page: 0, ignored: &[] });
    assert_eq!(r["items"].as_array().unwrap().len(), PER_PAGE);
    assert_eq!(r["next"]["id"], "s?q=word&page=1");
    assert_eq!(r["partOf"]["last"]["id"], "s?q=word&page=1");
    let r = response::search2(&index, &hits, &Page { url: "s?q=word", page: 1, ignored: &[] });
    assert_eq!(r["startIndex"], PER_PAGE);
    assert_eq!(r["items"].as_array().unwrap().len(), 3);
    assert_eq!(r["prev"]["id"], "s?q=word");
    let r = response::search1(&index, &hits, &Page { url: "s?q=word", page: 1, ignored: &[] });
    assert_eq!(r["prev"], "s?q=word");
    assert_eq!(r["within"]["total"], PER_PAGE + 3);
}

#[test]
fn autocomplete() {
    let index = Index::new(vec![entry("Sombe sombe Sombre some"), entry("Société")]);
    let terms = index.terms("john som", 1, 10);
    assert_eq!(terms, vec![("sombe".to_string(), 2), ("sombre".into(), 1), ("some".into(), 1)]);
    assert_eq!(index.terms("soci", 1, 10), vec![("société".to_string(), 1)], "accent-insensitive, shown as written");
    assert_eq!(index.terms("som", 2, 10).len(), 1, "min count");
    let r = response::autocomplete2(&terms, "auto?q=som", &[]);
    assert_eq!(r["type"], "TermPage");
    assert_eq!(r["items"][0], json!({ "value": "sombe", "total": 2 }));
    let r = response::autocomplete1(&index.terms("soci", 1, 10), "auto?q=soci", SEARCH);
    assert_eq!(r["terms"][0]["url"], format!("{SEARCH}?q=soci%C3%A9t%C3%A9"));
}

#[test]
fn entries_round_trip_for_the_cache() {
    let out = extract(Kind::Alto, &fixture("glamscribe-alto.xml"), "alto", &glam_canvas()).unwrap();
    let json = serde_json::to_string(&out.entries).unwrap();
    assert_eq!(serde_json::from_str::<Vec<Entry>>(&json).unwrap(), out.entries);
}

#[test]
fn empty_and_odd_queries() {
    let index = glamscribe();
    assert!(Query::parse("  \"\" ,, ").is_empty());
    assert!(find(&index, r#""unclosed quote"#).is_empty());
    assert_eq!(find(&index, r#""Wm. Sombe"#).len(), 2, "an unclosed quote still reads as a phrase");
}

fn entry(text: &str) -> Entry {
    Entry { id: "e".into(), canvas: "c".into(), target: "c".into(), text: text.into(), words: vec![] }
}

fn line(id: &str, canvas: &str, xywh: &str, text: &str) -> Entry {
    let target = format!("{canvas}#xywh={xywh}");
    Entry { id: id.into(), canvas: canvas.into(), target, text: text.into(), words: vec![] }
}

#[test]
fn words_broken_inside_an_entry_are_joined() {
    let index = Index::new(vec![entry("the ele-\nphants came; a well-\nknown, ¬ not a break")]);
    assert_eq!(find(&index, "elephants"), vec![("elephants".into(), "c".into())]);
    assert_eq!(find(&index, "wellknown").len(), 1);
    assert!(find(&index, "phants").is_empty(), "the second half isn't a word of its own");
    // A hyphen within a line is not a break: "well" and "known" stay separate words elsewhere.
    let index = Index::new(vec![entry("a well-known man")]);
    assert_eq!(find(&index, "known").len(), 1);
    // An uppercase continuation is a compound or a new name, not a broken word.
    let index = Index::new(vec![entry("Anglo-\nSaxon")]);
    assert_eq!(find(&index, "saxon").len(), 1);
}

#[test]
fn words_broken_across_lines_are_joined() {
    let index = Index::new(vec![
        line("l1", "p1", "10,100,500,40", "where the ele¬"),
        line("l2", "p1", "12,150,480,40", "phants were seen"),
        line("l3", "p1", "10,200,500,40", "Anglo-"),
        line("l4", "p1", "10,250,500,40", "Saxon"),
        line("l5", "p1", "10,300,500,40", "a hyphen at page end-"),
        line("l6", "p2", "10,100,500,40", "of p2"),
    ]);
    let hits = index.search(&Query::parse("elephants"));
    assert_eq!(hits.len(), 1);
    assert_eq!(index.target(&hits[0]), "p1#xywh=10,100,500,90", "covers both line pieces");
    assert_eq!(index.context(&hits[0]), ("where the ".into(), "elephants".into(), " were seen".into()));
    assert!(find(&index, "phants").is_empty());
    assert_eq!(find(&index, r#""the elephants were""#).len(), 0, "phrases don't cross entries");
    assert_eq!(find(&index, "saxon").len(), 1, "uppercase continuation isn't joined");
    assert_eq!(find(&index, "of").len(), 1, "no join across canvases");
    let terms = index.terms("eleph", 1, 5);
    assert_eq!(terms, vec![("elephants".to_string(), 1)]);
}

#[test]
fn alto_hyp_elements_join_broken_words() {
    let alto = r#"<alto><Layout><Page WIDTH="1000" HEIGHT="1000"><PrintSpace><TextBlock>
      <TextLine><String CONTENT="the" HPOS="10" VPOS="10" WIDTH="30" HEIGHT="10"/><SP/>
        <String CONTENT="ele" HPOS="50" VPOS="10" WIDTH="30" HEIGHT="10"/><HYP CONTENT="¬"/></TextLine>
      <TextLine><String CONTENT="phants" HPOS="10" VPOS="30" WIDTH="60" HEIGHT="10"/></TextLine>
    </TextBlock></PrintSpace></Page></Layout></alto>"#;
    let fetch = Fetch { canvas: "c".into(), width: 1000, height: 1000, docs: vec![] };
    let index = Index::new(extract(Kind::Alto, alto, "a", &fetch).unwrap().entries);
    assert_eq!(index.entries[0].text, "the ele¬");
    assert_eq!(find(&index, "elephants"), vec![("elephants".into(), "c#xywh=10,10,70,30".into())]);
}
