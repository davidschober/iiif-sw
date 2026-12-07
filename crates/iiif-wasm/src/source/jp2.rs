//! JPEG 2000 source (pure-Rust `hayro-jpeg2000`).
//!
//! JP2 has no random tile access in this decoder, but it can skip wavelet
//! resolution levels. We decode the smallest resolution that satisfies a
//! request and keep it as a [`Raster`]. Requests that would need a decode larger
//! than `max_pixels` are handed back to the server.

use std::collections::HashMap;

use hayro_jpeg2000::{ColorSpace, DecodeSettings, DecoderContext, Image};
use image::RgbaImage;
use iiif_core::Rect;

use crate::error::{Error, Result};
use crate::source::raster::Raster;

pub struct Jp2Source {
    data: Vec<u8>,
    width: u32,
    height: u32,
    has_alpha: bool,
    max_pixels: u64,
    /// Decoded rasters keyed by number of skipped resolution levels.
    rasters: HashMap<u32, Raster>,
}

fn jerr(e: impl std::fmt::Debug) -> Error {
    Error::Decode(format!("JPEG2000: {e:?}"))
}

impl Jp2Source {
    pub fn open(data: Vec<u8>, max_pixels: u64) -> Result<Self> {
        let img = Image::new(&data, &DecodeSettings::default()).map_err(jerr)?;
        let (width, height, has_alpha) = (img.width(), img.height(), img.has_alpha());
        drop(img);
        Ok(Self { data, width, height, has_alpha, max_pixels, rasters: HashMap::new() })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn has_alpha(&self) -> bool {
        self.has_alpha
    }

    pub fn set_max_pixels(&mut self, max: u64) {
        self.max_pixels = max;
    }

    pub fn render(&mut self, region: Rect, out_w: u32, out_h: u32) -> Result<RgbaImage> {
        let want = (region.w as f64 / out_w as f64).min(region.h as f64 / out_h as f64).max(1.0);
        let mut r = want.log2().floor() as u32;
        r = r.min(31);

        // Reuse an already-decoded raster with at least the needed resolution.
        if let Some(best) = self.rasters.keys().copied().filter(|k| *k <= r).max() {
            return self.rasters.get_mut(&best).unwrap().render(region, out_w, out_h);
        }

        let tw = (self.width >> r).max(1);
        let th = (self.height >> r).max(1);
        if tw as u64 * th as u64 > self.max_pixels {
            return Err(Error::Fallback(format!(
                "JPEG2000 decode at {tw}x{th} exceeds the client pixel budget"
            )));
        }

        let settings = DecodeSettings { target_resolution: Some((tw, th)), ..Default::default() };
        let img = Image::new(&self.data, &settings).map_err(jerr)?;
        let (dw, dh) = (img.width(), img.height());
        let channels = img.color_space().num_channels() as usize;
        let color = img.color_space().clone();
        let alpha = img.has_alpha();
        let mut ctx = DecoderContext::default();
        let decoded = img.decode(&mut ctx).map_err(jerr)?;
        let raw = decoded.data_u8();
        let stride = channels + alpha as usize;
        let px = (dw as usize) * (dh as usize);
        if raw.len() < px * stride {
            return Err(Error::Decode("JPEG2000: short decode".into()));
        }
        let mut rgba = vec![0u8; px * 4];
        for i in 0..px {
            let s = &raw[i * stride..i * stride + stride];
            let a = if alpha { s[channels] } else { 255 };
            let (r_, g, b) = match (&color, channels) {
                (ColorSpace::CMYK, _) | (_, 4) if channels >= 4 => {
                    let k = 255 - s[3] as u32;
                    (
                        ((255 - s[0] as u32) * k / 255) as u8,
                        ((255 - s[1] as u32) * k / 255) as u8,
                        ((255 - s[2] as u32) * k / 255) as u8,
                    )
                }
                (_, c) if c >= 3 => (s[0], s[1], s[2]),
                _ => (s[0], s[0], s[0]),
            };
            rgba[i * 4..i * 4 + 4].copy_from_slice(&[r_, g, b, a]);
        }
        let raster_img = RgbaImage::from_raw(dw, dh, rgba).ok_or_else(|| Error::Decode("JPEG2000: buffer".into()))?;
        let raster = Raster::with_full_size(raster_img, self.width, self.height);

        // Keep memory bounded: at most two decoded resolutions.
        if self.rasters.len() >= 2 {
            if let Some(&evict) = self.rasters.keys().min() {
                self.rasters.remove(&evict);
            }
        }
        self.rasters.insert(r, raster);
        self.rasters.get_mut(&r).unwrap().render(region, out_w, out_h)
    }
}
