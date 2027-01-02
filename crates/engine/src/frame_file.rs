//! Single-frame file output. Inline previews and render queue formats are independent.
use crate::{EngineError, Result};
use craft_image_codecs::{ChannelLayout, Format, Image};

pub fn is_jxl(path: &str) -> bool {
    std::path::Path::new(path).extension().is_some_and(|ext| ext.eq_ignore_ascii_case("jxl"))
}

/// Encode the same straight RGBA samples as PNG before opening the destination.
pub fn encode_jxl(w: u32, h: u32, rgba: Vec<u8>) -> Result<Vec<u8>> {
    if w < 2 || h < 2 {
        return Err(EngineError::Other("JPEG XL needs at least 2 pixels on each side".into()));
    }
    Image::from_u8(w, h, ChannelLayout::Rgba, rgba)
        .and_then(|image| craft_image_codecs::encode(&image, Format::Jxl, &Default::default()))
        .map_err(|e| EngineError::Other(format!("JPEG XL encoding failed: {e}")))
}
