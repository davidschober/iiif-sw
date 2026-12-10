//! JPEG 2000 sources (pure-Rust `hayro-jpeg2000`).
//!
//! [`Jp2Tiled`] is the normal path. It indexes the codestream's tile-parts
//! ([`super::j2k`]), fetches only the tiles a request covers, and only their
//! tile-parts up to the needed resolution when the file is split that way. It
//! decodes each JP2 tile on its own (SIZ rewritten to that tile) and stitches
//! the tiles together. It works over a sparse store (HTTP Range requests) or a
//! whole in-memory file.
//!
//! [`Jp2Source`] decodes the whole image at the smallest wavelet resolution that
//! satisfies a request. It is the fallback for codestreams the index can't
//! handle (PPM headers, subsampled components...).

use std::collections::HashMap;
use std::rc::Rc;

use hayro_jpeg2000::{ColorSpace, DecodeSettings, DecoderContext, Image};
use iiif_core::Rect;
use image::RgbaImage;

use crate::error::{Error, Result};
use crate::source::j2k::{self, Index};
use crate::source::raster::Raster;
use crate::source::resize_to;
use crate::source::tiles::{Placed, TileCache, blit, cmyk_to_rgb};
use crate::store::{self, SharedStore, Store};

/// Decoded JP2 tiles kept per source.
const TILE_CACHE_BYTES: usize = 128 * 1024 * 1024;
/// More resolution levels than a codestream can have (COD allows 32).
const MAX_REDUCTION: u32 = 31;

fn jerr(e: impl std::fmt::Debug) -> Error {
    Error::Decode(format!("JPEG2000: {e:?}"))
}

/// Number of resolution levels to skip for a request: the largest `r` (up to
/// `max`) whose level still has at least the output's pixels. Level sizes round
/// up, so a 188 px thumbnail of a 3000 px image is level 4 (ceil(3000/16) = 188).
fn reduction(region: Rect, out_w: u32, out_h: u32, max: u32) -> u32 {
    let mut r = 0;
    while r < max.min(MAX_REDUCTION) && down(region.w, r + 1) >= out_w && down(region.h, r + 1) >= out_h {
        r += 1;
    }
    r
}

/// Decode `data` skipping `r` resolution levels, as RGBA, plus whether it has alpha.
fn decode_rgba(data: &[u8], r: u32, full_w: u32, full_h: u32) -> Result<(RgbaImage, bool)> {
    let target = ((full_w >> r).max(1), (full_h >> r).max(1));
    let settings = DecodeSettings { target_resolution: (r > 0).then_some(target), ..Default::default() };
    let img = Image::new(data, &settings).map_err(jerr)?;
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
    for (i, out) in rgba.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let s = &raw[i * stride..i * stride + stride];
        let a = if alpha { s[channels] } else { 255 };
        let (r_, g, b) = match (&color, channels) {
            (ColorSpace::CMYK, _) | (_, 4) if channels >= 4 => {
                let [r_, g, b] = cmyk_to_rgb(s[0], s[1], s[2], s[3]);
                (r_, g, b)
            }
            (_, c) if c >= 3 => (s[0], s[1], s[2]),
            _ => (s[0], s[0], s[0]),
        };
        out.copy_from_slice(&[r_, g, b, a]);
    }
    let img = RgbaImage::from_raw(dw, dh, rgba).ok_or_else(|| Error::Decode("JPEG2000: buffer".into()))?;
    Ok((img, alpha))
}

/// `ceil(v / 2^r)`: where a reference-grid coordinate lands at reduction `r`.
fn down(v: u32, r: u32) -> u32 {
    ((v as u64 + (1u64 << r) - 1) >> r) as u32
}

/// A JPEG 2000 source: tile by tile when the codestream can be indexed, else whole.
pub enum Jp2 {
    Tiled(Jp2Tiled),
    Whole(Jp2Source),
}

