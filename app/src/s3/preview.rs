//! What the details panel shows of an object: an image, the start of a
//! text, or nothing.

use std::sync::Arc;

use gpui_kit::{Image, ImageFormat};
use krust_core::s3::{Result, S3Client};

/// Bytes of a text that the preview reads.
const TEXT_LIMIT: u64 = 64 * 1024;
/// A bigger image is not read for a preview.
const IMAGE_LIMIT: u64 = 20 * 1024 * 1024;
/// A decoded image takes 4 bytes a pixel, whatever the file's size: a small
/// file can hold a picture that fills the memory.
const PIXEL_LIMIT: usize = 50_000_000;

#[derive(Clone)]
pub enum Preview {
    Image {
        image: Arc<Image>,
        width: usize,
        height: usize,
    },
    Text {
        text: String,
        /// The object goes on after `text`.
        cut: bool,
    },
    None(&'static str),
}

/// The image format of `key`, by its extension.
fn image_format(key: &str) -> Option<ImageFormat> {
    let (_, extension) = key.rsplit_once('.')?;
    Some(match extension.to_ascii_lowercase().as_str() {
        "png" => ImageFormat::Png,
        "jpg" | "jpeg" => ImageFormat::Jpeg,
        "webp" => ImageFormat::Webp,
        "gif" => ImageFormat::Gif,
        "svg" => ImageFormat::Svg,
        "bmp" => ImageFormat::Bmp,
        "tif" | "tiff" => ImageFormat::Tiff,
        "ico" => ImageFormat::Ico,
        _ => return None,
    })
}

pub async fn read(client: &S3Client, bucket: &str, key: &str, size: u64) -> Result<Preview> {
    if size == 0 {
        return Ok(Preview::None("Empty object"));
    }
    if let Some(format) = image_format(key) {
        if size > IMAGE_LIMIT {
            return Ok(Preview::None("Too large to preview"));
        }
        let bytes = client.read_start(bucket, key, size).await?;
        if format == ImageFormat::Svg {
            return Ok(Preview::Image {
                image: Arc::new(Image::from_bytes(format, bytes)),
                width: 0,
                height: 0,
            });
        }
        return Ok(match imagesize::blob_size(&bytes) {
            Ok(size) if size.width.saturating_mul(size.height) > PIXEL_LIMIT => {
                Preview::None("Too large to preview")
            }
            Ok(size) => Preview::Image {
                image: Arc::new(Image::from_bytes(format, bytes)),
                width: size.width,
                height: size.height,
            },
            Err(_) => Preview::None("Not a readable image"),
        });
    }
    let bytes = client.read_start(bucket, key, TEXT_LIMIT).await?;
    let cut = size > bytes.len() as u64;
    Ok(match text(bytes, cut) {
        Some(text) => Preview::Text { text, cut },
        None => Preview::None("No preview for this type"),
    })
}

/// `bytes` as text, or `None` when they are something else. With `cut`, the
/// last character may be incomplete.
fn text(mut bytes: Vec<u8>, cut: bool) -> Option<String> {
    if bytes.contains(&0) {
        return None;
    }
    if cut
        && let Err(error) = std::str::from_utf8(&bytes)
        && error.error_len().is_none()
    {
        bytes.truncate(error.valid_up_to());
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::text;

    #[test]
    fn only_text_previews_as_text() {
        assert_eq!(
            text(b"id,name\n".to_vec(), false).as_deref(),
            Some("id,name\n")
        );
        assert_eq!(text(vec![0x1f, 0x8b, 0x08, 0x00], false), None);
        assert_eq!(text(vec![0xff, 0xfe], false), None);
        // The cut runs through `ü`.
        let bytes = "aü".as_bytes()[..2].to_vec();
        assert_eq!(text(bytes.clone(), true).as_deref(), Some("a"));
        assert_eq!(text(bytes, false), None);
    }
}
