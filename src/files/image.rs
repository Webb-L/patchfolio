use ::image::{
    DynamicImage, ImageDecoder, ImageError, ImageFormat, ImageReader, Limits, RgbaImage,
};
use cap_std::fs::File;
use sha2::{Digest, Sha256};
use std::{
    io::{self, Cursor, Read, Seek},
    path::Path,
};

use super::{
    path::FileScope,
    svg::{MAX_SVG_BYTES, svg_image},
};

pub(crate) const MAX_IMAGE_BYTES: u64 = 32 * 1024 * 1024;
const MAX_SIDE: u32 = 8192;
const MAX_PIXELS: u64 = 16 * 1024 * 1024;
const MAX_ALLOC: u64 = 128 * 1024 * 1024;

pub(crate) struct EncodedImage {
    bytes: Vec<u8>,
    format: Option<ImageFormat>,
}

impl EncodedImage {
    pub(super) fn read(file: File, format: ImageFormat) -> io::Result<Self> {
        Ok(Self {
            bytes: image_bytes(file, MAX_IMAGE_BYTES)?,
            format: Some(format),
        })
    }

    pub(crate) fn from_bytes(bytes: Vec<u8>, svg: bool) -> Option<Self> {
        let format = image_format(&bytes);
        (format.is_some() || svg).then_some(Self { bytes, format })
    }

    pub(crate) fn svg(bytes: Vec<u8>) -> Self {
        Self {
            bytes,
            format: None,
        }
    }

    pub(crate) fn digest(&self) -> [u8; 32] {
        let mut hash = Sha256::new();
        hash.update(
            self.format
                .map_or("image/svg+xml", |format| format.to_mime_type()),
        );
        hash.update(&self.bytes);
        hash.finalize().into()
    }

    pub(crate) fn decode(self) -> io::Result<RgbaImage> {
        match self.format {
            Some(format) => decode_bytes(self.bytes, format, MAX_PIXELS),
            None => svg_image(&self.bytes),
        }
    }
}

impl FileScope {
    pub(crate) fn change_image(&self, path: &Path, svg: bool) -> io::Result<Option<EncodedImage>> {
        self.check_root()?;
        let mut file = self.open_file_unchecked_root(path)?;
        match probe_image(&mut file)? {
            Some(format) => EncodedImage::read(file, format).map(Some),
            None if svg => Ok(Some(EncodedImage::svg(image_bytes(file, MAX_SVG_BYTES)?))),
            None => Ok(None),
        }
    }
}

pub(super) fn probe_image(file: &mut File) -> io::Result<Option<ImageFormat>> {
    let mut header = Vec::with_capacity(32);
    file.take(32).read_to_end(&mut header)?;
    file.rewind()?;
    Ok(image_format(&header))
}

pub(crate) fn image_format(header: &[u8]) -> Option<ImageFormat> {
    match ::image::guess_format(header).ok()? {
        format @ (ImageFormat::Png
        | ImageFormat::Jpeg
        | ImageFormat::Gif
        | ImageFormat::WebP
        | ImageFormat::Tiff
        | ImageFormat::Ico) => Some(format),
        // The two-letter BMP signature alone also matches ordinary text.
        ImageFormat::Bmp if header.get(6..10) == Some(&[0; 4]) => Some(ImageFormat::Bmp),
        _ => None,
    }
}

fn image_bytes(file: File, limit: u64) -> io::Result<Vec<u8>> {
    let length = file.metadata()?.len();
    if length > limit {
        return Err(too_large());
    }
    let mut bytes = Vec::with_capacity(length as usize);
    // Limit the actual read as well in case another process grows the file.
    file.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(too_large());
    }
    Ok(bytes)
}

pub(super) fn raster_image_with_limit(
    bytes: Vec<u8>,
    max_pixels: u64,
) -> io::Result<Option<RgbaImage>> {
    image_format(&bytes)
        .map(|format| decode_bytes(bytes, format, max_pixels.min(MAX_PIXELS)))
        .transpose()
}