impl Jp2 {
    /// Open a complete in-memory file.
    pub fn from_bytes(data: Vec<u8>, max_pixels: u64) -> Result<Self> {
        let shared = store::shared(Store::Full(data));
        match Jp2Tiled::open(shared.clone(), max_pixels) {
            Ok(t) => Ok(Jp2::Tiled(t)),
            Err(_) => Ok(Jp2::Whole(Jp2Source::open(store::into_bytes(shared)?, max_pixels)?)),
        }
    }

    pub fn dimensions(&self) -> (u32, u32) {
        match self {
            Jp2::Tiled(j) => j.dimensions(),
            Jp2::Whole(j) => j.dimensions(),
        }
    }

    pub fn has_alpha(&self) -> bool {
        match self {
            Jp2::Tiled(j) => j.has_alpha(),
            Jp2::Whole(j) => j.has_alpha(),
        }
    }

    pub fn levels(&self) -> usize {
        match self {
            Jp2::Tiled(j) => j.levels(),
            Jp2::Whole(_) => 1,
        }
    }

    pub fn set_max_pixels(&mut self, max: u64) {
        match self {
            Jp2::Tiled(j) => j.max_pixels = max,
            Jp2::Whole(j) => j.max_pixels = max,
        }
    }

    pub fn render(&mut self, region: Rect, out_w: u32, out_h: u32) -> Result<RgbaImage> {
        match self {
            Jp2::Tiled(j) => j.render(region, out_w, out_h),
            Jp2::Whole(j) => j.render(region, out_w, out_h),
        }
    }
}

pub struct Jp2Tiled {
    store: SharedStore,
    ix: Index,
    has_alpha: bool,
    max_pixels: u64,
    /// Decoded tiles keyed by (tile, reduction).
    cache: TileCache<(u32, u32), RgbaImage>,
}

