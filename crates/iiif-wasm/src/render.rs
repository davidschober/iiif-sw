//! Steps 3-5 of the IIIF pipeline (rotation, quality, format) applied to an
//! already-extracted and scaled region.

use std::io::Cursor;

use iiif_core::{Format, Plan, Quality};
use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, GrayAlphaImage, GrayImage, ImageFormat, Luma, LumaA, RgbImage, RgbaImage, imageops};

use crate::error::{Error, Result};

const JPEG_QUALITY: u8 = 85;
/// Grey levels above this are white in `bitonal` output.
const BITONAL_THRESHOLD: u8 = 128;

/// An encoded image and its pixel size (after rotation).
pub struct Encoded {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Mirror, rotate, apply the quality and encode an already extracted and scaled region.
pub fn finish(img: RgbaImage, plan: &Plan, has_alpha: bool) -> Result<Encoded> {
    let img = if plan.mirror { imageops::flip_horizontal(&img) } else { img };
    let (img, has_alpha) = rotate(img, plan, has_alpha);
    let (width, height) = img.dimensions();
    let keep_alpha = has_alpha && matches!(plan.format, Format::Png | Format::Webp | Format::Gif | Format::Tif);
    let bytes = encode(apply_quality(img, plan.quality, keep_alpha), plan.format)?;
    Ok(Encoded { bytes, width, height })
}

/// Clockwise rotation. An arbitrary angle leaves transparent corners, so the result has alpha.
fn rotate(img: RgbaImage, plan: &Plan, has_alpha: bool) -> (RgbaImage, bool) {
    if !plan.is_orthogonal_rotation() {
        return (rotate_arbitrary(&img, plan.rotation), true);
    }
    let img = match plan.rotation as u32 {
        90 => imageops::rotate90(&img),
        180 => imageops::rotate180(&img),
        270 => imageops::rotate270(&img),
        _ => img, // 0
    };
    (img, has_alpha)
}

/// Colour, grey or bitonal pixels, with alpha only when the output keeps it
/// (otherwise composited onto white).
fn apply_quality(img: RgbaImage, quality: Quality, keep_alpha: bool) -> DynamicImage {
    let bitonal = match quality {
        Quality::Default | Quality::Color if keep_alpha => return DynamicImage::ImageRgba8(img),
        Quality::Default | Quality::Color => return DynamicImage::ImageRgb8(flatten_rgb(&img)),
        Quality::Gray => false,
        Quality::Bitonal => true,
    };
    let grey = |r: u8, g: u8, b: u8| {
        // Rec. 709 luma.
        let l = (0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32).round() as u8;
        if !bitonal {
            l
        } else if l > BITONAL_THRESHOLD {
            255
        } else {
            0
        }
    };
    let (w, h) = img.dimensions();
    if keep_alpha {
        DynamicImage::ImageLumaA8(GrayAlphaImage::from_fn(w, h, |x, y| {
            let [r, g, b, a] = img.get_pixel(x, y).0;
            LumaA([grey(r, g, b), a])
        }))
    } else {
        let rgb = flatten_rgb(&img);
        DynamicImage::ImageLuma8(GrayImage::from_fn(w, h, |x, y| {
            let [r, g, b] = rgb.get_pixel(x, y).0;
            Luma([grey(r, g, b)])
        }))
    }
}

fn encode(img: DynamicImage, format: Format) -> Result<Vec<u8>> {
    let mut out = Cursor::new(Vec::new());
    match format {
        Format::Jpg => JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY).encode_image(&img)?,
        Format::Png => img.write_to(&mut out, ImageFormat::Png)?,
        Format::Webp => img.write_to(&mut out, ImageFormat::WebP)?,
        Format::Gif => DynamicImage::ImageRgba8(img.into_rgba8()).write_to(&mut out, ImageFormat::Gif)?,
        Format::Tif => img.write_to(&mut out, ImageFormat::Tiff)?,
        Format::Pdf => return Err(Error::Fallback("PDF output is rendered by the server".into())),
    }
    Ok(out.into_inner())
}

/// Composite onto white and drop alpha.
fn flatten_rgb(img: &RgbaImage) -> RgbImage {
    let (w, h) = img.dimensions();
    let mut out = RgbImage::new(w, h);
    for (d, s) in out.pixels_mut().zip(img.pixels()) {
        let a = s.0[3] as u32;
        for c in 0..3 {
            d.0[c] = ((s.0[c] as u32 * a + 255 * (255 - a) + 127) / 255) as u8;
        }
    }
    out
}

/// Clockwise rotation by an arbitrary angle onto an enlarged transparent canvas
/// (bilinear sampling).
fn rotate_arbitrary(src: &RgbaImage, degrees: f64) -> RgbaImage {
    let (w, h) = src.dimensions();
    let t = degrees.to_radians();
    let (sin, cos) = t.sin_cos();
    let nw = ((w as f64 * cos.abs()) + (h as f64 * sin.abs())).round().max(1.0) as u32;
    let nh = ((w as f64 * sin.abs()) + (h as f64 * cos.abs())).round().max(1.0) as u32;
    let (cx, cy) = (w as f64 / 2.0, h as f64 / 2.0);
    let (ncx, ncy) = (nw as f64 / 2.0, nh as f64 / 2.0);
    let mut out = RgbaImage::new(nw, nh);
    let raw = src.as_raw();
    let at = |x: i64, y: i64, c: usize| -> f64 {
        if x < 0 || y < 0 || x >= w as i64 || y >= h as i64 {
            0.0
        } else {
            raw[(y as usize * w as usize + x as usize) * 4 + c] as f64
        }
    };
    for v in 0..nh {
        for u in 0..nw {
            let du = u as f64 + 0.5 - ncx;
            let dv = v as f64 + 0.5 - ncy;
            let x = du * cos + dv * sin + cx - 0.5;
            let y = -du * sin + dv * cos + cy - 0.5;
            if x < -1.0 || y < -1.0 || x > w as f64 || y > h as f64 {
                continue;
            }
            let (x0, y0) = (x.floor() as i64, y.floor() as i64);
            let (fx, fy) = (x - x0 as f64, y - y0 as f64);
            let mut px = [0u8; 4];
            // Premultiplied bilinear so transparent edges don't bleed black.
            let mut acc = [0f64; 4];
            for (dx, dy, wgt) in
                [(0, 0, (1.0 - fx) * (1.0 - fy)), (1, 0, fx * (1.0 - fy)), (0, 1, (1.0 - fx) * fy), (1, 1, fx * fy)]
            {
                let a = at(x0 + dx, y0 + dy, 3);
                for c in 0..3 {
                    acc[c] += at(x0 + dx, y0 + dy, c) * a * wgt;
                }
                acc[3] += a * wgt;
            }
            if acc[3] > 0.0 {
                for c in 0..3 {
                    px[c] = (acc[c] / acc[3]).round().clamp(0.0, 255.0) as u8;
                }
                px[3] = acc[3].round().clamp(0.0, 255.0) as u8;
            }
            out.put_pixel(u, v, image::Rgba(px));
        }
    }
    out
}
