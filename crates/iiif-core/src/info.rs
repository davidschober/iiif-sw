use serde::Serialize;

pub const DEFAULT_TILE_SIZE: u32 = 512;

#[derive(Debug, Clone, Serialize)]
pub struct Tile {
    pub width: u32,
    pub height: u32,
    #[serde(rename = "scaleFactors")]
    pub scale_factors: Vec<u32>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SizeEntry {
    pub width: u32,
    pub height: u32,
}

/// Profile URI of the source image service (docs/source-service.md).
pub const SOURCE_SERVICE_PROFILE: &str = "https://github.com/davidschober/iiif-sw/blob/main/docs/source-service.md";

/// The profile URI used before 0.2.3, when the spec lived in rust-iiif. Clients
/// still accept it, so data published with it keeps working.
pub const LEGACY_SOURCE_SERVICE_PROFILE: &str = "https://github.com/davidschober/rust-iiif/blob/main/docs/source-service.md";

/// A source image service (`ImageSource1`, docs/source-service.md): the file
/// this image service's pixels come from, for client-side rendering.
#[derive(Debug, Clone, Serialize)]
pub struct SourceService {
    pub id: String,
    pub r#type: String,
    pub profile: String,
    pub format: String,
    pub width: u32,
    pub height: u32,
    pub label: label::Label,
}

/// Minimal language map (`{"en": ["..."]}`) without a serde_json dependency.
pub mod label {
    use serde::Serialize;
    use std::collections::BTreeMap;

    #[derive(Debug, Clone, Serialize)]
    #[serde(transparent)]
    pub struct Label(pub BTreeMap<String, Vec<String>>);

    impl Label {
        pub fn en(s: &str) -> Self {
            Label(BTreeMap::from([("en".to_string(), vec![s.to_string()])]))
        }
    }
}

/// MIME type for a source file, from its extension (the source service's `format`).
pub fn source_mime(path: &str) -> Option<&'static str> {
    let ext = path.rsplit('.').next()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "tif" | "tiff" | "ptif" => "image/tiff",
        "jp2" | "j2k" | "jpx" => "image/jp2",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        _ => return None,
    })
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImageInfo {
    #[serde(rename = "@context")]
    pub context: String,
    pub id: String,
    pub r#type: String,
    pub protocol: String,
    pub profile: String,
    pub width: u32,
    pub height: u32,
    pub tiles: Vec<Tile>,
    pub sizes: Vec<SizeEntry>,
    pub extra_qualities: Vec<String>,
    pub extra_formats: Vec<String>,
    pub extra_features: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub service: Vec<SourceService>,
}

/// `sizes` lists the pyramid levels up to this many pixels on a side.
const MAX_LISTED_SIZE: u32 = 2048;

impl ImageInfo {
    pub fn new(id: String, width: u32, height: u32) -> Self {
        Self::with_tile_size(id, width, height, DEFAULT_TILE_SIZE)
    }

    pub fn with_tile_size(id: String, width: u32, height: u32, tile: u32) -> Self {
        // Scale factors until the whole image fits in a single tile.
        let mut sf = 1u32;
        let mut scale_factors = vec![sf];
        while width.div_ceil(sf) > tile || height.div_ceil(sf) > tile {
            sf *= 2;
            scale_factors.push(sf);
        }
        // Pre-sized thumbnails: every scale factor that yields an image <= 2048px wide.
        let mut sizes: Vec<SizeEntry> = scale_factors
            .iter()
            .rev()
            .map(|sf| SizeEntry {
                width: width.div_ceil(*sf),
                height: height.div_ceil(*sf),
            })
            .filter(|s| s.width <= MAX_LISTED_SIZE && s.height <= MAX_LISTED_SIZE)
            .collect();
        if sizes.is_empty() {
            sizes.push(SizeEntry { width, height });
        }

        Self {
            context: "http://iiif.io/api/image/3/context.json".to_string(),
            id,
            r#type: "ImageService3".to_string(),
            protocol: "http://iiif.io/api/image".to_string(),
            profile: "level2".to_string(),
            width,
            height,
            tiles: vec![Tile { width: tile, height: tile, scale_factors }],
            sizes,
            extra_qualities: vec!["color".into(), "gray".into(), "bitonal".into()],
            extra_formats: vec!["webp".into(), "gif".into(), "tif".into()],
            extra_features: vec![
                "rotationArbitrary".to_string(),
                "mirroring".to_string(),
                "regionSquare".to_string(),
                "sizeUpscaling".to_string(),
            ],
            service: Vec::new(),
        }
    }

    /// Advertise the raw source file as a source image service, for
    /// client-side rendering (docs/source-service.md).
    pub fn with_source(mut self, url: String, format: &str) -> Self {
        self.service.push(SourceService {
            id: url,
            r#type: "ImageSource1".into(),
            profile: SOURCE_SERVICE_PROFILE.into(),
            format: format.into(),
            width: self.width,
            height: self.height,
            label: label::Label::en("Source image for client-side rendering"),
        });
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_service() {
        let info = ImageInfo::new("x".into(), 10, 10);
        assert!(info.service.is_empty());
        let info = info.with_source("http://h/source/x.tif".into(), source_mime("x.tif").unwrap());
        assert_eq!(info.service.len(), 1);
        let svc = &info.service[0];
        assert_eq!((svc.r#type.as_str(), svc.profile.as_str()), ("ImageSource1", SOURCE_SERVICE_PROFILE));
        assert_eq!((svc.id.as_str(), svc.format.as_str()), ("http://h/source/x.tif", "image/tiff"));
        assert_eq!((svc.width, svc.height), (10, 10));
        assert_eq!(source_mime("a/b.JP2"), Some("image/jp2"));
        assert_eq!(source_mime("doc.pdf"), None);
    }

    /// The exact JSON the server publishes (docs/source-service.md).
    #[test]
    fn source_service_json() {
        let info = ImageInfo::new("http://h/iiif/x.tif".into(), 6000, 4000)
            .with_source("http://h/source/x.tif".into(), "image/tiff");
        let v = serde_json::to_value(&info).unwrap();
        assert_eq!(
            v["service"],
            serde_json::json!([{
                "id": "http://h/source/x.tif",
                "type": "ImageSource1",
                "profile": "https://github.com/davidschober/iiif-sw/blob/main/docs/source-service.md",
                "format": "image/tiff",
                "width": 6000,
                "height": 4000,
                "label": { "en": ["Source image for client-side rendering"] }
            }])
        );
        assert!(v.get("seeAlso").is_none());
        // No service without a source.
        let bare = serde_json::to_value(ImageInfo::new("x".into(), 1, 1)).unwrap();
        assert!(bare.get("service").is_none() && bare.get("seeAlso").is_none());
    }

    #[test]
    fn scale_factors() {
        let info = ImageInfo::new("x".into(), 4000, 3000);
        assert_eq!(info.tiles[0].scale_factors, vec![1, 2, 4, 8]);
        assert_eq!(info.sizes.last().unwrap().width, 2000);
        assert_eq!(info.sizes[0].width, 500);
    }
}
