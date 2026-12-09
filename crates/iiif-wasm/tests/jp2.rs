//! JPEG 2000: tile-by-tile decoding against a full decode, and bytes fetched
//! per request in ranged mode (the budgets of `web/examples/jp2.html`).
#![cfg(feature = "jp2")]

use hayro_jpeg2000::{DecodeSettings, DecoderContext, Image};
use iiif_core::Rect;
use iiif_wasm::IiifSource;
use iiif_wasm::source::Source;
use iiif_wasm::source::jp2::Jp2Source;

fn fixture(name: &str) -> Vec<u8> {
    let p = format!("{}/../../web/examples/fixtures/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read(&p).unwrap_or_else(|e| panic!("{p}: {e}"))
}

/// Full-resolution RGB decode with hayro, no tiling involved.
fn reference(data: &[u8]) -> (u32, u32, Vec<u8>) {
    let img = Image::new(data, &DecodeSettings::default()).unwrap();
    let (w, h) = (img.width(), img.height());
    let mut ctx = DecoderContext::default();
    (w, h, img.decode(&mut ctx).unwrap().data_u8().to_vec())
}

fn mean_diff(a: &[u8], b: &[u8]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| (*x as i32 - *y as i32).abs() as f64).sum::<f64>() / a.len() as f64
}

#[test]
fn full_resolution_tiles_match_a_full_decode_exactly() {
    for name in ["docks-tlm.jp2", "docks-vips.jp2"] {
        let data = fixture(name);
        let (w, _, rgb) = reference(&data);
        let mut src = Source::from_bytes(data, 40_000_000).unwrap();
        assert_eq!(src.mode(), "tiled", "{name}");
        // Interior 2x2 tiles, a region straddling tile edges, and the bottom-right edge tile.
        for r in [
            Rect { x: 1024, y: 512, w: 1024, h: 1024 },
            Rect { x: 300, y: 400, w: 700, h: 300 },
            Rect { x: 2560, y: 1536, w: 440, h: 494 },
        ] {
            let out = src.render(r, r.w, r.h).unwrap();
            for y in 0..r.h {
                for x in 0..r.w {
                    let p = out.get_pixel(x, y).0;
                    let i = (((r.y + y) * w + r.x + x) * 3) as usize;
                    assert_eq!(&p[..3], &rgb[i..i + 3], "{name} {r:?} at {x},{y}");
                }
            }
        }
    }
}

#[test]
fn reduced_renders_agree_with_the_whole_image_path() {
    let data = fixture("docks-tlm.jp2");
    let mut tiled = Source::from_bytes(data.clone(), 40_000_000).unwrap();
    let mut whole = Jp2Source::open(data, 40_000_000).unwrap();
    for (r, ow, oh) in [
        (Rect { x: 0, y: 0, w: 3000, h: 2030 }, 188, 127),
        (Rect { x: 0, y: 0, w: 3000, h: 2030 }, 750, 508),
        (Rect { x: 1024, y: 1024, w: 1024, h: 1006 }, 256, 252),
        (Rect { x: 2048, y: 0, w: 952, h: 1024 }, 476, 512),
    ] {
        let a = tiled.render(r, ow, oh).unwrap();
        let b = whole.render(r, ow, oh).unwrap();
        let d = mean_diff(a.as_raw(), b.as_raw());
        assert!(d < 1.0, "{r:?} -> {ow}x{oh}: mean |diff| {d:.2}");
    }
}

struct Run {
    status: String,
    fetched: usize,
    requests: usize,
    round_trips: usize,
}

/// Drive a ranged source the way `web/sw.js` does: a first read, then exactly
/// the blocks and byte ranges each outcome asks for.
fn ranged(data: &[u8], first: usize, params: &str) -> Run {
    let bs = iiif_wasm::block_size() as usize;
    let mut src = IiifSource::ranged(data.len() as f64, None);
    let n = first.min(data.len());
    src.add_range(0.0, &data[..n]);
    let mut run = Run { status: String::new(), fetched: n, requests: 1, round_trips: 1 };
    for _ in 0..64 {
        let out = if params.is_empty() { src.open() } else { src.render(params) };
        if out.status() != "need" {
            run.status = out.status();
            return run;
        }
        run.round_trips += 1;
        for b in out.blocks() {
            let (s, e) = (b as usize * bs, ((b as usize + 1) * bs).min(data.len()));
            src.add_blocks(b, &data[s..e]);
            run.fetched += e - s;
            run.requests += 1;
        }
        for pair in out.ranges().chunks(2) {
            let (s, e) = (pair[0] as usize, (pair[1] as usize).min(data.len()));
            src.add_range(pair[0], &data[s..e]);
            run.fetched += e - s;
            run.requests += 1;
        }
    }
    panic!("too many round trips");
}

const FIRST_READ: usize = 32 * 1024;

#[test]
fn ranged_requests_stay_within_the_demo_budgets() {
    let data = fixture("docks-tlm.jp2");
    let size = data.len() as f64;
    for (label, params, budget) in [
        ("thumbnail", "full/188,/0/default.jpg", 0.10),
        ("one tile, full res", "1024,512,512,512/max/0/default.jpg", 0.10),
        ("2x2 tiles, full res", "1024,512,1024,1024/max/0/default.jpg", 0.25),
        ("quarter size", "full/750,/0/default.jpg", 0.50),
    ] {
        let run = ranged(&data, FIRST_READ, params);
        assert_eq!(run.status, "ok", "{label}");
        let share = run.fetched as f64 / size;
        println!(
            "{label}: {} KB ({:.1}%), {} requests, {} round trips",
            run.fetched / 1024,
            share * 100.0,
            run.requests,
            run.round_trips
        );
        assert!(share <= budget, "{label}: {:.1}% > {:.0}%", share * 100.0, budget * 100.0);
        assert!(run.round_trips <= 3, "{label}: {} round trips", run.round_trips);
    }
}

#[test]
fn ranged_output_matches_in_memory_output() {
    let data = fixture("docks-tlm.jp2");
    let mut whole = IiifSource::from_bytes(data.clone(), None).unwrap();
    for params in ["full/188,/0/default.png", "1000,700,600,600/300,/0/default.png"] {
        let mut src = IiifSource::ranged(data.len() as f64, None);
        src.add_range(0.0, &data[..FIRST_READ]);
        let mut out = loop {
            let o = src.render(params);
            if o.status() != "need" {
                break o;
            }
            for pair in o.ranges().chunks(2) {
                src.add_range(pair[0], &data[pair[0] as usize..pair[1] as usize]);
            }
        };
        assert_eq!(out.status(), "ok");
        assert_eq!(out.take_bytes(), whole.render(params).take_bytes(), "{params}");
    }
}

#[test]
fn jp2_without_tlm_asks_for_the_whole_file() {
    let data = fixture("docks-vips.jp2");
    let run = ranged(&data, FIRST_READ, "");
    assert_eq!(run.status, "whole");
}
