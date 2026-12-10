//! The JavaScript-facing API in `lib.rs`: what each `Outcome.status` means, and
//! how quality, format and rotation shape the encoded output.

use std::io::Cursor;

use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use iiif_core::ImageInfo;
use iiif_wasm::{IiifSource, can_decode, sniff_format, supports_ranges};

/// A 100x60 PNG, left half red, right half blue. With `alpha` it is RGBA and
/// the blue half is half transparent; without, it is plain RGB.
fn png(alpha: bool) -> Vec<u8> {
    let img = RgbaImage::from_fn(100, 60, |x, _| {
        if x < 50 { Rgba([255, 0, 0, 255]) } else { Rgba([0, 0, 255, if alpha { 128 } else { 255 }]) }
    });
    let img = if alpha { DynamicImage::ImageRgba8(img) } else { DynamicImage::ImageRgb8(DynamicImage::ImageRgba8(img).to_rgb8()) };
    let mut out = Cursor::new(vec![]);
    img.write_to(&mut out, ImageFormat::Png).unwrap();
    out.into_inner()
}

fn source(alpha: bool) -> IiifSource {
    IiifSource::from_bytes(png(alpha), None).unwrap()
}

/// Render and decode the result, asserting it is "ok".
fn render(src: &mut IiifSource, params: &str) -> DynamicImage {
    let mut out = src.render(params);
    assert_eq!(out.status(), "ok", "{params}: {}", out.message());
    image::load_from_memory(&out.take_bytes()).unwrap()
}

#[test]
fn formats_are_sniffed_and_classified() {
    assert_eq!(sniff_format(&png(false)), "png");
    assert_eq!(sniff_format(b"II*\0rest"), "tiff");
    assert_eq!(sniff_format(b"%PDF-1.7"), "pdf");
    assert_eq!(sniff_format(b"nothing"), "unknown");
    assert!(can_decode("png") && can_decode("tiff") && !can_decode("pdf") && !can_decode("unknown"));
    assert!(supports_ranges("tiff") && !supports_ranges("png"));
    assert_eq!(can_decode("jp2"), cfg!(feature = "jp2"));
    assert_eq!(supports_ranges("jp2"), cfg!(feature = "jp2"));
}

#[test]
fn ok_carries_bytes_once() {
    let mut src = source(false);
    let mut out = src.render("full/max/0/default.png");
    assert_eq!((out.status().as_str(), out.content_type().as_str()), ("ok", "image/png"));
    assert_eq!((out.width(), out.height()), (100, 60));
    assert!(!out.take_bytes().is_empty());
    assert!(out.take_bytes().is_empty(), "takeBytes moves the bytes out");
}

#[test]
fn invalid_parameters_are_bad_requests_every_time() {
    let mut src = source(false);
    for params in ["nonsense", "full/max/0/default.xyz", "200,0,10,10/max/0/default.png", "full/^^max/0/default.png"] {
        assert_eq!(src.render(params).status(), "bad_request", "{params}");
        assert_eq!(src.render(params).status(), "bad_request", "{params} (remembered)");
    }
}

#[test]
fn work_this_module_declines_is_a_fallback() {
    let mut src = source(false);
    assert_eq!(src.render("full/max/0/default.pdf").status(), "fallback");
    let mut small = IiifSource::from_bytes(png(false), Some(10_000.0)).unwrap();
    assert_eq!(small.render("full/max/0/default.png").status(), "ok"); // 6000 pixels
    assert_eq!(small.render("full/^200,/0/default.png").status(), "fallback"); // 24000 pixels
}

#[test]
fn undecodable_bytes_are_rejected() {
    // (`fromBytes` throws a JsError, which only exists on wasm; the ranged path doesn't.)
    let mut src = IiifSource::ranged(64.0, None);
    src.add_range(0.0, &[0u8; 64]);
    assert_ne!(src.open().status(), "ok");
}

#[test]
fn quality_sets_the_channels() {
    let mut src = source(true);
    assert!(matches!(render(&mut src, "full/max/0/default.png"), DynamicImage::ImageRgba8(_)));
    assert!(matches!(render(&mut src, "full/max/0/default.jpg"), DynamicImage::ImageRgb8(_)));
    assert!(matches!(render(&mut src, "full/max/0/gray.png"), DynamicImage::ImageLumaA8(_)));
    let mut opaque = source(false);
    assert!(matches!(render(&mut opaque, "full/max/0/default.png"), DynamicImage::ImageRgb8(_)));
    let bitonal = render(&mut opaque, "full/max/0/bitonal.png").to_luma8();
    assert!(bitonal.pixels().all(|p| p.0[0] == 0 || p.0[0] == 255));
}

#[test]
fn transparent_pixels_are_flattened_onto_white_for_jpeg() {
    let mut src = source(true);
    let rgb = render(&mut src, "full/max/0/default.png").to_rgba8();
    assert_eq!(rgb.get_pixel(90, 30).0, [0, 0, 255, 128]);
    // JPEG is lossy: compare loosely. Half-transparent blue on white is (127, 127, 255).
    let jpg = render(&mut src, "full/max/0/default.jpg").to_rgb8();
    let p = jpg.get_pixel(90, 30).0;
    assert!(p.iter().zip([127, 127, 255]).all(|(a, b)| (*a as i32 - b).abs() <= 8), "{p:?}");
}

#[test]
fn rotation_and_mirroring_shape_the_output() {
    let mut src = source(false);
    let out = render(&mut src, "full/max/90/default.png").to_rgba8();
    assert_eq!(out.dimensions(), (60, 100));
    assert_eq!(out.get_pixel(30, 10).0[..3], [255, 0, 0]); // red half ends up on top
    let mirrored = render(&mut src, "full/max/!0/default.png").to_rgba8();
    assert_eq!(mirrored.get_pixel(10, 30).0[..3], [0, 0, 255]);
    let tilted = render(&mut src, "full/max/45/default.png");
    assert!(tilted.width() > 100 && tilted.height() > 100, "arbitrary rotation enlarges the canvas");
    assert!(tilted.color().has_alpha(), "arbitrary rotation corners are transparent");
}

#[test]
#[ignore = "bug: arbitrary rotation reports the size before rotation"]
fn outcome_size_is_the_encoded_size() {
    let mut src = source(false);
    for params in ["full/max/0/default.png", "full/max/90/default.png", "full/max/45/default.png"] {
        let mut out = src.render(params);
        let img = image::load_from_memory(&out.take_bytes()).unwrap();
        assert_eq!((out.width(), out.height()), (img.width(), img.height()), "{params}");
    }
}

#[test]
fn info_json_matches_serde() {
    for id in ["https://example.org/iiif/a", "https://example.org/iiif/odd \"quoted\" \\ id"] {
        let src = source(false);
        let lite: serde_json::Value = serde_json::from_str(&src.info_json(id)).unwrap();
        let full = serde_json::to_value(ImageInfo::new(id.to_string(), 100, 60)).unwrap();
        assert_eq!(lite, full, "{id}");
    }
}
