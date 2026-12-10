//! Pyramidal / tiled TIFF source.
//!
//! Only the IFDs, tile offset tables and the tiles intersecting a request are
//! ever read, so a multi-gigabyte pyramidal TIFF can be served from a handful of
//! HTTP Range requests. The pyramid level closest to (but not smaller than) the
//! requested resolution is used, exactly like a server-side IIIF implementation.

use std::collections::HashMap;
use std::rc::Rc;

use iiif_core::Rect;
use image::RgbaImage;
use tiff::decoder::{ChunkType, Decoder, DecodingResult};
use tiff::tags::Tag;
use tiff::{ColorType, TiffError};

use crate::error::{Error, Result};
use crate::source::resize_to;
use crate::source::tiles::{Placed, TileCache, blit, cmyk_to_rgb, level_rect};
use crate::store::{SharedStore, StoreReader, is_miss};

const CHUNK_CACHE_BYTES: usize = 96 * 1024 * 1024;
const MAX_CHUNK_PIXELS: u64 = 64 * 1024 * 1024;
/// IFDs past this are ignored (a pyramid has a dozen at most).
const MAX_IFDS: usize = 64;
/// A pyramid level must keep the base image's aspect ratio within this.
const ASPECT_TOLERANCE: f64 = 0.05;
/// TIFF `Compression` value for JPEG.
const COMPRESSION_JPEG: u16 = 7;
/// Bytes of a JPEG tile read to find its colour model.
const JPEG_HEADER_BYTES: u64 = 4096;

struct Level {
    ifd: usize,
    width: u32,
    height: u32,
    chunk_w: u32,
    chunk_h: u32,
    across: u32,
    color: ColorType,
    offsets: Vec<u64>,
    counts: Vec<u64>,
    palette: Option<Rc<Vec<u16>>>,
    /// JPEG-compressed: the colour model must be read from the JPEG stream
    /// itself (the tiff crate disables libjpeg-style colour conversion).
    jpeg: bool,
    /// PlanarConfiguration 2 (one plane per channel), which we don't read.
    planar: bool,
}

impl Level {
    /// Where chunk `idx`'s bytes are, as (offset, length).
    fn chunk_bytes(&self, idx: u32) -> Option<(u64, u64)> {
        Some((*self.offsets.get(idx as usize)?, *self.counts.get(idx as usize)?))
    }
}

struct Chunk {
    /// Row stride in pixels (tiles may be padded).
    stride: u32,
    rows: u32,
    rgba: Vec<u8>,
}

pub struct TiffSource {
    store: SharedStore,
    levels: Vec<Rc<Level>>,
    decoders: HashMap<usize, Decoder<StoreReader>>,
    /// Decoded chunks keyed by (level, chunk index).
    cache: TileCache<(usize, u32), Chunk>,
    has_alpha: bool,
    /// Per IFD: whether 3-channel JPEG data is YCbCr (true) or RGB (false).
    jpeg_ycbcr: HashMap<usize, bool>,
}

/// Map a tiff error to ours, turning "bytes not loaded yet" into `NeedData`.
fn map_err(store: &SharedStore, e: TiffError) -> Error {
    if matches!(&e, TiffError::IoError(io) if is_miss(io)) {
        return store.borrow_mut().take_need();
    }
    match e {
        TiffError::UnsupportedError(u) => Error::Fallback(format!("TIFF: {u}")),
        TiffError::LimitsExceeded => Error::Fallback("TIFF: limits exceeded".into()),
        other => Error::Decode(format!("TIFF: {other}")),
    }
}

/// Every IFD that is a usable pyramid level, largest first.
fn discover(store: &SharedStore) -> Result<Vec<Level>> {
    let tiff = |e| map_err(store, e);
    let mut dec = Decoder::new(StoreReader::new(store.clone())).map_err(tiff)?;
    let mut levels: Vec<Level> = Vec::new();
    for ifd in 0..=MAX_IFDS {
        if let Some(level) = read_level(&mut dec, ifd).map_err(tiff)? {
            match levels.first() {
                None if !supported(level.color) => {
                    return Err(Error::Fallback(format!("TIFF colour type {:?}", level.color)));
                }
                None if level.planar => return Err(Error::Fallback("planar TIFF".into())),
                None => levels.push(level),
                Some(base) => {
                    let smaller = level.width < levels.last().expect("not empty").width;
                    if smaller && same_aspect(base, &level) && supported(level.color) && !level.planar {
                        levels.push(level);
                    }
                }
            }
        }
        if !dec.more_images() {
            break;
        }
        dec.next_image().map_err(tiff)?;
    }
    if levels.is_empty() {
        return Err(Error::Decode("TIFF has no images".into()));
    }
    Ok(levels)
}

