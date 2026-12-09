//! Client-side IIIF Image API renderer.
//!
//! Compiled to WebAssembly and driven by `web/sw.js`. The Service Worker
//! intercepts IIIF image requests, feeds this module the raw source bytes it got
//! from wherever the source file lives (HTTP Range requests for TIFFs), and
//! returns the encoded tile as a synthesized response.
//!
//! The same `iiif-core` crate that servers can use parses the URL and computes
//! the region/size plan, so client and server output agree.

pub mod error;
pub mod render;
pub mod source;
pub mod store;

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use iiif_core::{IiifPath, ImageInfo, Limits, parse_path, plan};
use wasm_bindgen::prelude::*;

use error::Error;
use source::{Source, sniff};
use store::{BLOCK_SIZE, SharedStore, Store};

pub const DEFAULT_MAX_PIXELS: u64 = 40_000_000;

#[wasm_bindgen(start)]
pub fn start() {
    console_error_panic_hook::set_once();
}

/// Identify a source format from its first bytes: `tiff`, `jpeg`, `png`,
/// `webp`, `gif`, `bmp`, `jp2`, `pdf` or `unknown`.
#[wasm_bindgen(js_name = sniffFormat)]
pub fn sniff_format(header: &[u8]) -> String {
    sniff(header).name().to_string()
}

/// Whether the module can decode a format returned by `sniffFormat`.
#[wasm_bindgen(js_name = canDecode)]
pub fn can_decode(kind: &str) -> bool {
    matches!(kind, "tiff" | "jpeg" | "png" | "webp" | "gif" | "bmp") || (kind == "jp2" && cfg!(feature = "jp2"))
}

/// Whether a format supports incremental loading via HTTP Range requests.
#[wasm_bindgen(js_name = supportsRanges)]
pub fn supports_ranges(kind: &str) -> bool {
    kind == "tiff" || (kind == "jp2" && cfg!(feature = "jp2"))
}

/// Size in bytes of the blocks requested via `Outcome.blocks`.
#[wasm_bindgen(js_name = blockSize)]
pub fn block_size() -> u32 {
    BLOCK_SIZE as u32
}

/// Result of `open()` / `render()`.
///
/// `status` is one of:
/// - `"ok"`: `takeBytes()` holds the encoded image, `contentType` its MIME type
/// - `"need"`: fetch the byte blocks listed in `blocks` (`addBlocks()`) and the
///   byte ranges listed in `ranges` (`addRange()`), then retry
/// - `"whole"`: this ranged source must be downloaded whole and reopened with
///   `fromBytes()` (a JPEG 2000 without a tile-part index)
/// - `"fallback"`: valid request this module won't handle, ask the server
/// - `"bad_request"`: invalid IIIF parameters (HTTP 400)
/// - `"error"`: decoding failed
#[wasm_bindgen]
pub struct Outcome {
    status: String,
    message: String,
    blocks: Vec<u32>,
    ranges: Vec<f64>,
    bytes: Vec<u8>,
    content_type: String,
    width: u32,
    height: u32,
}

#[wasm_bindgen]
impl Outcome {
    #[wasm_bindgen(getter)]
    pub fn status(&self) -> String {
        self.status.clone()
    }
    #[wasm_bindgen(getter)]
    pub fn message(&self) -> String {
        self.message.clone()
    }
    #[wasm_bindgen(getter)]
    pub fn blocks(&self) -> Vec<u32> {
        self.blocks.clone()
    }
    /// Byte ranges as a flat list `[start, end, start, end, ...]` (end exclusive).
    #[wasm_bindgen(getter)]
    pub fn ranges(&self) -> Vec<f64> {
        self.ranges.clone()
    }
    #[wasm_bindgen(getter, js_name = contentType)]
    pub fn content_type(&self) -> String {
        self.content_type.clone()
    }
    #[wasm_bindgen(getter)]
    pub fn width(&self) -> u32 {
        self.width
    }
    #[wasm_bindgen(getter)]
    pub fn height(&self) -> u32 {
        self.height
    }
    /// Move the encoded bytes out (subsequent calls return an empty array).
    #[wasm_bindgen(js_name = takeBytes)]
    pub fn take_bytes(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.bytes)
    }
}

impl Outcome {
    fn ok(bytes: Vec<u8>, content_type: &str, width: u32, height: u32) -> Self {
        Self {
            status: "ok".into(),
            message: String::new(),
            blocks: vec![],
            ranges: vec![],
            bytes,
            content_type: content_type.into(),
            width,
            height,
        }
    }

    fn opened() -> Self {
        Self::ok(vec![], "", 0, 0)
    }

