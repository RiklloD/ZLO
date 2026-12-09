//! The image-generation port: a host capability asks a wired backend for
//! images and gets validated bytes back. The backend never sees a workspace
//! path or a filesystem handle; the caller owns where the bytes land.

use async_trait::async_trait;

/// The largest image a backend may return, and the largest reference image
/// a caller may hand it.
pub const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;
/// The longest prompt, in characters.
pub const MAX_IMAGE_PROMPT_CHARS: usize = 4_000;
/// The most reference images in one request.
pub const MAX_REFERENCE_IMAGES: usize = 4;
/// The most images one request may return.
pub const MAX_GENERATED_IMAGES: usize = 4;

/// The image type a file's first bytes show: PNG, JPEG or WebP.
pub fn sniff_image(head: &[u8]) -> Option<&'static str> {
    if head.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some("image/png")
    } else if head.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("image/jpeg")
    } else if head.starts_with(b"RIFF") && head.get(8..12) == Some(b"WEBP".as_slice()) {
        Some("image/webp")
    } else {
        None
    }
}

/// An image handed to the backend to edit or vary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReferenceImage {
    pub bytes: Vec<u8>,
    /// The type [`sniff_image`] found.
    pub mime_type: &'static str,
}

/// One image to make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageGenerationRequest {
    pub prompt: String,
    pub reference_images: Vec<ReferenceImage>,
    /// Width to height, such as `16:9`. The backend says which it supports.
    pub aspect_ratio: Option<String>,
    /// A base name for the image, with no folder.
    pub filename: Option<String>,
}

/// One image a backend made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedImage {
    /// The backend's name for the image. The caller sanitizes it.
    pub filename: String,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageGenerationOutput {
    pub images: Vec<GeneratedImage>,
    /// The backend's closing words, bounded by the backend.
    pub summary: String,
}

/// Why no image came back. Every message is safe to show the model and the
/// person: no paths, no provider bodies.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ImageGenerationError {
    #[error("image generation is not available: its backend is not installed or not signed in")]
    Unavailable,
    #[error("invalid {field}: {reason}")]
    InvalidRequest {
        field: &'static str,
        reason: &'static str,
    },
    #[error("the image generation account needs sign-in")]
    SignInRequired,
    #[error("the image generation quota is reached")]
    UsageLimited,
    #[error("image generation timed out")]
    Timeout,
    #[error("the backend returned no valid PNG, JPEG or WebP image")]
    NoImage,
    /// A failure the backend already sanitized.
    #[error("{0}")]
    Failed(String),
}

/// A backend that makes images.
#[async_trait]
pub trait ImageGenerator: Send + Sync {
    async fn generate(
        &self,
        request: ImageGenerationRequest,
    ) -> Result<ImageGenerationOutput, ImageGenerationError>;
}

#[cfg(test)]
mod tests {
    use super::sniff_image;

    #[test]
    fn sniffing_accepts_only_png_jpeg_and_webp() {
        assert_eq!(
            sniff_image(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]),
            Some("image/png")
        );
        assert_eq!(sniff_image(&[0xFF, 0xD8, 0xFF, 0xE0]), Some("image/jpeg"));
        assert_eq!(sniff_image(b"RIFF\0\0\0\0WEBPVP8 "), Some("image/webp"));
        assert_eq!(sniff_image(b"<svg xmlns="), None);
        assert_eq!(sniff_image(b"GIF89a"), None);
        assert_eq!(sniff_image(b""), None);
    }
}