fn same_aspect(a: &Level, b: &Level) -> bool {
    let aspect = |l: &Level| l.width as f64 / l.height as f64;
    ((aspect(b) - aspect(a)) / aspect(a)).abs() < ASPECT_TOLERANCE
}

/// The current IFD as a level, or `None` for masks and colour types the tiff crate can't name.
fn read_level(dec: &mut Decoder<StoreReader>, ifd: usize) -> std::result::Result<Option<Level>, TiffError> {
    // Skip transparency masks (NewSubfileType bit 2).
    let subfile = dec.find_tag_unsigned::<u32>(Tag::NewSubfileType)?.unwrap_or(0);
    if subfile & 4 != 0 {
        return Ok(None);
    }
    let (width, height) = dec.dimensions()?;
    let color = match dec.colortype() {
        Ok(c) => c,
        Err(TiffError::UnsupportedError(_)) => return Ok(None),
        Err(e) => return Err(e),
    };
    let (chunk_w, chunk_h) = dec.chunk_dimensions();
    let (off_tag, cnt_tag) = match dec.get_chunk_type() {
        ChunkType::Tile => (Tag::TileOffsets, Tag::TileByteCounts),
        ChunkType::Strip => (Tag::StripOffsets, Tag::StripByteCounts),
    };
    let palette = if matches!(color, ColorType::Palette(_)) {
        dec.find_tag_unsigned_vec::<u16>(Tag::ColorMap)?.map(Rc::new)
    } else {
        None
    };
    Ok(Some(Level {
        ifd,
        width,
        height,
        chunk_w,
        chunk_h: chunk_h.max(1),
        across: width.div_ceil(chunk_w.max(1)),
        color,
        offsets: dec.find_tag_unsigned_vec::<u64>(off_tag)?.unwrap_or_default(),
        counts: dec.find_tag_unsigned_vec::<u64>(cnt_tag)?.unwrap_or_default(),
        palette,
        jpeg: dec.find_tag_unsigned::<u16>(Tag::Compression)? == Some(COMPRESSION_JPEG),
        planar: dec.find_tag_unsigned::<u16>(Tag::PlanarConfiguration)? == Some(2),
    }))
}

fn supported(color: ColorType) -> bool {
    matches!(
        color,
        ColorType::Gray(1 | 2 | 4 | 8 | 16)
            | ColorType::GrayA(8 | 16)
            | ColorType::RGB(8 | 16)
            | ColorType::RGBA(8 | 16)
            | ColorType::CMYK(8)
            | ColorType::YCbCr(8)
            | ColorType::Palette(8)
    )
}

impl TiffSource {
    /// Walk the IFD chain and record every pyramid level. Returns `NeedData`
    /// while header bytes are still missing.
    pub fn open(store: SharedStore) -> Result<Self> {
        let levels = discover(&store)?;
        let has_alpha = matches!(levels[0].color, ColorType::GrayA(_) | ColorType::RGBA(_));
        Ok(Self {
            store,
            levels: levels.into_iter().map(Rc::new).collect(),
            decoders: HashMap::new(),
            cache: TileCache::new(CHUNK_CACHE_BYTES),
            has_alpha,
            jpeg_ycbcr: HashMap::new(),
        })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        (self.levels[0].width, self.levels[0].height)
    }

    pub fn has_alpha(&self) -> bool {
        self.has_alpha
    }

    pub fn level_count(&self) -> usize {
        self.levels.len()
    }

