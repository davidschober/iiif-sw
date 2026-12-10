use crate::types::*;

pub fn parse_region(s: &str) -> Option<Region> {
    if s == "full" {
        return Some(Region::Full);
    }
    if s == "square" {
        return Some(Region::Square);
    }

    let (pct, rest) = match s.strip_prefix("pct:") {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let parts: Vec<&str> = rest.split(',').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut v = [0f64; 4];
    for (i, p) in parts.iter().enumerate() {
        let n: f64 = p.parse().ok()?;
        if !n.is_finite() || n < 0.0 {
            return None;
        }
        v[i] = n;
    }
    if pct { Some(Region::Percentage(v[0], v[1], v[2], v[3])) } else { Some(Region::Absolute(v[0], v[1], v[2], v[3])) }
}

pub fn parse_size(s: &str) -> Option<Size> {
    if let Some(rest) = s.strip_prefix('^') {
        if rest == "max" {
            return Some(Size::ScaleAsFull);
        }
        let inner = parse_size_inner(rest)?;
        return Some(Size::Upscale(Box::new(inner)));
    }
    parse_size_inner(s)
}

fn parse_size_inner(s: &str) -> Option<Size> {
    if let Some(rest) = s.strip_prefix('!') {
        let (w, h) = rest.split_once(',')?;
        return Some(Size::WidthHeightMin(w.parse().ok()?, h.parse().ok()?));
    }
    if s == "max" {
        return Some(Size::Max);
    }
    if let Some(rest) = s.strip_prefix("pct:") {
        let n: f64 = rest.parse().ok()?;
        if !n.is_finite() || n <= 0.0 {
            return None;
        }
        return Some(Size::Percentage(n));
    }
    let (w, h) = s.split_once(',')?;
    match (w, h) {
        ("", "") => None,
        ("", h) => Some(Size::Height(h.parse().ok()?)),
        (w, "") => Some(Size::Width(w.parse().ok()?)),
        (w, h) => Some(Size::WidthHeight(w.parse().ok()?, h.parse().ok()?)),
    }
}

pub fn parse_rotation(s: &str) -> Option<Rotation> {
    let (mirror, rest) = match s.strip_prefix('!') {
        Some(rest) => (true, rest),
        None => (false, s),
    };
    let degrees: f64 = rest.parse().ok()?;
    if !(0.0..=360.0).contains(&degrees) {
        return None;
    }
    Some(Rotation { degrees, mirror })
}

pub fn parse_quality(s: &str) -> Option<Quality> {
    match s {
        "default" => Some(Quality::Default),
        "color" => Some(Quality::Color),
        "gray" => Some(Quality::Gray),
        "bitonal" => Some(Quality::Bitonal),
        _ => None,
    }
}

pub fn parse_format(s: &str) -> Option<Format> {
    match s {
        "jpg" | "jpeg" => Some(Format::Jpg),
        "png" => Some(Format::Png),
        "tif" | "tiff" => Some(Format::Tif),
        "webp" => Some(Format::Webp),
        "gif" => Some(Format::Gif),
        "pdf" => Some(Format::Pdf),
        _ => None,
    }
}

/// A parsed IIIF Image API path (everything after `/iiif/3/`).
#[derive(Debug, Clone, PartialEq)]
pub enum IiifPath {
    Info {
        identifier: String,
    },
    Image(ImageRequest),
    /// `/iiif/3/{id}` with nothing after it: spec says redirect to info.json
    Base {
        identifier: String,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum ParseError {
    Invalid(&'static str),
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ParseError::Invalid(m) => write!(f, "{m}"),
        }
    }
}

/// Parse `{identifier}/info.json` or `{identifier}/{region}/{size}/{rotation}/{quality}.{format}`.
/// Identifiers may contain slashes (S3 / Internet Archive style keys).
pub fn parse_path(full_path: &str) -> Result<IiifPath, ParseError> {
    let full_path = full_path.trim_start_matches('/');
    let segments: Vec<&str> = full_path.split('/').collect();
    let len = segments.len();

    if segments.last() == Some(&"info.json") {
        if len < 2 {
            return Err(ParseError::Invalid("Missing identifier"));
        }
        return Ok(IiifPath::Info { identifier: segments[..len - 1].join("/") });
    }
    // Only an image request if the tail looks like one; otherwise the whole path
    // is a "base URI" for an identifier with many slashes.
    if len >= 5 {
        if let Some(params) = ImageParams::from_segments(&segments[len - 4..]) {
            return Ok(IiifPath::Image(params?.request(segments[..len - 4].join("/"))));
        }
    }
    if full_path.is_empty() {
        return Err(ParseError::Invalid("Missing identifier"));
    }
    Ok(IiifPath::Base { identifier: full_path.trim_end_matches('/').to_string() })
}

/// The parameters of an image request, without its identifier.
#[derive(Debug, Clone, PartialEq)]
pub struct ImageParams {
    pub region: Region,
    pub size: Size,
    pub rotation: Rotation,
    pub quality: Quality,
    pub format: Format,
}

impl ImageParams {
    /// The full request for `identifier`.
    pub fn request(self, identifier: String) -> ImageRequest {
        let Self { region, size, rotation, quality, format } = self;
        ImageRequest { identifier, region, size, rotation, quality, format }
    }

    /// `[region, size, rotation, quality.format]`. `None` when the last segment
    /// isn't a known `{quality}.{format}` (so this isn't an image request at all).
    fn from_segments(s: &[&str]) -> Option<Result<Self, ParseError>> {
        let (quality, format) = s[3].rsplit_once('.')?;
        let (quality, format) = (parse_quality(quality)?, parse_format(format)?);
        let parsed = || {
            Ok(Self {
                region: parse_region(s[0]).ok_or(ParseError::Invalid("Invalid region"))?,
                size: parse_size(s[1]).ok_or(ParseError::Invalid("Invalid size"))?,
                rotation: parse_rotation(s[2]).ok_or(ParseError::Invalid("Invalid rotation"))?,
                quality,
                format,
            })
        };
        Some(parsed())
    }
}

/// Parse `{region}/{size}/{rotation}/{quality}.{format}` on its own.
pub fn parse_image_params(params: &str) -> Result<ImageParams, ParseError> {
    let segments: Vec<&str> = params.trim_matches('/').split('/').collect();
    if segments.len() != 4 {
        return Err(ParseError::Invalid("not an image request"));
    }
    ImageParams::from_segments(&segments).unwrap_or(Err(ParseError::Invalid("Invalid quality or format")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parse_size() {
        assert_eq!(parse_size("max"), Some(Size::Max));
        assert_eq!(parse_size("^max"), Some(Size::ScaleAsFull));
        assert_eq!(parse_size("pct:50"), Some(Size::Percentage(50.0)));
        assert_eq!(parse_size("100,"), Some(Size::Width(100)));
        assert_eq!(parse_size(",100"), Some(Size::Height(100)));
        assert_eq!(parse_size("100,200"), Some(Size::WidthHeight(100, 200)));
        assert_eq!(parse_size("!100,200"), Some(Size::WidthHeightMin(100, 200)));
        assert_eq!(parse_size("^!100,200"), Some(Size::Upscale(Box::new(Size::WidthHeightMin(100, 200)))));
        assert_eq!(parse_size("^pct:150"), Some(Size::Upscale(Box::new(Size::Percentage(150.0)))));
        assert_eq!(parse_size(","), None);
        assert_eq!(parse_size("^^max"), None);
    }

    #[test]
    fn test_parse_region() {
        assert_eq!(parse_region("full"), Some(Region::Full));
        assert_eq!(parse_region("0,0,512,512"), Some(Region::Absolute(0.0, 0.0, 512.0, 512.0)));
        assert_eq!(parse_region("pct:10,10,50.5,50"), Some(Region::Percentage(10.0, 10.0, 50.5, 50.0)));
        assert_eq!(parse_region("-1,0,10,10"), None);
        assert_eq!(parse_region("1,2,3"), None);
    }

    #[test]
    fn test_parse_rotation() {
        assert_eq!(parse_rotation("90"), Some(Rotation { degrees: 90.0, mirror: false }));
        assert_eq!(parse_rotation("!180"), Some(Rotation { degrees: 180.0, mirror: true }));
        assert_eq!(parse_rotation("400"), None);
    }

    #[test]
    fn test_parse_path() {
        assert_eq!(parse_path("a/b/c.tif/info.json"), Ok(IiifPath::Info { identifier: "a/b/c.tif".into() }));
        match parse_path("item/sub/file.jp2/0,0,512,512/512,/0/default.jpg").unwrap() {
            IiifPath::Image(r) => {
                assert_eq!(r.identifier, "item/sub/file.jp2");
                assert_eq!(r.size, Size::Width(512));
                assert_eq!(r.format, Format::Jpg);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(parse_path("x.tif"), Ok(IiifPath::Base { identifier: "x.tif".into() }));
        assert!(parse_path("x.tif/bad/max/0/default.jpg").is_err());
    }

    #[test]
    fn test_parse_image_params() {
        let p = parse_image_params("/0,0,512,512/512,/!90/gray.png").unwrap();
        assert_eq!(p.size, Size::Width(512));
        assert_eq!(p.rotation, Rotation { degrees: 90.0, mirror: true });
        assert_eq!((p.quality, p.format), (Quality::Gray, Format::Png));
        let msg = |s: &str| parse_image_params(s).unwrap_err().to_string();
        assert_eq!(msg("full/max/0"), "not an image request");
        assert_eq!(msg("a/full/max/0/default.jpg"), "not an image request");
        assert_eq!(msg("full/max/0/default.xyz"), "Invalid quality or format");
        assert_eq!(msg("full/nope/0/default.jpg"), "Invalid size");
    }
}
