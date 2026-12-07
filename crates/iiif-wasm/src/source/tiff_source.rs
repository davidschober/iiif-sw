//! Pyramidal / tiled TIFF source.
//!
//! Only the IFDs, tile offset tables and the tiles intersecting a request are
//! ever read, so a multi-gigabyte pyramidal TIFF can be served from a handful of
//! HTTP Range requests. The pyramid level closest to (but not smaller than) the
//! requested resolution is used, exactly like a server-side IIIF implementation.

use std::collections::{HashMap, VecDeque};
use std::rc::Rc;

use image::RgbaImage;
use iiif_core::Rect;
use tiff::decoder::{ChunkType, Decoder, DecodingResult};
use tiff::tags::Tag;
use tiff::{ColorType, TiffError};

use crate::error::{Error, Result};
use crate::source::resize_to;
use crate::store::{NEED_DATA, SharedStore, StoreReader};

const CHUNK_CACHE_BYTES: usize = 96 * 1024 * 1024;
const MAX_CHUNK_PIXELS: u64 = 64 * 1024 * 1024;

#[derive(Debug, Clone)]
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
}

struct Chunk {
    /// Row stride in pixels (tiles may be padded).
    stride: u32,
    rows: u32,
    rgba: Vec<u8>,
}

pub struct TiffSource {
    store: SharedStore,
    levels: Vec<Level>,
    decoders: HashMap<usize, Decoder<StoreReader>>,
    cache: HashMap<(usize, u32), Rc<Chunk>>,
    cache_order: VecDeque<(usize, u32)>,
    cache_bytes: usize,
    has_alpha: bool,
    /// Per IFD: whether 3-channel JPEG data is YCbCr (true) or RGB (false).
    jpeg_ycbcr: HashMap<usize, bool>,
}