    pub fn render(&mut self, region: Rect, out_w: u32, out_h: u32) -> Result<RgbaImage> {
        let li = self.level_for(region, out_w, out_h);
        let level = self.levels[li].clone();
        let (fw, fh) = self.dimensions();
        let sx = level.width as f64 / fw as f64;
        let sy = level.height as f64 / fh as f64;
        let r = level_rect(region, sx, sy, level.width, level.height);
        let chunks: Vec<(u32, u32)> = (r.y / level.chunk_h..=(r.y + r.h - 1) / level.chunk_h)
            .flat_map(|cy| (r.x / level.chunk_w..=(r.x + r.w - 1) / level.chunk_w).map(move |cx| (cx, cy)))
            .collect();

        // Pass 1: ask for every missing chunk at once (one round trip).
        let missing = chunks
            .iter()
            .map(|&(cx, cy)| cy * level.across + cx)
            .filter(|&idx| !self.cache.contains(&(li, idx)))
            .filter_map(|idx| level.chunk_bytes(idx));
        self.store.borrow_mut().need_all(missing)?;

        // Pass 2: decode and composite.
        let mut out = RgbaImage::new(r.w, r.h);
        for (cx, cy) in chunks {
            let chunk = self.chunk(li, &level, cy * level.across + cx)?;
            let (x, y) = (cx * level.chunk_w, cy * level.chunk_h);
            let w = chunk.stride.min(level.width - x);
            blit(&mut out, (r.x, r.y), &Placed { rgba: &chunk.rgba, stride: chunk.stride, x, y, w, h: chunk.rows });
        }
        Ok(resize_to(out, out_w, out_h))
    }

    /// The smallest level that still has at least the requested resolution.
    /// Pyramid levels have arbitrary sizes, so compare real scales, with 1% slack
    /// for rounding.
    fn level_for(&self, region: Rect, out_w: u32, out_h: u32) -> usize {
        let want = (region.w as f64 / out_w as f64).min(region.h as f64 / out_h as f64);
        let full_w = self.levels[0].width as f64;
        self.levels.iter().rposition(|l| full_w / l.width as f64 <= want * 1.01).unwrap_or(0)
    }

    fn decoder(&mut self, ifd: usize) -> std::result::Result<&mut Decoder<StoreReader>, TiffError> {
        if !self.decoders.contains_key(&ifd) {
            let mut dec = Decoder::new(StoreReader::new(self.store.clone()))?;
            if ifd > 0 {
                dec.seek_to_image(ifd)?;
            }
            self.decoders.insert(ifd, dec);
        }
        Ok(self.decoders.get_mut(&ifd).unwrap())
    }

    /// Chunk `idx` of level `li`, decoded to RGBA (cached).
    fn chunk(&mut self, li: usize, level: &Level, idx: u32) -> Result<Rc<Chunk>> {
        if let Some(c) = self.cache.get(&(li, idx)) {
            return Ok(c);
        }
        let (dw, dh, data) = self.read_chunk(level, idx)?;
        let ycbcr = match level.color {
            ColorType::YCbCr(_) | ColorType::RGB(_) if level.jpeg => self.jpeg_is_ycbcr(level, idx),
            ColorType::YCbCr(_) => true,
            _ => false,
        };
        let chunk = to_rgba(data, level, dw, dh, ycbcr)?;
        let bytes = chunk.rgba.len();
        Ok(self.cache.insert((li, idx), chunk, bytes))
    }

    /// Decompress chunk `idx`: its data size and samples.
    fn read_chunk(&mut self, level: &Level, idx: u32) -> Result<(u32, u32, DecodingResult)> {
        let store = self.store.clone();
        let dec = self.decoder(level.ifd).map_err(|e| map_err(&store, e))?;
        let (dw, dh) = dec.chunk_data_dimensions(idx);
        if dw as u64 * dh as u64 > MAX_CHUNK_PIXELS {
            return Err(Error::Fallback("TIFF chunk too large".into()));
        }
        match dec.read_chunk(idx) {
            Ok(data) => Ok((dw, dh, data)),
            Err(e) => {
                // The decoder's internal state is unknown after a failed read.
                self.decoders.remove(&level.ifd);
                Err(map_err(&store, e))
            }
        }
    }
}

impl TiffSource {
    /// Decide how libjpeg would interpret a 3-component stream: a JFIF marker
    /// means YCbCr, an Adobe marker's transform flag decides, component ids
    /// 'R','G','B' mean RGB, otherwise YCbCr.
    fn jpeg_is_ycbcr(&mut self, level: &Level, idx: u32) -> bool {
        if let Some(&v) = self.jpeg_ycbcr.get(&level.ifd) {
            return v;
        }
        let fallback = matches!(level.color, ColorType::YCbCr(_));
        let Some((off, len)) = level.chunk_bytes(idx) else {
            return fallback;
        };
        let mut store = self.store.borrow_mut();
        let Some(head) = store.read_bytes(off, len.min(JPEG_HEADER_BYTES)) else {
            // Not loaded (pass 1 fetched it, so this shouldn't happen): don't ask for it.
            store.forget_missing();
            return fallback;
        };
        let v = jpeg_stream_is_ycbcr(&head).unwrap_or(fallback);
        self.jpeg_ycbcr.insert(level.ifd, v);
        v
    }
}

