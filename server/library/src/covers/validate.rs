//! Strict raster image validation and fast header probing for album covers.
//!
//! Custom uploads and curator-pinned covers accept only JPEG, PNG, and WebP
//! up to [`MAX_UPLOAD_BYTES`] (10 MiB) and [`MAX_IMAGE_PIXELS`] (4096 x 4096),
//! probed before pixel allocation and verified with a full bounded decode
//! capped at [`MAX_DECODE_ALLOC_BYTES`] (64 MiB) so SVGs, GIFs, truncated
//! files, and decompression bombs are rejected cleanly with 400.

use std::io::Cursor;

use droppedneedle_providers::coverart::sniff_image_content_type;
use image::{ImageFormat, ImageReader, Limits};
use thiserror::Error;

/// Maximum accepted cover image size in bytes (10 MiB).
pub const MAX_UPLOAD_BYTES: usize = 10 * 1024 * 1024;
/// Maximum accepted cover image edge length in pixels.
pub const MAX_IMAGE_EDGE: u32 = 4096;
/// Maximum accepted pixel count (4096 x 4096).
pub const MAX_IMAGE_PIXELS: u64 = 16_777_216;
/// Maximum decoded pixel allocation during verification (64 MiB).
pub const MAX_DECODE_ALLOC_BYTES: u64 = 64 * 1024 * 1024;

/// Verified metadata of an accepted raster cover image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ValidatedImage {
    /// MIME type (`image/jpeg`, `image/png`, or `image/webp`).
    pub mime: &'static str,
    /// Display format label (`JPEG`, `PNG`, or `WebP`).
    pub format: &'static str,
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Exact byte length of the validated image.
    pub byte_size: u64,
}

/// Fast header-only metadata probed while listing local candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageMeta {
    /// MIME type (`image/jpeg`, `image/png`, or `image/webp`).
    pub mime: &'static str,
    /// Display format label (`JPEG`, `PNG`, or `WebP`).
    pub format: &'static str,
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Exact byte length of the candidate.
    pub byte_size: u64,
}

/// User-safe validation errors for uploaded or pinned cover images.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CoverValidationError {
    /// Empty body.
    #[error("Choose an image file to upload.")]
    Empty,
    /// Exceeds [`MAX_UPLOAD_BYTES`].
    #[error("Cover image is too large. Maximum size is 10 MB.")]
    TooLarge,
    /// Not a supported raster image (JPEG, PNG, or WebP).
    #[error("Unsupported image format. Choose a JPEG, PNG, or WebP image.")]
    UnsupportedFormat,
    /// Dimensions exceed [`MAX_IMAGE_PIXELS`] or are zero.
    #[error("Cover image dimensions are too large. Maximum resolution is 4096x4096 pixels.")]
    DimensionsTooLarge,
    /// Image header or payload failed bounded decoding.
    #[error("Image file is damaged or could not be decoded.")]
    Corrupt,
}

fn supported_format(bytes: &[u8]) -> Option<(&'static str, &'static str, ImageFormat)> {
    match sniff_image_content_type(bytes)? {
        "image/jpeg" => Some(("image/jpeg", "JPEG", ImageFormat::Jpeg)),
        "image/png" => Some(("image/png", "PNG", ImageFormat::Png)),
        "image/webp" => Some(("image/webp", "WebP", ImageFormat::WebP)),
        _ => None,
    }
}

/// Probe `(mime, format, width, height, byte_size)` from image headers only,
/// without decoding full pixel buffers. Used when listing local candidates.
#[must_use]
pub fn probe_candidate_meta(bytes: &[u8]) -> Option<ImageMeta> {
    if bytes.is_empty() {
        return None;
    }
    let (mime, format, img_format) = supported_format(bytes)?;
    let (width, height) = ImageReader::with_format(Cursor::new(bytes), img_format)
        .into_dimensions()
        .ok()?;
    if width == 0 || height == 0 {
        return None;
    }
    Some(ImageMeta {
        mime,
        format,
        width,
        height,
        byte_size: bytes.len() as u64,
    })
}

