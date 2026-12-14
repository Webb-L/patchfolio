use super::image::raster_image_with_limit;
use image::{
    ExtendedColorType, ImageEncoder, RgbaImage,
    codecs::png::{CompressionType, FilterType, PngEncoder},
};
use resvg::{tiny_skia, usvg};
use std::{
    io,
    path::Path,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
};

pub(crate) const MAX_SVG_BYTES: u64 = 16 * 1024 * 1024;
const MAX_PREVIEW_EDGE: f32 = 2048.;
const MAX_EMBEDDED_IMAGES: usize = 32;
const MAX_EMBEDDED_PIXELS: u64 = 16 * 1024 * 1024;
const MAX_EMBEDDED_SVG_DEPTH: usize = 3;

struct EmbeddedImages {
    count: AtomicUsize,
    remaining_pixels: AtomicU64,
}

impl EmbeddedImages {
    fn resolve(&self, mime: &str, data: Arc<Vec<u8>>, depth: usize) -> Option<usvg::ImageKind> {
        if self.count.fetch_add(1, Relaxed) >= MAX_EMBEDDED_IMAGES {
            return None;
        }
        if mime == "image/svg+xml" {
            if depth == MAX_EMBEDDED_SVG_DEPTH {
                return None;
            }
            return svg_tree(&data, self, depth + 1)
                .ok()
                .map(usvg::ImageKind::SVG);
        }
        let remaining = self.remaining_pixels.load(Relaxed);
        if remaining == 0 {
            return None;
        }
        let raster = raster_image_with_limit(Arc::unwrap_or_clone(data), remaining)
            .ok()
            .flatten()?;
        let (w, h) = raster.dimensions();
        self.remaining_pixels
            .try_update(Relaxed, Relaxed, |left| {
                left.checked_sub(u64::from(w) * u64::from(h))
            })
            .ok()?;
        // Give resvg a bounded, normalized image after the shared decoder validates it.
        let mut png = Vec::new();
        PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::NoFilter)
            .write_image(&raster, w, h, ExtendedColorType::Rgba8)
            .ok()?;
        Some(usvg::ImageKind::PNG(Arc::new(png)))
    }
}

pub(crate) fn svg_path(path: &Path) -> bool {
    path.extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("svg"))
}

pub(crate) fn svg_image(bytes: &[u8]) -> io::Result<RgbaImage> {
    let embedded = EmbeddedImages {
        count: AtomicUsize::new(0),
        remaining_pixels: AtomicU64::new(MAX_EMBEDDED_PIXELS),
    };
    let tree = svg_tree(bytes, &embedded, 0)?;
    let (width, height) = (tree.size().width(), tree.size().height());
    let scale = (MAX_PREVIEW_EDGE / width.max(height)).min(1.);
    let (w, h) = (
        (width * scale).ceil() as u32,
        (height * scale).ceil() as u32,
    );
    let mut pixmap = tiny_skia::Pixmap::new(w, h).ok_or(io::ErrorKind::FileTooLarge)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );
    RgbaImage::from_raw(w, h, pixmap.take_demultiplied())
        .ok_or_else(|| io::ErrorKind::InvalidData.into())
}