fn jpeg_stream_is_ycbcr(d: &[u8]) -> Option<bool> {
    let mut i = 2; // skip SOI
    let mut jfif = false;
    let mut adobe: Option<u8> = None;
    while i + 4 <= d.len() {
        if d[i] != 0xFF {
            return None;
        }
        let marker = d[i + 1];
        let len = u16::from_be_bytes([d[i + 2], d[i + 3]]) as usize;
        let body = d.get(i + 4..(i + 2 + len).min(d.len()))?;
        match marker {
            0xE0 if body.starts_with(b"JFIF\0") => jfif = true,
            0xEE if body.starts_with(b"Adobe") && body.len() >= 12 => adobe = Some(body[11]),
            0xC0..=0xCF if marker != 0xC4 && marker != 0xC8 && marker != 0xCC => {
                if jfif {
                    return Some(true);
                }
                if let Some(t) = adobe {
                    return Some(t != 0);
                }
                let n = *body.get(5)? as usize;
                if n != 3 {
                    return Some(false);
                }
                let ids = [*body.get(6)?, *body.get(9)?, *body.get(12)?];
                return Some(ids != [b'R', b'G', b'B']);
            }
            0xDA => break,
            _ => {}
        }
        i += 2 + len;
    }
    if jfif { Some(true) } else { adobe.map(|t| t != 0) }
}

/// Decoded TIFF samples as an RGBA chunk.
fn to_rgba(data: DecodingResult, level: &Level, dw: u32, dh: u32, ycbcr: bool) -> Result<Chunk> {
    if let ColorType::Gray(bits @ (1 | 2 | 4)) = level.color {
        let DecodingResult::U8(bytes) = data else {
            return Err(Error::Decode("unexpected sample type".into()));
        };
        return Ok(unpack_gray(&bytes, bits as usize, dw, dh));
    }
    let spp = samples_per_pixel(level.color)?;
    let samples: Vec<u8> = match data {
        DecodingResult::U8(v) => v,
        DecodingResult::U16(v) => v.into_iter().map(|s| (s >> 8) as u8).collect(),
        _ => return Err(Error::Fallback("TIFF sample format".into())),
    };
    let px = samples.len() / spp;
    let (stride, rows) = chunk_shape(px, dw, dh, level)?;
    let rgba = match level.color {
        ColorType::Gray(_) => samples.iter().flat_map(|&g| [g, g, g, 255]).collect(),
        ColorType::GrayA(_) => samples.chunks_exact(2).flat_map(|s| [s[0], s[0], s[0], s[1]]).collect(),
        ColorType::Palette(_) => {
            let pal = level.palette.as_ref().ok_or_else(|| Error::Decode("missing ColorMap".into()))?;
            palette_to_rgba(&samples, pal)
        }
        ColorType::RGB(_) | ColorType::YCbCr(_) if ycbcr => samples.chunks_exact(3).flat_map(ycbcr_to_rgba).collect(),
        ColorType::RGB(_) | ColorType::YCbCr(_) => {
            samples.chunks_exact(3).flat_map(|s| [s[0], s[1], s[2], 255]).collect()
        }
        ColorType::RGBA(_) => {
            let mut rgba = samples;
            rgba.truncate(px * 4);
            rgba
        }
        ColorType::CMYK(_) => samples
            .chunks_exact(4)
            .flat_map(|s| {
                let [r, g, b] = cmyk_to_rgb(s[0], s[1], s[2], s[3]);
                [r, g, b, 255]
            })
            .collect(),
        other => unreachable!("samples_per_pixel accepted {other:?}"),
    };
    Ok(Chunk { stride, rows, rgba })
}

fn samples_per_pixel(color: ColorType) -> Result<usize> {
    Ok(match color {
        ColorType::Gray(_) | ColorType::Palette(_) => 1,
        ColorType::GrayA(_) => 2,
        ColorType::RGB(_) | ColorType::YCbCr(_) => 3,
        ColorType::RGBA(_) | ColorType::CMYK(_) => 4,
        _ => return Err(Error::Fallback(format!("TIFF colour type {color:?}"))),
    })
}

