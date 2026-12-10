//! Pyramidal TIFF: tile compositing against a plain decode, level choice, and
//! bytes fetched per request in ranged mode.

mod common;

use common::{fixture, in_memory, ranged};
use iiif_core::Rect;
use iiif_wasm::source::Source;

/// Share of the file a request may fetch while reads are whole blocks.
const BLOCK_BUDGET: f64 = 1.10;

const FIXTURES: [&str; 2] = ["docks-jpeg.tif", "docks-gray-deflate.tif"];

/// The full-resolution image as one picture, to crop regions from. The `image`
/// crate decodes the deflate fixture independently of our tiling; it can't read
/// JPEG-in-TIFF (YCbCr), so for that one the reference is our own full-image
/// render, which still checks that any region composites the same tiles.
fn reference(name: &str, data: &[u8]) -> image::RgbaImage {
    match image::load_from_memory_with_format(data, image::ImageFormat::Tiff) {
        Ok(img) => img.to_rgba8(),
        Err(_) if name.ends_with("jpeg.tif") => {
            let mut src = Source::from_bytes(data.to_vec(), 40_000_000).unwrap();
            let (w, h) = src.dimensions();
            src.render(Rect { x: 0, y: 0, w, h }, w, h).unwrap()
        }
        Err(e) => panic!("{name}: {e}"),
    }
}

#[test]
fn full_resolution_regions_match_a_plain_decode() {
    for name in FIXTURES {
        let data = fixture(name);
        let want = reference(name, &data);
        let (w, h) = want.dimensions();
        let mut src = Source::from_bytes(data, 40_000_000).unwrap();
        assert_eq!((src.kind(), src.dimensions()), ("tiff", (w, h)), "{name}");
        // One interior tile, a region straddling tile edges, and the bottom-right edge.
        for r in [
            Rect { x: 256, y: 256, w: 128, h: 128 },
            Rect { x: 100, y: 90, w: 300, h: 200 },
            Rect { x: w - 70, y: h - 50, w: 70, h: 50 },
        ] {
            let got = src.render(r, r.w, r.h).unwrap();
            let want = image::imageops::crop_imm(&want, r.x, r.y, r.w, r.h).to_image();
            assert_eq!(got.as_raw(), want.as_raw(), "{name} {r:?}");
        }
    }
}

#[test]
fn levels_follow_the_pyramid() {
    // 3000x2030 halves down to under one 256 tile; 750x508 to under one 128 tile.
    for (name, levels) in [("docks-jpeg.tif", 5), ("docks-gray-deflate.tif", 4)] {
        let src = Source::from_bytes(fixture(name), 40_000_000).unwrap();
        assert_eq!(src.levels(), levels, "{name}");
    }
}

#[test]
fn ranged_output_matches_in_memory_output() {
    for name in FIXTURES {
        let data = fixture(name);
        for params in ["full/188,/0/default.png", "200,150,300,300/150,/0/default.png", "full/max/90/gray.png"] {
            let run = ranged(&data, params);
            assert_eq!(run.status, "ok", "{name} {params}");
            assert_eq!(run.bytes, in_memory(&data, params).1, "{name} {params}");
        }
    }
}

/// TIFF reads are rounded up to 256 KB blocks, so on this 350 KB fixture a
/// request costs about the whole file. These are today's numbers, pinned so a
/// refactor can't make them worse; reading exact ranges should shrink them.
#[test]
fn ranged_requests_stay_within_todays_budgets() {
    let data = fixture("docks-jpeg.tif");
    for (label, params, budget) in [
        ("thumbnail", "full/188,/0/default.jpg", BLOCK_BUDGET),
        ("one tile, full res", "1024,512,256,256/max/0/default.jpg", BLOCK_BUDGET),
    ] {
        let run = ranged(&data, params);
        assert_eq!(run.status, "ok", "{label}");
        let share = run.share(data.len());
        println!("{label}: {} KB ({:.1}%), {} round trips", run.fetched / 1024, share * 100.0, run.round_trips);
        assert!(share <= budget, "{label}: {:.1}% > {:.0}%", share * 100.0, budget * 100.0);
        assert!(run.round_trips <= 4, "{label}: {} round trips", run.round_trips);
    }
}