/// Strictly validate an uploaded or pinned cover image: magic sniff, size cap,
/// header dimension check, and bounded pixel decode under 64 MiB `max_alloc`.
pub fn validate_upload_image(bytes: &[u8]) -> Result<ValidatedImage, CoverValidationError> {
    if bytes.is_empty() {
        return Err(CoverValidationError::Empty);
    }
    if bytes.len() > MAX_UPLOAD_BYTES {
        return Err(CoverValidationError::TooLarge);
    }
    let (mime, format, img_format) =
        supported_format(bytes).ok_or(CoverValidationError::UnsupportedFormat)?;

    let (width, height) = ImageReader::with_format(Cursor::new(bytes), img_format)
        .into_dimensions()
        .map_err(|_| CoverValidationError::Corrupt)?;
    if width == 0
        || height == 0
        || width > MAX_IMAGE_EDGE
        || height > MAX_IMAGE_EDGE
        || u64::from(width).saturating_mul(u64::from(height)) > MAX_IMAGE_PIXELS
    {
        return Err(CoverValidationError::DimensionsTooLarge);
    }

    let mut reader = ImageReader::with_format(Cursor::new(bytes), img_format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_EDGE);
    limits.max_image_height = Some(MAX_IMAGE_EDGE);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);
    reader.decode().map_err(|_| CoverValidationError::Corrupt)?;

    Ok(ValidatedImage {
        mime,
        format,
        width,
        height,
        byte_size: bytes.len() as u64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_png(width: u32, height: u32) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(width, height, image::Rgb([120, 180, 90]));
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
            .expect("encode png");
        out
    }

    fn sample_jpeg(width: u32, height: u32) -> Vec<u8> {
        let img = image::RgbImage::from_pixel(width, height, image::Rgb([200, 100, 50]));
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), ImageFormat::Jpeg)
            .expect("encode jpeg");
        out
    }

    fn sample_webp(width: u32, height: u32) -> Vec<u8> {
        let img = image::RgbaImage::from_pixel(width, height, image::Rgba([40, 80, 120, 255]));
        let mut out = Vec::new();
        img.write_to(&mut Cursor::new(&mut out), ImageFormat::WebP)
            .expect("encode webp");
        out
    }

    #[test]
    fn accepts_valid_jpeg_png_and_webp() {
        let jpg = sample_jpeg(64, 64);
        let jpg_meta = validate_upload_image(&jpg).expect("jpeg");
        assert_eq!(
            (
                jpg_meta.mime,
                jpg_meta.format,
                jpg_meta.width,
                jpg_meta.height
            ),
            ("image/jpeg", "JPEG", 64, 64)
        );

        let png = sample_png(80, 60);
        let png_meta = validate_upload_image(&png).expect("png");
        assert_eq!(
            (
                png_meta.mime,
                png_meta.format,
                png_meta.width,
                png_meta.height
            ),
            ("image/png", "PNG", 80, 60)
        );

        let webp = sample_webp(32, 32);
        let webp_meta = validate_upload_image(&webp).expect("webp");
        assert_eq!(
            (
                webp_meta.mime,
                webp_meta.format,
                webp_meta.width,
                webp_meta.height
            ),
            ("image/webp", "WebP", 32, 32)
        );
    }

    #[test]
    fn rejects_empty_oversize_svg_gif_corrupt_and_pixel_bomb() {
        assert_eq!(validate_upload_image(&[]), Err(CoverValidationError::Empty));

        let oversize = vec![0u8; MAX_UPLOAD_BYTES + 1];
        assert_eq!(
            validate_upload_image(&oversize),
            Err(CoverValidationError::TooLarge)
        );

        let svg = b"<svg xmlns='http://www.w3.org/2000/svg'><rect width='100' height='100'/></svg>";
        assert_eq!(
            validate_upload_image(svg),
            Err(CoverValidationError::UnsupportedFormat)
        );

        let gif = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff!\xf9\x04\x01\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";
        assert_eq!(
            validate_upload_image(gif),
            Err(CoverValidationError::UnsupportedFormat)
        );

        let corrupt_jpeg =
            b"\xff\xd8\xff\xe0\x00\x10JFIF\x00\x01\x01\x00\x00\x01\x00\x01\x00\x00not-real";
        assert_eq!(
            validate_upload_image(corrupt_jpeg),
            Err(CoverValidationError::Corrupt)
        );

        let with_ihdr_dims = |width: u32, height: u32| {
            let mut png = sample_png(16, 16);
            // IHDR type+data is bytes 12..29; width at 16..20, height at 20..24, CRC at 29..33.
            png[16..20].copy_from_slice(&width.to_be_bytes());
            png[20..24].copy_from_slice(&height.to_be_bytes());
            let mut crc: u32 = 0xffff_ffff;
            for &b in &png[12..29] {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        (crc >> 1) ^ 0xedb8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            png[29..33].copy_from_slice(&(!crc).to_be_bytes());
            png
        };

        // 10000 x 10000 exceeds both MAX_IMAGE_EDGE and MAX_IMAGE_PIXELS.
        assert_eq!(
            validate_upload_image(&with_ihdr_dims(10_000, 10_000)),
            Err(CoverValidationError::DimensionsTooLarge)
        );
        // 5000 x 1000 is under MAX_IMAGE_PIXELS (5M < 16.7M) but exceeds MAX_IMAGE_EDGE.
        assert_eq!(
            validate_upload_image(&with_ihdr_dims(5_000, 1_000)),
            Err(CoverValidationError::DimensionsTooLarge)
        );
    }
}
