//! Edge cases of URL parsing and request planning, pinned before refactoring.

use iiif_core::parser::{parse_region, parse_rotation, parse_size};
use iiif_core::*;

fn image(path: &str) -> ImageRequest {
    match parse_path(path) {
        Ok(IiifPath::Image(r)) => r,
        other => panic!("{path}: {other:?}"),
    }
}

fn size(path: &str, w: u32, h: u32, limits: Limits) -> Result<(u32, u32), PlanError> {
    plan(&image(path), w, h, limits).map(|p| (p.width, p.height))
}

#[test]
fn an_unknown_quality_or_format_is_not_an_image_request() {
    // The tail doesn't look like `{quality}.{format}`, so the whole path is an identifier.
    for path in ["x/full/max/0/default.xyz", "x/full/max/0/fancy.jpg", "x/full/max/0/default"] {
        assert_eq!(parse_path(path), Ok(IiifPath::Base { identifier: path.into() }), "{path}");
    }
}

#[test]
fn short_and_empty_paths() {
    assert!(parse_path("").is_err());
    assert!(parse_path("/").is_err());
    assert!(parse_path("info.json").is_err());
    assert_eq!(parse_path("/x/info.json"), Ok(IiifPath::Info { identifier: "x".into() }));
    assert_eq!(parse_path("x/"), Ok(IiifPath::Base { identifier: "x".into() }));
    assert_eq!(
        parse_path("full/max/0/default.jpg"),
        Ok(IiifPath::Base { identifier: "full/max/0/default.jpg".into() })
    );
}

#[test]
fn a_bad_segment_in_an_image_path_says_which() {
    let msg = |p: &str| parse_path(p).unwrap_err().to_string();
    assert_eq!(msg("x/nope/max/0/default.jpg"), "Invalid region");
    assert_eq!(msg("x/full/nope/0/default.jpg"), "Invalid size");
    assert_eq!(msg("x/full/max/nope/default.jpg"), "Invalid rotation");
}

#[test]
fn format_aliases() {
    assert_eq!(image("x/full/max/0/default.jpeg").format, Format::Jpg);
    assert_eq!(image("x/full/max/0/default.tiff").format, Format::Tif);
}

#[test]
fn numbers_must_be_finite_and_positive() {
    for s in ["pct:0", "pct:-5", "pct:NaN", "pct:inf", "!100,", "!,100", "-5,", "1.5,"] {
        assert_eq!(parse_size(s), None, "{s}");
    }
    for s in ["NaN,0,10,10", "0,0,inf,10", "pct:0,0,-1,10"] {
        assert_eq!(parse_region(s), None, "{s}");
    }
    assert_eq!(parse_rotation("-1"), None);
    assert_eq!(parse_rotation("NaN"), None);
}

#[test]
fn rotation_of_360_is_none() {
    let p = plan(&image("x/full/max/360/default.jpg"), 400, 200, Limits::default()).unwrap();
    assert_eq!(p.rotation, 0.0);
    assert!(p.is_orthogonal_rotation());
    let p = plan(&image("x/full/max/!45.5/default.jpg"), 400, 200, Limits::default()).unwrap();
    assert!(p.mirror && !p.is_orthogonal_rotation());
}

#[test]
fn size_forms() {
    let none = Limits::default();
    assert_eq!(size("x/full/,100/0/default.jpg", 400, 200, none), Ok((200, 100)));
    assert_eq!(size("x/full/100,150/0/default.jpg", 400, 200, none), Ok((100, 150)), "w,h may distort");
    assert!(size("x/full/pct:150/0/default.jpg", 400, 200, none).is_err(), "pct over 100 needs ^");
    assert_eq!(size("x/full/^pct:150/0/default.jpg", 400, 200, none), Ok((600, 300)));
    assert_eq!(size("x/full/!100,100/0/default.jpg", 200, 400, none), Ok((50, 100)), "portrait fits the box");
    assert_eq!(size("x/full/1,/0/default.jpg", 400, 2, none), Ok((1, 1)), "never rounds to zero");
}

#[test]
fn square_on_a_portrait_image() {
    let p = plan(&image("x/square/max/0/default.jpg"), 200, 401, Limits::default()).unwrap();
    assert_eq!(p.region, Rect { x: 0, y: 100, w: 200, h: 200 });
}

#[test]
fn absolute_regions_floor_the_origin_and_round_the_extent() {
    let p = plan(&image("x/10.7,20.2,30.5,40.4/max/0/default.jpg"), 400, 200, Limits::default()).unwrap();
    assert_eq!(p.region, Rect { x: 10, y: 20, w: 31, h: 40 });
}

#[test]
fn limits() {
    let max_h = Limits { max_height: Some(100), ..Default::default() };
    let max_w = Limits { max_width: Some(100), ..Default::default() };
    let area = Limits { max_area: Some(10_000), ..Default::default() };
    assert_eq!(size("x/full/max/0/default.jpg", 400, 200, max_h), Ok((200, 100)));
    assert_eq!(size("x/full/max/0/default.jpg", 400, 400, area), Ok((100, 100)));
    // maxWidth alone also bounds the height.
    assert_eq!(size("x/full/max/0/default.jpg", 200, 400, max_w), Ok((50, 100)));
    assert!(size("x/full/,150/0/default.jpg", 400, 200, max_h).is_err());
    assert!(size("x/full/200,200/0/default.jpg", 400, 400, area).is_err());
    // ^max grows to the limits; without limits it is the region.
    assert_eq!(size("x/full/^max/0/default.jpg", 40, 20, max_w), Ok((100, 50)));
    assert_eq!(size("x/full/^max/0/default.jpg", 40, 20, Limits::default()), Ok((40, 20)));
}

#[test]
fn an_empty_source_is_a_bad_request() {
    assert!(plan(&image("x/full/max/0/default.jpg"), 0, 10, Limits::default()).is_err());
}