/// Map a tiff error to ours, turning "block not loaded" into `NeedData`.
fn map_err(store: &SharedStore, e: TiffError) -> Error {
    let need = matches!(&e, TiffError::IoError(io) if io.to_string() == NEED_DATA);
    if need || store.borrow().has_missing() {
        return Error::NeedData(store.borrow_mut().take_missing());
    }
    match e {
        TiffError::UnsupportedError(u) => Error::Fallback(format!("TIFF: {u}")),
        TiffError::LimitsExceeded => Error::Fallback("TIFF: limits exceeded".into()),
        other => Error::Decode(format!("TIFF: {other}")),
    }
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
    /// while header blocks are still missing.
    pub fn open(store: SharedStore) -> Result<Self> {
        let levels = Self::discover(&store).map_err(|e| map_err(&store, e))?;
        let levels = match levels {
            Ok(l) => l,
            Err(e) => return Err(e),
        };
        let has_alpha = matches!(levels[0].color, ColorType::GrayA(_) | ColorType::RGBA(_));
        Ok(Self {
            store,
            levels,
            decoders: HashMap::new(),
            cache: HashMap::new(),
            cache_order: VecDeque::new(),
            cache_bytes: 0,
            has_alpha,
            jpeg_ycbcr: HashMap::new(),
        })
    }

    #[allow(clippy::type_complexity)]
    fn discover(store: &SharedStore) -> std::result::Result<Result<Vec<Level>>, TiffError> {
        let mut dec = Decoder::new(StoreReader::new(store.clone()))?;
        let mut levels: Vec<Level> = Vec::new();
        let mut ifd = 0usize;
        loop {
            if let Some(level) = Self::read_level(&mut dec, ifd)? {
                let accept = match levels.first() {
                    None => true,
                    Some(base) => {
                        let prev = levels.last().unwrap();
                        let base_aspect = base.width as f64 / base.height as f64;
                        let aspect = level.width as f64 / level.height as f64;
                        level.width < prev.width && ((aspect - base_aspect) / base_aspect).abs() < 0.05
                    }
                };
                if levels.is_empty() {
                    if !supported(level.color) {
                        return Ok(Err(Error::Fallback(format!("TIFF colour type {:?}", level.color))));
                    }
                    if dec.find_tag_unsigned::<u16>(Tag::PlanarConfiguration)? == Some(2) {
                        return Ok(Err(Error::Fallback("planar TIFF".into())));
                    }
                }
                if accept
                    && supported(level.color)
                    && dec.find_tag_unsigned::<u16>(Tag::PlanarConfiguration)? != Some(2)
                {
                    levels.push(level);
                }
            }
            if !dec.more_images() {
                break;
            }
            dec.next_image()?;
            ifd += 1;
            if ifd > 64 {
                break;
            }
        }
        if levels.is_empty() {
            return Ok(Err(Error::Decode("TIFF has no images".into())));
        }
        Ok(Ok(levels))
    }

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
        let offsets = dec.find_tag_unsigned_vec::<u64>(off_tag)?.unwrap_or_default();
        let counts = dec.find_tag_unsigned_vec::<u64>(cnt_tag)?.unwrap_or_default();
        let palette = if matches!(color, ColorType::Palette(_)) {
            dec.find_tag_unsigned_vec::<u16>(Tag::ColorMap)?.map(Rc::new)
        } else {
            None
        };
        let jpeg = dec.find_tag_unsigned::<u16>(Tag::Compression)? == Some(7);
        Ok(Some(Level {
            jpeg,
            ifd,
            width,
            height,
            chunk_w,
            chunk_h: chunk_h.max(1),
            across: width.div_ceil(chunk_w.max(1)),
            color,
            offsets,
            counts,
            palette,
        }))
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
        let (fw, fh) = self.dimensions();
        let want = (region.w as f64 / out_w as f64).min(region.h as f64 / out_h as f64);
        // Smallest level that still has at least the requested resolution.
        let mut li = 0;
        for (i, l) in self.levels.iter().enumerate() {
            let s = fw as f64 / l.width as f64;
            if s <= want * 1.01 {
                li = i;
            }
        }
        let level = self.levels[li].clone();
        let sx = level.width as f64 / fw as f64;
        let sy = level.height as f64 / fh as f64;
        let x0 = ((region.x as f64 * sx).floor() as u32).min(level.width - 1);
        let y0 = ((region.y as f64 * sy).floor() as u32).min(level.height - 1);
        let x1 = (((region.x + region.w) as f64 * sx).ceil() as u32).clamp(x0 + 1, level.width);
        let y1 = (((region.y + region.h) as f64 * sy).ceil() as u32).clamp(y0 + 1, level.height);

        let cx0 = x0 / level.chunk_w;
        let cx1 = (x1 - 1) / level.chunk_w;
        let cy0 = y0 / level.chunk_h;
        let cy1 = (y1 - 1) / level.chunk_h;

        // Pass 1: make sure every needed chunk's bytes are present, so all
        // missing blocks are reported in a single round trip.
        {
            let mut store = self.store.borrow_mut();
            for cy in cy0..=cy1 {
                for cx in cx0..=cx1 {
                    let idx = cy * level.across + cx;
                    if self.cache.contains_key(&(li, idx)) {
                        continue;
                    }
                    if let (Some(&o), Some(&c)) = (level.offsets.get(idx as usize), level.counts.get(idx as usize)) {
                        store.ensure_range(o, c);
                    }
                }
            }
            if store.has_missing() {
                return Err(Error::NeedData(store.take_missing()));
            }
        }

        // Pass 2: decode and composite.
        let rw = x1 - x0;
        let rh = y1 - y0;
        let mut out = RgbaImage::new(rw, rh);
        let out_stride = rw as usize * 4;
        for cy in cy0..=cy1 {
            for cx in cx0..=cx1 {
                let idx = cy * level.across + cx;
                let chunk = self.chunk(li, &level, idx)?;
                let ox = cx * level.chunk_w;
                let oy = cy * level.chunk_h;
                let ix0 = x0.max(ox);
                let ix1 = x1.min(ox + chunk.stride.min(level.width - ox));
                let iy0 = y0.max(oy);
                let iy1 = y1.min(oy + chunk.rows);
                if ix0 >= ix1 || iy0 >= iy1 {
                    continue;
                }
                let n = (ix1 - ix0) as usize * 4;
                let dst = out.as_mut();
                for y in iy0..iy1 {
                    let s = ((y - oy) as usize * chunk.stride as usize + (ix0 - ox) as usize) * 4;
                    let d = (y - y0) as usize * out_stride + (ix0 - x0) as usize * 4;
                    dst[d..d + n].copy_from_slice(&chunk.rgba[s..s + n]);
                }
            }
        }
        Ok(resize_to(out, out_w, out_h))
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

    fn chunk(&mut self, li: usize, level: &Level, idx: u32) -> Result<Rc<Chunk>> {
        if let Some(c) = self.cache.get(&(li, idx)) {
            return Ok(c.clone());
        }
        let store = self.store.clone();
        let decoded = (|| {
            let dec = self.decoder(level.ifd)?;
            let (dw, dh) = dec.chunk_data_dimensions(idx);
            if dw as u64 * dh as u64 > MAX_CHUNK_PIXELS {
                return Ok(Err(Error::Fallback("TIFF chunk too large".into())));
            }
            let data = dec.read_chunk(idx)?;
            Ok(Ok((dw, dh, data)))
        })();
        let (dw, dh, data) = match decoded {
            Ok(Ok(v)) => v,
            Ok(Err(e)) => return Err(e),
            Err(e) => {
                // The decoder's internal state is unknown after an I/O failure.
                self.decoders.remove(&level.ifd);
                return Err(map_err(&store, e));
            }
        };
        let ycbcr = match level.color {
            ColorType::YCbCr(_) | ColorType::RGB(_) if level.jpeg => self.jpeg_is_ycbcr(level, idx),
            ColorType::YCbCr(_) => true,
            _ => false,
        };
        let chunk = Rc::new(to_rgba(data, level, dw, dh, ycbcr)?);
        self.cache_bytes += chunk.rgba.len();
        self.cache.insert((li, idx), chunk.clone());
        self.cache_order.push_back((li, idx));
        while self.cache_bytes > CHUNK_CACHE_BYTES {
            match self.cache_order.pop_front() {
                Some(k) => {
                    if let Some(c) = self.cache.remove(&k) {
                        self.cache_bytes -= c.rgba.len();
                    }
                }
                None => break,
            }
        }
        Ok(chunk)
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
        let (Some(&off), Some(&len)) = (level.offsets.get(idx as usize), level.counts.get(idx as usize)) else {
            return fallback;
        };
        let mut head = vec![0u8; len.min(4096) as usize];
        let mut r = StoreReader::new(self.store.clone());
        use std::io::{Read, Seek, SeekFrom};
        if r.seek(SeekFrom::Start(off)).is_err() || r.read_exact(&mut head).is_err() {
            self.store.borrow_mut().take_missing();
            return fallback;
        }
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

fn to_rgba(data: DecodingResult, level: &Level, dw: u32, dh: u32, ycbcr: bool) -> Result<Chunk> {
    let color = level.color;
    let spp: usize = match color {
        ColorType::Gray(_) | ColorType::Palette(_) => 1,
        ColorType::GrayA(_) => 2,
        ColorType::RGB(_) | ColorType::YCbCr(_) => 3,
        ColorType::RGBA(_) | ColorType::CMYK(_) => 4,
        _ => return Err(Error::Fallback(format!("TIFF colour type {color:?}"))),
    };

    // Sub-byte grayscale: rows are packed and byte aligned.
    if let ColorType::Gray(bits @ (1 | 2 | 4)) = color {
        let DecodingResult::U8(bytes) = data else {
            return Err(Error::Decode("unexpected sample type".into()));
        };
        let bits = bits as usize;
        let row_bytes = (dw as usize * bits).div_ceil(8);
        let rows = (bytes.len() / row_bytes.max(1)).min(dh as usize) as u32;
        let max = ((1u32 << bits) - 1) as f32;
        let mut rgba = Vec::with_capacity(dw as usize * rows as usize * 4);
        for y in 0..rows as usize {
            for x in 0..dw as usize {
                let bit = x * bits;
                let byte = bytes[y * row_bytes + bit / 8];
                let shift = 8 - bits - (bit % 8);
                let v = ((byte >> shift) as u32 & ((1 << bits) - 1)) as f32;
                let g = (v / max * 255.0).round() as u8;
                rgba.extend_from_slice(&[g, g, g, 255]);
            }
        }
        return Ok(Chunk { stride: dw, rows, rgba });
    }

    let samples: Vec<u8> = match data {
        DecodingResult::U8(v) => v,
        DecodingResult::U16(v) => v.into_iter().map(|s| (s >> 8) as u8).collect(),
        _ => return Err(Error::Fallback("TIFF sample format".into())),
    };
    let px = samples.len() / spp;
    let (stride, rows) = if px == (dw * dh) as usize {
        (dw, dh)
    } else if px == (level.chunk_w * level.chunk_h) as usize {
        (level.chunk_w, level.chunk_h)
    } else if px >= (dw * dh) as usize && px % dw as usize == 0 {
        (dw, (px / dw as usize) as u32)
    } else {
        return Err(Error::Decode(format!("TIFF chunk size mismatch ({px} px for {dw}x{dh})")));
    };

    let mut rgba = vec![0u8; px * 4];
    match color {
        ColorType::Gray(_) => {
            for (i, &g) in samples.iter().enumerate() {
                rgba[i * 4..i * 4 + 4].copy_from_slice(&[g, g, g, 255]);
            }
        }
        ColorType::Palette(_) => {
            let pal = level.palette.as_ref().ok_or_else(|| Error::Decode("missing ColorMap".into()))?;
            let n = pal.len() / 3;
            for (i, &ix) in samples.iter().enumerate() {
                let ix = (ix as usize).min(n.saturating_sub(1));
                rgba[i * 4] = (pal[ix] >> 8) as u8;
                rgba[i * 4 + 1] = (pal[n + ix] >> 8) as u8;
                rgba[i * 4 + 2] = (pal[2 * n + ix] >> 8) as u8;
                rgba[i * 4 + 3] = 255;
            }
        }
        ColorType::GrayA(_) => {
            for i in 0..px {
                let g = samples[i * 2];
                rgba[i * 4..i * 4 + 4].copy_from_slice(&[g, g, g, samples[i * 2 + 1]]);
            }
        }
        ColorType::RGB(_) | ColorType::YCbCr(_) if ycbcr => {
            for i in 0..px {
                let y = samples[i * 3] as f32;
                let cb = samples[i * 3 + 1] as f32 - 128.0;
                let cr = samples[i * 3 + 2] as f32 - 128.0;
                rgba[i * 4] = (y + 1.402 * cr).round().clamp(0.0, 255.0) as u8;
                rgba[i * 4 + 1] = (y - 0.344_136 * cb - 0.714_136 * cr).round().clamp(0.0, 255.0) as u8;
                rgba[i * 4 + 2] = (y + 1.772 * cb).round().clamp(0.0, 255.0) as u8;
                rgba[i * 4 + 3] = 255;
            }
        }
        ColorType::RGB(_) | ColorType::YCbCr(_) => {
            for i in 0..px {
                rgba[i * 4..i * 4 + 3].copy_from_slice(&samples[i * 3..i * 3 + 3]);
                rgba[i * 4 + 3] = 255;
            }
        }
        ColorType::RGBA(_) => rgba.copy_from_slice(&samples[..px * 4]),
        ColorType::CMYK(_) => {
            for i in 0..px {
                let k = 255 - samples[i * 4 + 3] as u32;
                for c in 0..3 {
                    rgba[i * 4 + c] = ((255 - samples[i * 4 + c] as u32) * k / 255) as u8;
                }
                rgba[i * 4 + 3] = 255;
            }
        }
        _ => unreachable!(),
    }
    Ok(Chunk { stride, rows, rgba })
}
