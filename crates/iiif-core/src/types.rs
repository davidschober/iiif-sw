use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImageRequest {
    pub identifier: String,
    pub region: Region,
    pub size: Size,
    pub rotation: Rotation,
    pub quality: Quality,
    pub format: Format,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Region {
    Full,
    Square,
    /// x,y,w,h in pixels
    Absolute(f64, f64, f64, f64),
    /// pct:x,y,w,h
    Percentage(f64, f64, f64, f64),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Size {
    Max,
    /// ^max
    ScaleAsFull,
    Width(u32),
    Height(u32),
    WidthHeight(u32, u32),
    Percentage(f64),
    /// !w,h
    WidthHeightMin(u32, u32),
    /// Any of the above prefixed with `^` (upscaling allowed). Never nests.
    Upscale(Box<Size>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Rotation {
    pub degrees: f64,
    pub mirror: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Quality {
    Default,
    Color,
    Gray,
    Bitonal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Format {
    Jpg,
    Png,
    Tif,
    Webp,
    Gif,
    Pdf,
}

impl Format {
    pub fn mime(&self) -> &'static str {
        match self {
            Format::Jpg => "image/jpeg",
            Format::Png => "image/png",
            Format::Tif => "image/tiff",
            Format::Webp => "image/webp",
            Format::Gif => "image/gif",
            Format::Pdf => "application/pdf",
        }
    }

    pub fn extension(&self) -> &'static str {
        match self {
            Format::Jpg => "jpg",
            Format::Png => "png",
            Format::Tif => "tif",
            Format::Webp => "webp",
            Format::Gif => "gif",
            Format::Pdf => "pdf",
        }
    }
}