impl Jp2Tiled {
    /// Index the codestream. Over a sparse store this may return `NeedData`,
    /// or `Whole` when the file has no TLM index.
    pub fn open(store: SharedStore, max_pixels: u64) -> Result<Self> {
        let full = store.borrow().is_full();
        let ix = j2k::index(&mut store.borrow_mut(), full)?;
        Ok(Self { store, ix, has_alpha: false, max_pixels, cache: TileCache::new(TILE_CACHE_BYTES) })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.ix.siz.width(), self.ix.siz.height())
    }

    /// Known after the first tile is decoded (hayro can't read the header alone).
    pub fn has_alpha(&self) -> bool {
        self.has_alpha
    }

    pub fn levels(&self) -> usize {
        self.ix.levels as usize + 1
    }

    /// Each tile is decoded whole (palette images at full resolution), so each must fit the budget.
    fn check_tile_budget(&self, tiles: &[u32], r: u32) -> Result<()> {
        let r = if self.ix.palette { 0 } else { r };
        for &t in tiles {
            let (x0, y0, x1, y1) = self.ix.siz.tile_rect(t);
            let px = (down(x1, r) - down(x0, r)) as u64 * (down(y1, r) - down(y0, r)) as u64;
            if px > self.max_pixels {
                return Err(Error::Fallback(format!(
                    "JPEG2000 tile decode of {px} px exceeds the client pixel budget"
                )));
            }
        }
        Ok(())
    }

    fn tile(&mut self, t: u32, r: u32) -> Result<Rc<RgbaImage>> {
        if let Some(img) = self.cache.get(&(t, r)) {
            return Ok(img);
        }
        let parts: Vec<Vec<u8>> = {
            let mut st = self.store.borrow_mut();
            let mut v = Vec::new();
            for &(o, l) in self.ix.parts_for(t, r) {
                v.push(st.read_bytes(o, l).ok_or_else(|| st.take_need())?);
            }
            v
        };
        let (x0, y0, x1, y1) = self.ix.siz.tile_rect(t);
        let file = self.ix.tile_file(t, &parts)?;
        // A palette image is always decoded at full resolution (hayro ignores
        // the target), then resized.
        let (mut img, alpha) = decode_rgba(&file, if self.ix.palette { 0 } else { r }, x1 - x0, y1 - y0)?;
        self.has_alpha = alpha;
        let want = (down(x1, r) - down(x0, r), down(y1, r) - down(y0, r));
        if img.dimensions() != want {
            img = resize_to(img, want.0.max(1), want.1.max(1));
        }
        let bytes = img.as_raw().len();
        Ok(self.cache.insert((t, r), img, bytes))
    }

    pub fn render(&mut self, region: Rect, out_w: u32, out_h: u32) -> Result<RgbaImage> {
        let siz = self.ix.siz;
        let r = reduction(region, out_w, out_h, self.ix.levels as u32);
        // Region on the reference grid, and the tiles it touches.
        let gx0 = siz.xo + region.x;
        let gy0 = siz.yo + region.y;
        let gx1 = (gx0 + region.w).min(siz.x);
        let gy1 = (gy0 + region.h).min(siz.y);
        let tiles = siz.tiles_in(gx0, gy0, gx1, gy1);

        // Canvas: the region at reduction r.
        let cx0 = (gx0 >> r).max(down(siz.xo, r));
        let cy0 = (gy0 >> r).max(down(siz.yo, r));
        let cx1 = down(gx1, r).min(down(siz.x, r)).max(cx0 + 1);
        let cy1 = down(gy1, r).min(down(siz.y, r)).max(cy0 + 1);
        let (cw, ch) = (cx1 - cx0, cy1 - cy0);
        if cw as u64 * ch as u64 > self.max_pixels {
            return Err(Error::Fallback(format!("JPEG2000 region at {cw}x{ch} exceeds the client pixel budget")));
        }
        self.check_tile_budget(&tiles, r)?;

        // Pass 1: ask for every missing tile-part at once (one round trip).
        let missing = tiles
            .iter()
            .filter(|&&t| !self.cache.contains(&(t, r)))
            .flat_map(|&t| self.ix.parts_for(t, r).iter().copied());
        self.store.borrow_mut().need_all(missing)?;

        // Pass 2: decode and composite.
        let mut canvas = RgbaImage::new(cw, ch);
        for &t in &tiles {
            let img = self.tile(t, r)?;
            let (x0, y0, _, _) = siz.tile_rect(t);
            let (w, h) = img.dimensions();
            let placed = Placed { rgba: img.as_raw(), stride: w, x: down(x0, r), y: down(y0, r), w, h };
            blit(&mut canvas, (cx0, cy0), &placed);
        }
        Ok(resize_to(canvas, out_w, out_h))
    }
}

/// Whole-image decode: the fallback when the codestream can't be indexed.
pub struct Jp2Source {
    data: Vec<u8>,
    width: u32,
    height: u32,
    has_alpha: bool,
    max_pixels: u64,
    /// Decoded rasters keyed by number of skipped resolution levels.
    rasters: HashMap<u32, Raster>,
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

    pub fn render(&mut self, region: Rect, out_w: u32, out_h: u32) -> Result<RgbaImage> {
        let r = reduction(region, out_w, out_h, MAX_REDUCTION);

        // Reuse an already-decoded raster with at least the needed resolution.
        if let Some(best) = self.rasters.keys().copied().filter(|k| *k <= r).max() {
            return self.rasters.get_mut(&best).unwrap().render(region, out_w, out_h);
        }

        // Level sizes round up (ceil(2030/4) = 508), which also bounds the budget.
        let (tw, th) = (down(self.width, r), down(self.height, r));
        if tw as u64 * th as u64 > self.max_pixels {
            return Err(Error::Fallback(format!("JPEG2000 decode at {tw}x{th} exceeds the client pixel budget")));
        }
        let (img, _) = decode_rgba(&self.data, r, self.width, self.height)?;
        // hayro may skip fewer levels than asked (it caps at the codestream's
        // level count); the scale is whatever it produced, in powers of two.
        let skipped = (self.width as f64 / img.width() as f64).log2().round().max(0.0) as u32;
        let raster = Raster::with_scale(img, self.width, self.height, (1u64 << skipped) as f64);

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