    fn from_error(e: Error) -> Self {
        let mut ranges = vec![];
        let (status, blocks, message) = match e {
            Error::NeedData { blocks, ranges: r } => {
                let m = format!("need {} block(s), {} range(s)", blocks.len(), r.len());
                ranges = r.iter().flat_map(|&(a, b)| [a as f64, b as f64]).collect();
                ("need", blocks.iter().map(|&b| b as u32).collect(), m)
            }
            Error::Whole(m) => ("whole", vec![], m),
            Error::Fallback(m) => ("fallback", vec![], m),
            Error::BadRequest(m) => ("bad_request", vec![], m),
            Error::Decode(m) => ("error", vec![], m),
        };
        Self {
            status: status.into(),
            message,
            blocks,
            ranges,
            bytes: vec![],
            content_type: String::new(),
            width: 0,
            height: 0,
        }
    }
}

/// One source image (one IIIF identifier).
#[wasm_bindgen]
pub struct IiifSource {
    store: Option<SharedStore>,
    source: Option<Source>,
    max_pixels: u64,
    /// Rendered output cache is the SW's job (Cache API); here we only remember
    /// which parameter strings were invalid, to avoid re-parsing hot garbage.
    bad: HashMap<String, String>,
}

#[wasm_bindgen]
impl IiifSource {
    /// Open a complete in-memory file (JPEG, PNG, WebP, GIF, BMP, TIFF, JP2).
    /// Throws if the format isn't supported or the image exceeds `maxPixels`.
    #[wasm_bindgen(js_name = fromBytes)]
    pub fn from_bytes(bytes: Vec<u8>, max_pixels: Option<f64>) -> Result<IiifSource, JsError> {
        let max_pixels = max_pixels.map(|v| v as u64).unwrap_or(DEFAULT_MAX_PIXELS);
        let source = Source::from_bytes(bytes, max_pixels).map_err(|e| JsError::new(&e.to_string()))?;
        Ok(IiifSource { store: None, source: Some(source), max_pixels, bad: HashMap::new() })
    }

    /// Prepare a TIFF or JPEG 2000 of `total_len` bytes that will be filled
    /// piece by piece. Add the first bytes (`addRange(0, ...)` or `addBlocks(0, ...)`),
    /// then call `open()` until it is "ok" (or "whole", for a JP2 to download whole).
    #[wasm_bindgen(js_name = ranged)]
    pub fn ranged(total_len: f64, max_pixels: Option<f64>) -> IiifSource {
        let store = Rc::new(RefCell::new(Store::sparse(total_len as u64)));
        IiifSource {
            store: Some(store),
            source: None,
            max_pixels: max_pixels.map(|v| v as u64).unwrap_or(DEFAULT_MAX_PIXELS),
            bad: HashMap::new(),
        }
    }

    /// Add bytes beginning at block `first_block` (may cover several blocks).
    #[wasm_bindgen(js_name = addBlocks)]
    pub fn add_blocks(&mut self, first_block: u32, bytes: &[u8]) {
        if let Some(store) = &self.store {
            store.borrow_mut().insert(first_block as u64, bytes);
        }
    }

    /// Add bytes beginning at any byte offset (answers `Outcome.ranges`).
    #[wasm_bindgen(js_name = addRange)]
    pub fn add_range(&mut self, start: f64, bytes: &[u8]) {
        if let Some(store) = &self.store {
            store.borrow_mut().insert_at(start as u64, bytes);
        }
    }

    /// Whether block `index` is already loaded.
    #[wasm_bindgen(js_name = hasBlock)]
    pub fn has_block(&self, index: u32) -> bool {
        match &self.store {
            Some(s) => s.borrow().has_block(index as u64),
            None => true,
        }
    }

    /// Total number of blocks in a ranged source.
    #[wasm_bindgen(js_name = blockCount)]
    pub fn block_count(&self) -> u32 {
        self.store.as_ref().map(|s| s.borrow().block_count() as u32).unwrap_or(0)
    }

    /// Parse headers. For ranged sources this may return `"need"`.
    pub fn open(&mut self) -> Outcome {
        if self.source.is_some() {
            return Outcome::opened();
        }
        let Some(store) = self.store.clone() else {
            return Outcome::from_error(Error::Decode("no data".into()));
        };
        match Source::from_store(store, self.max_pixels) {
            Ok(s) => {
                self.source = Some(s);
                Outcome::opened()
            }
            Err(e) => Outcome::from_error(e),
        }
    }

    #[wasm_bindgen(getter, js_name = isOpen)]
    pub fn is_open(&self) -> bool {
        self.source.is_some()
    }

    #[wasm_bindgen(getter)]
    pub fn width(&self) -> u32 {
        self.source.as_ref().map(|s| s.dimensions().0).unwrap_or(0)
    }

    #[wasm_bindgen(getter)]
    pub fn height(&self) -> u32 {
        self.source.as_ref().map(|s| s.dimensions().1).unwrap_or(0)
    }

    /// `raster`, `tiff` or `jp2`.
    #[wasm_bindgen(getter)]
    pub fn kind(&self) -> String {
        self.source.as_ref().map(|s| s.kind()).unwrap_or("pending").to_string()
    }