fn decode_bytes(mut bytes: Vec<u8>, format: ImageFormat, max_pixels: u64) -> io::Result<RgbaImage> {
    if bytes.len() as u64 > MAX_IMAGE_BYTES {
        return Err(too_large());
    }
    if format == ImageFormat::WebP {
        preflight_webp(&mut bytes, max_pixels)?;
    }

    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_ALLOC);
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().map_err(decode_error)?;
    let (width, height) = decoder.dimensions();
    check_dimensions(width, height, max_pixels)?;
    limits
        .reserve(decoder.total_bytes())
        .map_err(decode_error)?;
    decoder.set_limits(limits).map_err(decode_error)?;
    let orientation = decoder.orientation().map_err(decode_error)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(decode_error)?;
    image.apply_orientation(orientation);
    Ok(image.into_rgba8())
}

fn check_dimensions(width: u32, height: u32, max_pixels: u64) -> io::Result<()> {
    if width > MAX_SIDE || height > MAX_SIDE || u64::from(width) * u64::from(height) > max_pixels {
        return Err(too_large());
    }
    Ok(())
}

fn preflight_webp(bytes: &mut Vec<u8>, max_pixels: u64) -> io::Result<()> {
    let length = bytes
        .get(4..8)
        .and_then(<[u8]>::first_chunk::<4>)
        .ok_or_else(invalid_webp)?;
    let end = (u32::from_le_bytes(*length) as usize)
        .checked_add(8)
        .ok_or_else(invalid_webp)?;
    check_webp_chunks(
        bytes.get(12..end).ok_or_else(invalid_webp)?,
        true,
        max_pixels,
    )?;
    bytes.truncate(end);
    Ok(())
}

fn check_webp_chunks(mut chunks: &[u8], top_level: bool, max_pixels: u64) -> io::Result<()> {
    while !chunks.is_empty() {
        let Some(([a, b, c, d, l0, l1, l2, l3], payload)) = chunks.split_first_chunk::<8>() else {
            return Err(invalid_webp());
        };
        let size = u32::from_le_bytes([*l0, *l1, *l2, *l3]) as usize;
        let (chunk, tail) = payload.split_at_checked(size).ok_or_else(invalid_webp)?;
        match [*a, *b, *c, *d] {
            [b'V', b'P', b'8', b' '] => {
                // The WebP decoder allocates from the VP8 header before comparing it to the canvas.
                let Some([_, _, _, 0x9d, 0x01, 0x2a, w0, w1, h0, h1]) = chunk.first_chunk::<10>()
                else {
                    return Err(invalid_webp());
                };
                let width = u32::from(u16::from_le_bytes([*w0, *w1]) & 0x3fff);
                let height = u32::from(u16::from_le_bytes([*h0, *h1]) & 0x3fff);
                check_dimensions(width, height, max_pixels)?;
            }
            [b'A', b'N', b'M', b'F'] if top_level => {
                check_webp_chunks(chunk.get(16..).ok_or_else(invalid_webp)?, false, max_pixels)?;
            }
            _ => {}
        }
        chunks = tail.get(size % 2..).ok_or_else(invalid_webp)?;
    }
    Ok(())
}

fn invalid_webp() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid WebP chunk")
}

fn too_large() -> io::Error {
    io::Error::new(io::ErrorKind::FileTooLarge, "image exceeds preview limits")
}