/// Row stride and row count of a decoded chunk of `px` pixels: the data size
/// (`dw`x`dh`), the full (padded) tile size, or whole rows of `dw`.
fn chunk_shape(px: usize, dw: u32, dh: u32, level: &Level) -> Result<(u32, u32)> {
    if px == (dw * dh) as usize {
        Ok((dw, dh))
    } else if px == (level.chunk_w * level.chunk_h) as usize {
        Ok((level.chunk_w, level.chunk_h))
    } else if px >= (dw * dh) as usize && px % dw as usize == 0 {
        Ok((dw, (px / dw as usize) as u32))
    } else {
        Err(Error::Decode(format!("TIFF chunk size mismatch ({px} px for {dw}x{dh})")))
    }
}

/// 1, 2 or 4-bit grey: rows are packed and byte aligned.
fn unpack_gray(bytes: &[u8], bits: usize, dw: u32, dh: u32) -> Chunk {
    let row_bytes = (dw as usize * bits).div_ceil(8);
    let rows = (bytes.len() / row_bytes.max(1)).min(dh as usize) as u32;
    let max = ((1u32 << bits) - 1) as f32;
    let mut rgba = Vec::with_capacity(dw as usize * rows as usize * 4);
    for row in bytes.chunks_exact(row_bytes.max(1)).take(rows as usize) {
        for x in 0..dw as usize {
            let bit = x * bits;
            let v = (row[bit / 8] >> (8 - bits - bit % 8)) as u32 & ((1 << bits) - 1);
            let g = (v as f32 / max * 255.0).round() as u8;
            rgba.extend_from_slice(&[g, g, g, 255]);
        }
    }
    Chunk { stride: dw, rows, rgba }
}

/// 8-bit indices into a TIFF ColorMap (all reds, then greens, then blues, 16 bits each).
fn palette_to_rgba(indices: &[u8], pal: &[u16]) -> Vec<u8> {
    let n = pal.len() / 3;
    indices
        .iter()
        .flat_map(|&ix| {
            let ix = (ix as usize).min(n.saturating_sub(1));
            [(pal[ix] >> 8) as u8, (pal[n + ix] >> 8) as u8, (pal[2 * n + ix] >> 8) as u8, 255]
        })
        .collect()
}

/// JPEG's YCbCr (full range, BT.601) to RGBA.
fn ycbcr_to_rgba(s: &[u8]) -> [u8; 4] {
    let (y, cb, cr) = (s[0] as f32, s[1] as f32 - 128.0, s[2] as f32 - 128.0);
    let px = |v: f32| v.round().clamp(0.0, 255.0) as u8;
    [px(y + 1.402 * cr), px(y - 0.344_136 * cb - 0.714_136 * cr), px(y + 1.772 * cb), 255]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sub_byte_gray_is_unpacked_and_scaled() {
        // 2-bit, 3 pixels per row (one byte, padded): values 0, 1, 3.
        let c = unpack_gray(&[0b00_01_11_00, 0b11_11_11_00], 2, 3, 2);
        let g: Vec<u8> = c.rgba.chunks(4).map(|p| p[0]).collect();
        assert_eq!((c.stride, c.rows), (3, 2));
        assert_eq!(g, [0, 85, 255, 255, 255, 255]);
    }

    #[test]
    fn palette_indices_pick_the_high_byte_of_each_channel() {
        // Two entries: reds [0x1000, 0xFF00], greens [0x2000, 0x0000], blues [0x3000, 0x8000].
        let pal = [0x1000, 0xFF00, 0x2000, 0x0000, 0x3000, 0x8000];
        assert_eq!(palette_to_rgba(&[1, 0, 9], &pal), [0xFF, 0, 0x80, 255, 0x10, 0x20, 0x30, 255, 0xFF, 0, 0x80, 255]);
    }

    #[test]
    fn ycbcr_greys_and_primaries() {
        assert_eq!(ycbcr_to_rgba(&[128, 128, 128]), [128, 128, 128, 255]);
        assert_eq!(ycbcr_to_rgba(&[76, 85, 255]), [254, 0, 0, 255]);
    }
}
