mod dockerignore;
mod export;
mod ignore;
mod image;
mod operations;
mod path;
mod platform;
mod search;
mod svg;
mod text;

pub(crate) use export::ExportDestination;
pub(crate) use ignore::IgnoreCheck;
pub(crate) use image::{MAX_IMAGE_BYTES, decode_change_image, image_format};
pub(crate) use operations::ListedEntry;
pub(crate) use path::{DirectoryEntry, EntryKind, FileIdentity, FileScope};
pub(crate) use search::{ReplacePreview, SearchHit, SearchMode};
pub(crate) use svg::{MAX_SVG_BYTES, svg_image, svg_path};
pub(crate) use text::{FilePreview, MAX_EDITOR_BYTES, MAX_EDITOR_LINES, TextDocument};

#[cfg(test)]
mod tests;