fn decode_error(error: ImageError) -> io::Error {
    match error {
        ImageError::Limits(_) => io::Error::new(io::ErrorKind::FileTooLarge, error),
        _ => io::Error::new(io::ErrorKind::InvalidData, error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::image::{ExtendedColorType, ImageEncoder, Rgb, RgbImage, codecs::png::PngEncoder};
    use std::io::{Seek, Write};

    fn decode_image(file: File, format: ImageFormat) -> io::Result<RgbaImage> {
        EncodedImage::read(file, format)?.decode()
    }

    #[test]
    fn detects_and_decodes_png_pixels_without_a_path_extension() {
        let pixels = [230, 70, 12, 255, 38, 69, 240, 96];
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(&pixels, 2, 1, ExtendedColorType::Rgba8)
            .unwrap();
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&png).unwrap();
        file.rewind().unwrap();
        let format = image_format(&png[..18]).unwrap();
        let image = decode_image(File::from_std(file), format).unwrap();
        assert_eq!(image.dimensions(), (2, 1));
        assert_eq!(image.into_raw(), pixels);
        assert_eq!(image_format(b"BMP is a picture format"), None);
    }

    #[test]
    fn decodes_supported_raster_formats() {
        let sample = DynamicImage::ImageRgb8(RgbImage::from_pixel(3, 2, Rgb([230, 70, 12])));
        for format in [
            ImageFormat::Jpeg,
            ImageFormat::Gif,
            ImageFormat::Bmp,
            ImageFormat::Ico,
            ImageFormat::Tiff,
            ImageFormat::WebP,
        ] {
            let mut file = tempfile::tempfile().unwrap();
            if format == ImageFormat::Ico {
                sample.to_rgba8().write_to(&mut file, format).unwrap();
            } else {
                sample.write_to(&mut file, format).unwrap();
            }
            file.rewind().unwrap();
            let mut header = [0; 18];
            file.read_exact(&mut header).unwrap();
            assert_eq!(image_format(&header), Some(format));
            file.rewind().unwrap();
            let image = decode_image(File::from_std(file), format).unwrap();
            assert_eq!(image.dimensions(), (3, 2));
            for (actual, expected) in image.get_pixel(0, 0).0.into_iter().zip([230, 70, 12, 255]) {
                assert!(
                    actual.abs_diff(expected) <= 4,
                    "{format:?}: {actual} vs {expected}"
                );
            }
        }
    }

    #[test]
    fn rejects_encoded_and_decoded_size_limits() {
        let file = tempfile::tempfile().unwrap();
        file.set_len(MAX_IMAGE_BYTES + 1).unwrap();
        assert_eq!(
            decode_image(File::from_std(file), ImageFormat::Png)
                .unwrap_err()
                .kind(),
            io::ErrorKind::FileTooLarge
        );

        // A tiny GIF whose declared logical screen is 8192 by 8192.
        let gif = b"GIF89a\x00\x20\x00\x20\x80\x00\x00\x00\x00\x00\xff\xff\xff\x2c\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02\x44\x01\x00\x3b";
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(gif).unwrap();
        file.rewind().unwrap();
        assert_eq!(
            decode_image(File::from_std(file), ImageFormat::Gif)
                .unwrap_err()
                .kind(),
            io::ErrorKind::FileTooLarge
        );
    }

    #[test]
    fn truncated_image_is_invalid_data() {
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"\x89PNG\r\n\x1a\n").unwrap();
        file.rewind().unwrap();
        assert_eq!(
            decode_image(File::from_std(file), ImageFormat::Png)
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData,
        );
    }

    #[test]
    fn webp_limits_the_bitstream_even_when_the_canvas_is_small() {
        let mut file = tempfile::tempfile().unwrap();
        // An extended WebP claiming a one-pixel canvas and a 16383 by 16383 VP8 frame.
        file.write_all(
            b"RIFF\x28\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00VP8 \x0a\x00\x00\x00\x00\x00\x00\x9d\x01\x2a\xff\x3f\xff\x3f",
        )
        .unwrap();
        file.rewind().unwrap();
        assert_eq!(
            decode_image(File::from_std(file), ImageFormat::WebP)
                .unwrap_err()
                .kind(),
            io::ErrorKind::FileTooLarge,
        );
    }
}