    /// `tiled` (read tile by tile) or `whole` (decoded as one image); `pending` before `open()`.
    #[wasm_bindgen(getter)]
    pub fn mode(&self) -> String {
        self.source.as_ref().map(|s| s.mode()).unwrap_or("pending").to_string()
    }

    /// Number of pyramid levels (TIFF), resolution levels (tiled JP2), or 1.
    #[wasm_bindgen(getter)]
    pub fn levels(&self) -> u32 {
        self.source.as_ref().map(|s| s.levels() as u32).unwrap_or(0)
    }

    #[wasm_bindgen(js_name = setMaxPixels)]
    pub fn set_max_pixels(&mut self, max: f64) {
        self.max_pixels = max as u64;
        if let Some(s) = &mut self.source {
            s.set_max_pixels(self.max_pixels);
        }
    }

    /// A IIIF Image API 3 `info.json` for this source (useful offline).
    #[wasm_bindgen(js_name = infoJson)]
    pub fn info_json(&self, id: &str) -> String {
        let (w, h) = self.source.as_ref().map(|s| s.dimensions()).unwrap_or((0, 0));
        serde_json_lite(&ImageInfo::new(id.to_string(), w, h))
    }

    /// Render `{region}/{size}/{rotation}/{quality}.{format}`.
    pub fn render(&mut self, params: &str) -> Outcome {
        if let Some(msg) = self.bad.get(params) {
            return Outcome::from_error(Error::BadRequest(msg.clone()));
        }
        let out = self.render_inner(params);
        if let Err(Error::BadRequest(m)) = &out {
            if self.bad.len() < 256 {
                self.bad.insert(params.to_string(), m.clone());
            }
        }
        match out {
            Ok(o) => o,
            Err(e) => Outcome::from_error(e),
        }
    }
}

impl IiifSource {
    fn render_inner(&mut self, params: &str) -> Result<Outcome, Error> {
        let req = match parse_path(&format!("_/{}", params.trim_start_matches('/'))) {
            Ok(IiifPath::Image(r)) => r,
            Ok(_) => return Err(Error::BadRequest("not an image request".into())),
            Err(e) => return Err(Error::BadRequest(e.to_string())),
        };
        if self.source.is_none() {
            let o = self.open();
            if o.status != "ok" {
                return Ok(o);
            }
        }
        let source = self.source.as_mut().unwrap();
        let (w, h) = source.dimensions();
        let p = plan(&req, w, h, Limits::default())?;
        if p.width as u64 * p.height as u64 > self.max_pixels {
            return Err(Error::Fallback("output exceeds the client pixel budget".into()));
        }
        let region_img = source.render(p.region, p.width, p.height)?;
        let has_alpha = source.has_alpha(); // after render: a tiled JP2 learns it from its first tile
        let bytes = render::finish(region_img, &p, has_alpha)?;
        let (ow, oh) = if p.is_orthogonal_rotation() && (p.rotation == 90.0 || p.rotation == 270.0) {
            (p.height, p.width)
        } else {
            (p.width, p.height)
        };
        Ok(Outcome::ok(bytes, p.format.mime(), ow, oh))
    }
}

/// Minimal JSON serialisation for `ImageInfo` without pulling serde_json into
/// the wasm binary.
fn serde_json_lite(info: &ImageInfo) -> String {
    fn esc(s: &str) -> String {
        s.replace('\\', "\\\\").replace('"', "\\\"")
    }
    fn strs(v: &[String]) -> String {
        v.iter().map(|s| format!("\"{}\"", esc(s))).collect::<Vec<_>>().join(",")
    }
    let tiles = info
        .tiles
        .iter()
        .map(|t| {
            format!(
                "{{\"width\":{},\"height\":{},\"scaleFactors\":[{}]}}",
                t.width,
                t.height,
                t.scale_factors.iter().map(|s| s.to_string()).collect::<Vec<_>>().join(",")
            )
        })
        .collect::<Vec<_>>()
        .join(",");
    let sizes = info
        .sizes
        .iter()
        .map(|s| format!("{{\"width\":{},\"height\":{}}}", s.width, s.height))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{{\"@context\":\"{}\",\"id\":\"{}\",\"type\":\"{}\",\"protocol\":\"{}\",\"profile\":\"{}\",\"width\":{},\"height\":{},\"tiles\":[{}],\"sizes\":[{}],\"extraQualities\":[{}],\"extraFormats\":[{}],\"extraFeatures\":[{}]}}",
        info.context,
        esc(&info.id),
        info.r#type,
        info.protocol,
        info.profile,
        info.width,
        info.height,
        tiles,
        sizes,
        strs(&info.extra_qualities),
        strs(&info.extra_formats),
        strs(&info.extra_features)
    )
}