fn svg_tree(bytes: &[u8], embedded: &EmbeddedImages, depth: usize) -> io::Result<usvg::Tree> {
    if bytes.len() as u64 > MAX_SVG_BYTES {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    let source =
        std::str::from_utf8(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let xml = roxmltree::Document::parse_with_options(
        source.trim_start_matches('\u{feff}'),
        roxmltree::ParsingOptions {
            nodes_limit: 32_768,
            ..Default::default()
        },
    )
    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let root = xml.root_element();
    if !root.has_tag_name(("http://www.w3.org/2000/svg", "svg")) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    if root
        .descendants()
        .any(|node| node.ancestors().take(129).count() > 128)
    {
        return Err(io::ErrorKind::FileTooLarge.into());
    }

    let mut options = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            // A repository SVG must not cause additional files to be opened.
            resolve_string: Box::new(|_, _| None),
            resolve_data: Box::new(move |mime, data, _| embedded.resolve(mime, data, depth)),
        },
        ..Default::default()
    };
    if root.descendants().any(|node| node.has_tag_name("text")) {
        static FONTS: OnceLock<Arc<usvg::fontdb::Database>> = OnceLock::new();
        options.fontdb = FONTS
            .get_or_init(|| {
                let mut fonts = usvg::fontdb::Database::new();
                fonts.load_system_fonts();
                Arc::new(fonts)
            })
            .clone();
    }
    usvg::Tree::from_xmltree(&xml, &options)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        files::{FilePreview, FileScope},
        git::repository::RefreshQueue,
    };
    use std::fs;

    const BLUE_PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAACCAYAAABytg0kAAAAEUlEQVR4nGPQqPjwH4QZYAwAVjQKPYaZgmEAAAAASUVORK5CYII=";

    #[test]
    fn renders_vector_shapes_and_ignores_linked_images() {
        let dir = tempfile::tempdir().unwrap();
        let linked = dir.path().join("linked.png");
        RgbaImage::from_pixel(8, 8, image::Rgba([255, 0, 0, 255]))
            .save(&linked)
            .unwrap();
        let source = format!(
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="8">
            <rect width="8" height="8" fill="#804020" opacity=".5"/>
            <image x="8" width="8" height="8" href="{}"/>
        </svg>"##,
            linked.display()
        );
        let image = svg_image(source.as_bytes()).unwrap();
        assert_eq!(image.dimensions(), (16, 8));
        assert_eq!(image.get_pixel(0, 0).0, [128, 64, 32, 128]);
        assert_eq!(image.get_pixel(8, 0).0, [0; 4]);
        assert!(svg_image(b"<html/>").is_err());
    }

    #[test]
    fn renders_base64_png_and_percent_encoded_svg_data_urls() {
        let nested = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8">
            <rect width="8" height="8" fill="red"/>
        </svg>"#
            .iter()
            .map(|byte| format!("%{byte:02X}"))
            .collect::<String>();
        let source = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" width="24" height="8">
            <image width="8" height="8" xlink:href="data:image/png;base64,{BLUE_PNG}"/>
            <image x="8" width="8" height="8" href="data:image/svg+xml,{nested}"/>
            <image x="16" width="8" height="8" href="data:image/png;base64,broken!"/>
        </svg>"#
        );
        let image = svg_image(source.as_bytes()).unwrap();
        assert_eq!(image.get_pixel(4, 4).0, [40, 120, 240, 255]);
        assert_eq!(image.get_pixel(12, 4).0, [255, 0, 0, 255]);
        assert_eq!(image.get_pixel(20, 4).0, [0; 4]);
    }

    #[test]
    fn scoped_svg_preview_reads_embedded_images_past_one_mebibyte() {
        let root = tempfile::tempdir().unwrap();
        let (queue, _) = RefreshQueue::channel();
        let scope = FileScope::new(root.path().to_owned(), Vec::new(), queue).unwrap();
        let path = Path::new("long.svg");
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><!--{}--><image width="8" height="8" href="data:image/png;base64,{BLUE_PNG}"/></svg>"#,
            " ".repeat(2 * 1024 * 1024),
        );
        fs::write(root.path().join(path), svg).unwrap();
        assert!(matches!(
            scope.preview(path).unwrap(),
            FilePreview::Large(_)
        ));
        let image = scope
            .change_image(path, true)
            .unwrap()
            .unwrap()
            .decode()
            .unwrap();
        assert_eq!(image.get_pixel(4, 4).0, [40, 120, 240, 255]);
    }

    #[test]
    fn rejects_svg_sources_over_the_preview_limit() {
        let oversized = vec![b' '; MAX_SVG_BYTES as usize + 1];
        assert_eq!(
            svg_image(&oversized).unwrap_err().kind(),
            io::ErrorKind::FileTooLarge
        );
    }

    #[test]
    fn skips_embedded_raster_images_over_the_remaining_pixel_budget() {
        let embedded = EmbeddedImages {
            count: AtomicUsize::new(0),
            remaining_pixels: AtomicU64::new(6),
        };
        let mut png = Vec::new();
        PngEncoder::new(&mut png)
            .write_image(&[255; 16], 2, 2, ExtendedColorType::Rgba8)
            .unwrap();
        let png = Arc::new(png);
        assert!(embedded.resolve("image/png", png.clone(), 0).is_some());
        assert!(embedded.resolve("image/png", png, 0).is_none());
    }
}
