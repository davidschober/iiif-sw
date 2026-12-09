//! A fully decoded image with lazily-built 2x mip levels, so that low-zoom tiles
//! of a big JPEG/PNG don't have to be resampled from full resolution every time.

use iiif_core::Rect;
use image::{RgbaImage, imageops};

use crate::error::Result;
use crate::source::resize_to;

pub struct Raster {
    levels: Vec<RgbaImage>,
    full_w: u32,
    full_h: u32,
    /// Source pixels per level-0 pixel (a power of two for reduced JP2 decodes).
    base_scale: f64,
}

impl Raster {
    pub fn new(img: RgbaImage) -> Self {
        let (full_w, full_h) = img.dimensions();
        Self { levels: vec![img], full_w, full_h, base_scale: 1.0 }
    }

    /// A reduced-resolution decode of a `full_w`x`full_h` source, where each
    /// pixel covers `scale` source pixels (JP2: `2^r`, with level sizes rounded up).
    pub fn with_scale(img: RgbaImage, full_w: u32, full_h: u32, scale: f64) -> Self {
        Self { levels: vec![img], full_w, full_h, base_scale: scale }
    }

    pub fn full_dimensions(&self) -> (u32, u32) {
        (self.full_w, self.full_h)
    }

    pub fn bytes(&self) -> usize {
        self.levels.iter().map(|l| l.as_raw().len()).sum()
    }

    fn level(&mut self, k: usize) -> &RgbaImage {
        while self.levels.len() <= k {
            let prev = self.levels.last().unwrap();
            let (w, h) = prev.dimensions();
            if w <= 1 && h <= 1 {
                break;
            }
            let next = halve(prev);
            self.levels.push(next);
        }
        let k = k.min(self.levels.len() - 1);
        &self.levels[k]
    }

    /// Extract `region` (in full-source coordinates) scaled to `out_w`x`out_h`.
    pub fn render(&mut self, region: Rect, out_w: u32, out_h: u32) -> Result<RgbaImage> {
        let base_scale = self.base_scale;
        let want = (region.w as f64 / out_w as f64).min(region.h as f64 / out_h as f64);
        let rel = (want / base_scale).max(1.0);
        let k = rel.log2().floor().max(0.0) as usize;
        self.level(k);
        let k = k.min(self.levels.len() - 1);
        let lvl = &self.levels[k];
        let (lw, lh) = lvl.dimensions();
        // Level pixel i covers source pixels [i * s, (i + 1) * s) (halving rounds up).
        let sx = 1.0 / (base_scale * (1u64 << k) as f64);
        let sy = sx;
        let x0 = ((region.x as f64 * sx).floor() as u32).min(lw - 1);
        let y0 = ((region.y as f64 * sy).floor() as u32).min(lh - 1);
        let x1 = (((region.x + region.w) as f64 * sx).ceil() as u32).clamp(x0 + 1, lw);
        let y1 = (((region.y + region.h) as f64 * sy).ceil() as u32).clamp(y0 + 1, lh);
        let crop = imageops::crop_imm(lvl, x0, y0, x1 - x0, y1 - y0).to_image();
        Ok(resize_to(crop, out_w, out_h))
    }
}

/// 2x2 box-filter downsample.
pub fn halve(src: &RgbaImage) -> RgbaImage {
    let (w, h) = src.dimensions();
    let nw = w.div_ceil(2).max(1);
    let nh = h.div_ceil(2).max(1);
    let mut out = RgbaImage::new(nw, nh);
    let s = src.as_raw();
    let stride = w as usize * 4;
    for y in 0..nh {
        let y0 = (y * 2) as usize;
        let y1 = ((y * 2 + 1).min(h - 1)) as usize;
        for x in 0..nw {
            let x0 = (x * 2) as usize;
            let x1 = ((x * 2 + 1).min(w - 1)) as usize;
            let mut px = [0u8; 4];
            for (c, p) in px.iter_mut().enumerate() {
                let sum = s[y0 * stride + x0 * 4 + c] as u32
                    + s[y0 * stride + x1 * 4 + c] as u32
                    + s[y1 * stride + x0 * 4 + c] as u32
                    + s[y1 * stride + x1 * 4 + c] as u32;
                *p = ((sum + 2) / 4) as u8;
            }
            out.put_pixel(x, y, image::Rgba(px));
        }
    }
    out
}
