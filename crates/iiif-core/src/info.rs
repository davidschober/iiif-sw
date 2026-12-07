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
}

impl ImageInfo {
    pub fn new(id: String, width: u32, height: u32) -> Self {
        Self::with_tile_size(id, width, height, DEFAULT_TILE_SIZE)
    }

    pub fn with_tile_size(id: String, width: u32, height: u32, tile: u32) -> Self {
        // Scale factors until the whole image fits in a single tile.
        let mut scale_factors = vec![1u32];
        while width.div_ceil(*scale_factors.last().unwrap()) > tile
            || height.div_ceil(*scale_factors.last().unwrap()) > tile
        {
            scale_factors.push(scale_factors.last().unwrap() * 2);
        }
        // Pre-sized thumbnails: every scale factor that yields an image <= 2048px wide.
        let mut sizes: Vec<SizeEntry> = scale_factors
            .iter()
            .rev()
            .map(|sf| SizeEntry {
                width: width.div_ceil(*sf),
                height: height.div_ceil(*sf),
            })
            .filter(|s| s.width <= 2048 && s.height <= 2048)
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
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_factors() {
        let info = ImageInfo::new("x".into(), 4000, 3000);
        assert_eq!(info.tiles[0].scale_factors, vec![1, 2, 4, 8]);
        assert_eq!(info.sizes.last().unwrap().width, 2000);
        assert_eq!(info.sizes[0].width, 500);
    }
}
