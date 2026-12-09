//! Image attachments: stored in the app data dir so saved threads can show
//! them later, downscaled when too large for the API, base64-encoded to send.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::store;

/// The API rejects images over 5 MB; keep a margin for base64 overhead.
const MAX_BYTES: usize = 3_700_000;
/// Long edge we downscale to (Anthropic's recommended maximum).
const MAX_EDGE: u32 = 1568;
/// The biggest picture decoded to downscale it, per side and in memory.
pub(crate) const MAX_DECODE_EDGE: u32 = 16_384;
pub(crate) const MAX_DECODE_BYTES: u64 = 512 << 20;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    /// Stored copy inside the app data dir.
    pub path: PathBuf,
    pub media_type: String,
    /// Original file name, for display.
    pub name: String,
}

pub fn media_type_for(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    })
}

pub fn is_image(path: &Path) -> bool {
    media_type_for(path).is_some()
}

pub(crate) fn extension_for(media_type: &str) -> &'static str {
    match media_type {
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        _ => "png",
    }
}

/// Copy an image file into the attachment store.
pub fn import_file(path: &Path) -> Result<Attachment> {
    let (bytes, media_type, name) = read_file(path)?;
    store_bytes(bytes, media_type, name)
}

/// An image file's bytes, type and name, fit for sending (downscaled when
/// too large), without storing it: for a picture held in memory only
/// (`computers::outgoing`).
pub fn prepare_file(path: &Path) -> Result<(Vec<u8>, String, String)> {
    let (bytes, media_type, name) = read_file(path)?;
    let (bytes, media_type) = fit_for_api(bytes, media_type)?;
    Ok((bytes, media_type, name))
}

/// Raw image bytes (a paste), fit for sending, without storing them.
pub fn prepare_bytes(bytes: Vec<u8>, media_type: &str) -> Result<(Vec<u8>, String)> {
    fit_for_api(bytes, media_type)
}

/// An image file's bytes, type and display name.
fn read_file(path: &Path) -> Result<(Vec<u8>, &'static str, String)> {
    use std::io::Read as _;
    let media_type = media_type_for(path).context("unsupported image type")?;
    let (mut file, meta) = crate::plugins::fs::open_regular_file(path)
        .with_context(|| format!("couldn't read {}", path.display()))?;
    let mut bytes = Vec::with_capacity(usize::try_from(meta.len().min(64 << 20)).unwrap_or(0));
    #[expect(
        clippy::verbose_file_reads,
        reason = "`fs::read` would open a FIFO or device; `open_regular_file` refuses them"
    )]
    file.read_to_end(&mut bytes).with_context(|| format!("couldn't read {}", path.display()))?;
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "image".into());
    Ok((bytes, media_type, name))
}

/// Store raw image bytes (e.g. pasted from the clipboard).
pub fn store_bytes(bytes: Vec<u8>, media_type: &str, name: String) -> Result<Attachment> {
    let (bytes, media_type) = fit_for_api(bytes, media_type)?;
    let dir = store::attachments_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("couldn't create {}", dir.display()))?;
    let path = dir.join(format!("{}.{}", uuid::Uuid::new_v4(), extension_for(&media_type)));
    std::fs::write(&path, bytes).with_context(|| format!("couldn't write {}", path.display()))?;
    Ok(Attachment { path, media_type, name })
}

/// Downscale images the API would reject for size.
fn fit_for_api(bytes: Vec<u8>, media_type: &str) -> Result<(Vec<u8>, String)> {
    if bytes.len() <= MAX_BYTES {
        return Ok((bytes, media_type.to_owned()));
    }
    // Bytes from outside (a paste, a phone): a small file mustn't claim a
    // huge picture and take the memory to decode it.
    let mut reader = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .context("couldn't read image")?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODE_EDGE);
    limits.max_image_height = Some(MAX_DECODE_EDGE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    let image = reader.decode().context("couldn't decode image")?;
    let resized = image.resize(MAX_EDGE, MAX_EDGE, image::imageops::FilterType::Lanczos3);
    let mut out = std::io::Cursor::new(Vec::new());
    // Photos compress far better as JPEG; keep PNG only if it now fits.
    resized.write_to(&mut out, image::ImageFormat::Png)?;
    if out.get_ref().len() <= MAX_BYTES {
        return Ok((out.into_inner(), "image/png".into()));
    }
    let mut out = std::io::Cursor::new(Vec::new());
    resized.to_rgb8().write_to(&mut out, image::ImageFormat::Jpeg)?;
    if out.get_ref().len() > MAX_BYTES {
        bail!("image is too large even after downscaling");
    }
    Ok((out.into_inner(), "image/jpeg".into()))
}

pub fn base64_contents(attachment: &Attachment) -> Result<String> {
    let bytes = std::fs::read(&attachment.path)
        .with_context(|| format!("attachment {} is missing", attachment.name))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

pub fn media_type_for_format(format: gpui::ImageFormat) -> Option<&'static str> {
    Some(match format {
        gpui::ImageFormat::Png => "image/png",
        gpui::ImageFormat::Jpeg => "image/jpeg",
        gpui::ImageFormat::Gif => "image/gif",
        gpui::ImageFormat::Webp => "image/webp",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_pictures_too_big_to_decode() {
        // A PNG header claiming 100000 x 100000 pixels, padded past the
        // size that's sent as it is.
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        png.extend_from_slice(&[0, 0, 0, 13]);
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&100_000u32.to_be_bytes());
        png.extend_from_slice(&100_000u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        png.resize(MAX_BYTES + 1, 0);
        assert!(fit_for_api(png, "image/png").is_err());
    }

    #[test]
    fn refuses_non_regular_image_files() {
        let dir = std::env::temp_dir().join(format!("hal-attach-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let folder = dir.join("folder.png");
        std::fs::create_dir(&folder).unwrap();
        let err = format!("{:#}", import_file(&folder).unwrap_err());
        assert!(err.contains("folder"), "{err}");

        #[cfg(unix)]
        {
            let fifo = dir.join("pipe.png");
            assert!(std::process::Command::new("mkfifo").arg(&fifo).status().unwrap().success());
            let err = format!("{:#}", import_file(&fifo).unwrap_err());
            assert!(err.contains("FIFO"), "{err}");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
