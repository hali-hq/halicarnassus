//! Image elements whose decoded pixels and atlas entries follow the lifetime
//! of their on-screen element. A thumbnail owns only a small static frame.
use std::{
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
};

use anyhow::Context as _;
use gpui::{
    App, AppContext as _, Context, ImageCacheError, ImageCacheProvider, Img, RenderImage, Resource,
    SharedString, Task, Window, img,
};
use image::{GenericImageView, ImageDecoder};

/// Use GPUI's usual image loader (including animated frames), with a
/// separate cache per displayed path. GPUI drops its atlas tiles on release.
pub fn scoped_image(path: &str) -> Img {
    let key = SharedString::from(path.to_owned());
    let resource = Resource::from(PathBuf::from(path));
    img(move |window: &mut Window, cx: &mut App| {
        gpui::retain_all(key.clone()).provide(window, cx).load(&resource, window, cx)
    })
}

pub fn thumbnail(path: &str) -> Img {
    let key = SharedString::from(path.to_owned());
    img(move |window: &mut Window, cx: &mut App| {
        let state = window.use_keyed_state(key.clone(), cx, |_, cx| {
            Thumbnail::load(PathBuf::from(key.as_ref()), cx)
        });
        state.read(cx).image.clone()
    })
}

struct Thumbnail {
    image: Option<Result<Arc<RenderImage>, ImageCacheError>>,
    _load: Task<()>,
}

impl Thumbnail {
    fn load(path: PathBuf, cx: &mut Context<Self>) -> Self {
        // Some formats need a full frame during decoding. Serialize thumbnail
        // decodes so a strip of large screenshots only needs one at a time.
        static DECODER: LazyLock<futures::lock::Mutex<()>> = LazyLock::new(Default::default);
        let load = cx.spawn(async move |this, cx| {
            let image = cx
                .background_spawn(async move {
                    let _decoder = DECODER.lock().await;
                    decode(&path).map(Arc::new).map_err(ImageCacheError::from)
                })
                .await;
            // The gallery may have closed while the decoder was running.
            if let Some(state) = this.upgrade() {
                state.update(cx, |state, cx| {
                    state.image = Some(image);
                    cx.notify();
                });
            }
        });
        cx.on_release(|state, cx| {
            if let Some(Ok(image)) = state.image.take() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        Self { image: None, _load: load }
    }
}

fn decode(path: &Path) -> anyhow::Result<RenderImage> {
    let mut decoder = image::ImageReader::open(path)
        .and_then(image::ImageReader::with_guessed_format)
        .with_context(|| format!("couldn't open {}", path.display()))?
        .into_decoder()?;
    let orientation = decoder.orientation()?;
    let mut source = image::DynamicImage::from_decoder(decoder)?;
    source.apply_orientation(orientation);
    let (w, h) = source.dimensions();
    let side = w.min(h);
    anyhow::ensure!(side > 0, "empty thumbnail source");
    let square = image::imageops::crop_imm(&source, (w - side) / 2, (h - side) / 2, side, side);
    let size = side.min(128);
    let mut pixels = image::imageops::thumbnail(&*square, size, size);
    for pixel in pixels.pixels_mut() {
        pixel.0.swap(0, 2); // GPUI expects BGRA.
    }
    Ok(RenderImage::new([image::Frame::new(pixels)]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_thumbnail_retains_only_the_center_in_bgra() {
        let path = std::env::temp_dir().join(format!("{}.png", uuid::Uuid::new_v4()));
        let source = image::RgbaImage::from_fn(512, 256, |x, _| {
            if (128..384).contains(&x) {
                image::Rgba([12, 34, 56, 128])
            } else {
                image::Rgba([255, 0, 0, 255])
            }
        });
        source.save(&path).unwrap();
        let result = decode(&path);
        std::fs::remove_file(&path).unwrap();
        let thumbnail = result.unwrap();
        let bytes = thumbnail.as_bytes(0).unwrap();
        assert_eq!(bytes.len(), 128 * 128 * 4);
        assert!(bytes.as_chunks::<4>().0.iter().all(|p| *p == [56, 34, 12, 128]));
    }
}
