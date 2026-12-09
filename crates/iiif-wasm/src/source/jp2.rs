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

use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use hayro_jpeg2000::{ColorSpace, DecodeSettings, DecoderContext, Image};
use iiif_core::Rect;
use image::RgbaImage;

use crate::error::{Error, Result};
use crate::source::j2k::{self, Index, IndexKind};
use crate::source::raster::Raster;
use crate::source::resize_to;
use crate::store::SharedStore;

/// Decoded JP2 tiles kept per source.
const TILE_CACHE_BYTES: usize = 128 * 1024 * 1024;

fn jerr(e: impl std::fmt::Debug) -> Error {
    Error::Decode(format!("JPEG2000: {e:?}"))
}

/// Number of resolution levels to skip for a request: the largest `r` (up to
/// `max`) whose level still has at least the output's pixels. Level sizes round
/// up, so a 188 px thumbnail of a 3000 px image is level 4 (ceil(3000/16) = 188).
fn reduction(region: Rect, out_w: u32, out_h: u32, max: u32) -> u32 {
    let mut r = 0;
    while r < max.min(31) && down(region.w, r + 1) >= out_w && down(region.h, r + 1) >= out_h {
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
        out.copy_from_slice(&[r_, g, b, a]);
    }
    let img = RgbaImage::from_raw(dw, dh, rgba).ok_or_else(|| Error::Decode("JPEG2000: buffer".into()))?;
    Ok((img, alpha))
}

/// `ceil(v / 2^r)`: where a reference-grid coordinate lands at reduction `r`.
fn down(v: u32, r: u32) -> u32 {
    ((v as u64 + (1u64 << r) - 1) >> r) as u32
}

pub struct Jp2Tiled {
    store: SharedStore,
    ix: Index,
    has_alpha: bool,
    max_pixels: u64,
    cache: HashMap<(u32, u32), Rc<RgbaImage>>,
    order: VecDeque<(u32, u32)>,
    cache_bytes: usize,
}

impl Jp2Tiled {
    /// Index the codestream. Over a sparse store this may return `NeedData`,
    /// or `Whole` when the file has no TLM index.
    pub fn open(store: SharedStore, max_pixels: u64) -> Result<Self> {
        let full = store.borrow().is_full();
        let ix = j2k::index(&mut store.borrow_mut(), full)?;
        Ok(Self {
            store,
            ix,
            has_alpha: false,
            max_pixels,
            cache: HashMap::new(),
            order: VecDeque::new(),
            cache_bytes: 0,
        })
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

    pub fn index_kind(&self) -> IndexKind {
        self.ix.kind
    }

    pub fn set_max_pixels(&mut self, max: u64) {
        self.max_pixels = max;
    }

    fn tile(&mut self, t: u32, r: u32) -> Result<Rc<RgbaImage>> {
        if let Some(img) = self.cache.get(&(t, r)) {
            return Ok(img.clone());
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
        let img = Rc::new(img);
        self.cache_bytes += img.as_raw().len();
        self.cache.insert((t, r), img.clone());
        self.order.push_back((t, r));
        while self.cache_bytes > TILE_CACHE_BYTES && self.order.len() > 1 {
            if let Some(k) = self.order.pop_front() {
                if let Some(old) = self.cache.remove(&k) {
                    self.cache_bytes -= old.as_raw().len();
                }
            }
        }
        Ok(img)
    }

    pub fn render(&mut self, region: Rect, out_w: u32, out_h: u32) -> Result<RgbaImage> {
        let siz = self.ix.siz;
        let r = reduction(region, out_w, out_h, self.ix.levels as u32);
        // Region on the reference grid.
        let gx0 = siz.xo + region.x;
        let gy0 = siz.yo + region.y;
        let gx1 = (gx0 + region.w).min(siz.x);
        let gy1 = (gy0 + region.h).min(siz.y);
        let (tx0, tx1) = ((gx0 - siz.xto) / siz.xt, (gx1 - 1 - siz.xto) / siz.xt);
        let (ty0, ty1) = ((gy0 - siz.yto) / siz.yt, (gy1 - 1 - siz.yto) / siz.yt);
        let across = siz.tiles_across();
        let tiles: Vec<u32> = (ty0..=ty1).flat_map(|ty| (tx0..=tx1).map(move |tx| ty * across + tx)).collect();

        // Canvas: the region at reduction r.
        let cx0 = (gx0 >> r).max(down(siz.xo, r));
        let cy0 = (gy0 >> r).max(down(siz.yo, r));
        let cx1 = down(gx1, r).min(down(siz.x, r)).max(cx0 + 1);
        let cy1 = down(gy1, r).min(down(siz.y, r)).max(cy0 + 1);
        let (cw, ch) = (cx1 - cx0, cy1 - cy0);
        if cw as u64 * ch as u64 > self.max_pixels {
            return Err(Error::Fallback(format!("JPEG2000 region at {cw}x{ch} exceeds the client pixel budget")));
        }
        let decode_scale = if self.ix.palette { 0 } else { r };
        for &t in &tiles {
            let (x0, y0, x1, y1) = siz.tile_rect(t);
            let px = (down(x1, decode_scale) - down(x0, decode_scale)) as u64
                * (down(y1, decode_scale) - down(y0, decode_scale)) as u64;
            if px > self.max_pixels {
                return Err(Error::Fallback(format!(
                    "JPEG2000 tile decode of {px} px exceeds the client pixel budget"
                )));
            }
        }

        // Pass 1: ask for every missing tile-part at once.
        {
            let mut st = self.store.borrow_mut();
            for &t in &tiles {
                if self.cache.contains_key(&(t, r)) {
                    continue;
                }
                for &(o, l) in self.ix.parts_for(t, r) {
                    st.need_bytes(o, l);
                }
            }
            if st.has_missing() {
                return Err(st.take_need());
            }
        }

        // Pass 2: decode and composite.
        let mut canvas = RgbaImage::new(cw, ch);
        for &t in &tiles {
            let img = self.tile(t, r)?;
            let (x0, y0, _, _) = siz.tile_rect(t);
            let (ox, oy) = (down(x0, r), down(y0, r));
            let (iw, ih) = img.dimensions();
            let sx0 = cx0.max(ox);
            let sy0 = cy0.max(oy);
            let sx1 = cx1.min(ox + iw);
            let sy1 = cy1.min(oy + ih);
            if sx0 >= sx1 || sy0 >= sy1 {
                continue;
            }
            let row = ((sx1 - sx0) * 4) as usize;
            let src = img.as_raw();
            let dst: &mut [u8] = &mut canvas;
            for y in sy0..sy1 {
                let s = (((y - oy) * iw + (sx0 - ox)) * 4) as usize;
                let d = (((y - cy0) * cw + (sx0 - cx0)) * 4) as usize;
                dst[d..d + row].copy_from_slice(&src[s..s + row]);
            }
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

    pub fn set_max_pixels(&mut self, max: u64) {
        self.max_pixels = max;
    }

    pub fn render(&mut self, region: Rect, out_w: u32, out_h: u32) -> Result<RgbaImage> {
        let r = reduction(region, out_w, out_h, 31);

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
