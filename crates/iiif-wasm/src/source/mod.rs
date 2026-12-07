pub mod raster;
pub mod tiff_source;
#[cfg(feature = "jp2")]
pub mod jp2;

use std::io::Cursor;

use image::{ImageReader, RgbaImage, imageops};
use iiif_core::Rect;

use crate::error::{Error, Result};
use crate::store::SharedStore;
use raster::Raster;
use tiff_source::TiffSource;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Tiff,
    Jpeg,
    Png,
    Webp,
    Gif,
    Bmp,
    Jp2,
    Pdf,
    Unknown,
}

impl Kind {
    pub fn name(&self) -> &'static str {
        match self {
            Kind::Tiff => "tiff",
            Kind::Jpeg => "jpeg",
            Kind::Png => "png",
            Kind::Webp => "webp",
            Kind::Gif => "gif",
            Kind::Bmp => "bmp",
            Kind::Jp2 => "jp2",
            Kind::Pdf => "pdf",
            Kind::Unknown => "unknown",
        }
    }

    /// Can this module decode the format at all?
    pub fn decodable(&self) -> bool {
        match self {
            Kind::Jp2 => cfg!(feature = "jp2"),
            Kind::Pdf | Kind::Unknown => false,
            _ => true,
        }
    }

    /// Supports partial (HTTP Range) loading.
    pub fn ranged(&self) -> bool {
        matches!(self, Kind::Tiff)
    }
}

/// Identify a file from its first bytes.
pub fn sniff(h: &[u8]) -> Kind {
    if h.starts_with(b"II*\0") || h.starts_with(b"MM\0*") || h.starts_with(b"II+\0") || h.starts_with(b"MM\0+") {
        Kind::Tiff
    } else if h.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Kind::Jpeg
    } else if h.starts_with(b"\x89PNG\r\n\x1a\n") {
        Kind::Png
    } else if h.len() >= 12 && &h[0..4] == b"RIFF" && &h[8..12] == b"WEBP" {
        Kind::Webp
    } else if h.starts_with(b"GIF87a") || h.starts_with(b"GIF89a") {
        Kind::Gif
    } else if h.starts_with(b"BM") {
        Kind::Bmp
    } else if h.starts_with(b"\x00\x00\x00\x0CjP  ") || h.starts_with(&[0xFF, 0x4F, 0xFF, 0x51]) {
        Kind::Jp2
    } else if h.starts_with(b"%PDF") {
        Kind::Pdf
    } else {
        Kind::Unknown
    }
}

pub enum Source {
    Raster { raster: Raster, has_alpha: bool },
    Tiff(TiffSource),
    #[cfg(feature = "jp2")]
    Jp2(jp2::Jp2Source),
}

impl Source {
    /// Open from a complete in-memory file.
    pub fn from_bytes(data: Vec<u8>, max_pixels: u64) -> Result<Self> {
        let kind = sniff(&data);
        match kind {
            Kind::Tiff => {
                let store = std::rc::Rc::new(std::cell::RefCell::new(crate::store::Store::Full(data)));
                Ok(Source::Tiff(TiffSource::open(store)?))
            }
            #[cfg(feature = "jp2")]
            Kind::Jp2 => Ok(Source::Jp2(jp2::Jp2Source::open(data, max_pixels)?)),
            k if k.decodable() => {
                let reader = ImageReader::new(Cursor::new(&data)).with_guessed_format().map_err(|e| Error::Decode(e.to_string()))?;
                let (w, h) = reader.into_dimensions()?;
                if w as u64 * h as u64 > max_pixels {
                    return Err(Error::Fallback(format!("{w}x{h} exceeds the client pixel budget")));
                }
                let img = image::load_from_memory(&data)?;
                let has_alpha = img.color().has_alpha();
                Ok(Source::Raster { raster: Raster::new(img.into_rgba8()), has_alpha })
            }
            k => Err(Error::Fallback(format!("unsupported source format: {}", k.name()))),
        }
    }

    /// Open a TIFF whose bytes arrive incrementally.
    pub fn from_store(store: SharedStore) -> Result<Self> {
        Ok(Source::Tiff(TiffSource::open(store)?))
    }

    pub fn dimensions(&self) -> (u32, u32) {
        match self {
            Source::Raster { raster, .. } => raster.full_dimensions(),
            Source::Tiff(t) => t.dimensions(),
            #[cfg(feature = "jp2")]
            Source::Jp2(j) => j.dimensions(),
        }
    }

    pub fn has_alpha(&self) -> bool {
        match self {
            Source::Raster { has_alpha, .. } => *has_alpha,
            Source::Tiff(t) => t.has_alpha(),
            #[cfg(feature = "jp2")]
            Source::Jp2(j) => j.has_alpha(),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Source::Raster { .. } => "raster",
            Source::Tiff(_) => "tiff",
            #[cfg(feature = "jp2")]
            Source::Jp2(_) => "jp2",
        }
    }

    pub fn levels(&self) -> usize {
        match self {
            Source::Tiff(t) => t.level_count(),
            _ => 1,
        }
    }

    pub fn set_max_pixels(&mut self, _max: u64) {
        #[cfg(feature = "jp2")]
        if let Source::Jp2(j) = self {
            j.set_max_pixels(_max);
        }
    }

    /// Extract `region` (full-resolution coordinates) at `out_w`x`out_h`.
    pub fn render(&mut self, region: Rect, out_w: u32, out_h: u32) -> Result<RgbaImage> {
        match self {
            Source::Raster { raster, .. } => raster.render(region, out_w, out_h),
            Source::Tiff(t) => t.render(region, out_w, out_h),
            #[cfg(feature = "jp2")]
            Source::Jp2(j) => j.render(region, out_w, out_h),
        }
    }
}

/// Resample to exactly `w`x`h`. Callers pick a pyramid/mip level first, so the
/// ratio here is normally between 0.5 and 1 (or an upscale).
pub fn resize_to(img: RgbaImage, w: u32, h: u32) -> RgbaImage {
    if img.dimensions() == (w, h) {
        return img;
    }
    imageops::resize(&img, w, h, imageops::FilterType::Triangle)
}
