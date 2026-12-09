//! Thumbnails for [`proto::Request::Image`]'s `max_px`: a picture bigger
//! than the size a phone asked for is sent shrunk to it, so a transcript's
//! tiles don't fetch whole screenshots and photos.

use std::io::Cursor;
use std::sync::{Mutex, PoisonError};

use hal_remote_proto as proto;
use image::{DynamicImage, ImageDecoder as _, ImageReader, metadata::Orientation};

// A decode bigger than attachments allow is refused (the original is
// sent instead): a small file mustn't claim a huge picture and take the
// memory to decode it.
use crate::attachments::{MAX_DECODE_BYTES, MAX_DECODE_EDGE};
/// Thumbnails of photos are JPEG at this quality.
const JPEG_QUALITY: u8 = 82;

/// One shrink at a time: a phone scrolling a transcript asks for many
/// pictures at once, and each decode can take hundreds of megabytes.
static SHRINKING: Mutex<()> = Mutex::new(());

/// The reply for a picture's `bytes` (`media_type`, drawn at `scale`
/// pixels per point), shrunk first when `max_px` asks for less than it
/// has. A picture that fits, can't be decoded or wouldn't get smaller is
/// sent as it is. Blocks: not on the main thread.
pub(super) fn reply(
    bytes: &[u8],
    media_type: String,
    scale: Option<f32>,
    max_px: Option<u32>,
) -> proto::Response {
    use base64::Engine as _;
    let encode = |bytes: &[u8]| base64::engine::general_purpose::STANDARD.encode(bytes);
    if let Some(small) = max_px.and_then(|max_px| shrink(bytes, max_px)) {
        // Fewer pixels for the same size on screen.
        let scale = scale.unwrap_or(1.) * small.factor;
        return proto::Response::Image {
            media_type: small.media_type.into(),
            data_base64: encode(&small.bytes),
            scale: Some(scale),
        };
    }
    proto::Response::Image { media_type, data_base64: encode(bytes), scale }
}

/// A picture shrunk by [`shrink`].
struct Shrunk {
    bytes: Vec<u8>,
    media_type: &'static str,
    /// Its longest side over the original's (below 1).
    factor: f32,
}

/// `bytes` decoded (an animated GIF's first frame, turned upright) and
/// shrunk to at most `max_px` on its longest side: JPEG, or PNG when it
/// has transparency. None when it fits already, can't be decoded, or the
/// result isn't smaller than `bytes`.
fn shrink(bytes: &[u8], max_px: u32) -> Option<Shrunk> {
    let max_px = max_px.max(1);
    let reader = || ImageReader::new(Cursor::new(bytes)).with_guessed_format().ok();
    // The header alone says whether it fits: no decode for those.
    let (width, height) = reader()?.into_dimensions().ok()?;
    let longest = width.max(height);
    if longest <= max_px {
        return None;
    }
    let _one = SHRINKING.lock().unwrap_or_else(PoisonError::into_inner);
    let mut reader = reader()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_DECODE_EDGE);
    limits.max_image_height = Some(MAX_DECODE_EDGE);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    // `into_decoder` doesn't apply `Limits::max_alloc`: checked here.
    if too_big(&decoder) {
        return None;
    }
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let image = DynamicImage::from_decoder(decoder).ok()?;
    // Upright after shrinking (the box is square): no full-size copy.
    let mut small = image.thumbnail(max_px, max_px);
    drop(image);
    small.apply_orientation(orientation);
    let mut out = Cursor::new(Vec::new());
    // PNG only for real transparency: GIFs and most screenshots are RGBA
    // with every pixel opaque, and are far smaller as JPEG.
    let rgba = small.color().has_alpha().then(|| small.to_rgba8());
    let media_type = if let Some(rgba) = rgba.filter(|p| p.pixels().any(|p| p[3] != u8::MAX)) {
        rgba.write_to(&mut out, image::ImageFormat::Png).ok()?;
        "image/png"
    } else {
        let jpeg = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, JPEG_QUALITY);
        small.to_rgb8().write_with_encoder(jpeg).ok()?;
        "image/jpeg"
    };
    let out = out.into_inner();
    if out.len() >= bytes.len() {
        return None;
    }
    #[expect(clippy::cast_precision_loss, reason = "pixel counts, far below f32's 2^24")]
    let factor = small.width().max(small.height()) as f32 / longest as f32;
    Some(Shrunk { bytes: out, media_type, factor })
}

/// What decoding it would take is more than [`MAX_DECODE_BYTES`].
fn too_big(decoder: &impl image::ImageDecoder) -> bool {
    decoder.total_bytes() > MAX_DECODE_BYTES
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded(image: &DynamicImage, format: image::ImageFormat) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        image.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    /// A noisy picture, which hardly compresses: about 3 bytes a pixel.
    fn photo(width: u32, height: u32) -> DynamicImage {
        DynamicImage::ImageRgb8(image::RgbImage::from_fn(width, height, |x, y| {
            let mut v = x.wrapping_mul(73_856_093) ^ y.wrapping_mul(19_349_663);
            v ^= v >> 13;
            v = v.wrapping_mul(0x5bd1_e995);
            v ^= v >> 15;
            let [a, b, c, _] = v.to_le_bytes();
            image::Rgb([a, b, c])
        }))
    }

    fn decoded(response: &proto::Response) -> (String, DynamicImage, Option<f32>) {
        use base64::Engine as _;
        let proto::Response::Image { media_type, data_base64, scale } = response else {
            panic!("{response:?}")
        };
        let bytes = base64::engine::general_purpose::STANDARD.decode(data_base64).unwrap();
        (media_type.clone(), image::load_from_memory(&bytes).unwrap(), *scale)
    }

    #[test]
    fn a_big_photo_comes_back_as_a_small_jpeg_keeping_its_size_in_points() {
        let png = encoded(&photo(1200, 600), image::ImageFormat::Png);
        let (media_type, image, scale) = decoded(&reply(&png, "image/png".into(), None, Some(300)));
        assert_eq!(media_type, "image/jpeg");
        assert_eq!((image.width(), image.height()), (300, 150));
        assert_eq!(scale, Some(0.25));
        // A web picture drawn from SVG keeps its own scale too.
        let (_, _, scale) = decoded(&reply(&png, "image/png".into(), Some(2.), Some(600)));
        assert_eq!(scale, Some(1.));
    }

    #[test]
    fn transparency_stays_png() {
        let image = DynamicImage::ImageRgba8(image::RgbaImage::from_fn(800, 800, |x, y| {
            let low = |v: u32| v.to_le_bytes()[0];
            image::Rgba([low(x), low(y), low(x ^ y), if x % 2 == 0 { 0 } else { 255 }])
        }));
        let png = encoded(&image, image::ImageFormat::Png);
        let (media_type, image, _) = decoded(&reply(&png, "image/png".into(), None, Some(200)));
        assert_eq!(media_type, "image/png");
        assert_eq!((image.width(), image.height()), (200, 200));
    }

    #[test]
    fn a_picture_that_fits_or_no_size_asked_is_sent_as_it_is() {
        let png = encoded(&photo(100, 80), image::ImageFormat::Png);
        let same = reply(&png, "image/png".into(), None, None);
        assert_eq!(decoded(&same).1.width(), 100);
        for max_px in [None, Some(100), Some(512)] {
            assert_eq!(reply(&png, "image/png".into(), None, max_px), same);
        }
    }

    #[test]
    fn an_animated_gif_becomes_its_first_frame() {
        use image::{Delay, Frame, codecs::gif::GifEncoder};
        let mut gif = Vec::new();
        {
            let mut encoder = GifEncoder::new(&mut gif);
            for shade in [10u8, 200] {
                let frame = image::RgbaImage::from_fn(400, 200, |x, y| {
                    image::Rgba([shade, x.to_le_bytes()[0], y.to_le_bytes()[0], 255])
                });
                encoder
                    .encode_frame(Frame::from_parts(
                        frame,
                        0,
                        0,
                        Delay::from_numer_denom_ms(100, 1),
                    ))
                    .unwrap();
            }
        }
        let (media_type, image, _) = decoded(&reply(&gif, "image/gif".into(), None, Some(100)));
        assert_eq!((image.width(), image.height()), (100, 50));
        // Opaque, so JPEG, though GIFs decode with an alpha channel.
        assert_eq!(media_type, "image/jpeg");
        // The first frame's shade, not the second's.
        let red = image.to_rgb8().get_pixel(10, 10)[0];
        assert!(red < 60, "{red} ({media_type})");
    }

    #[test]
    fn what_cant_be_decoded_or_shrunk_is_sent_as_it_is() {
        // Not a picture at all.
        let junk = b"not a picture".to_vec();
        assert_eq!(
            reply(&junk, "image/png".into(), None, Some(64)),
            reply(&junk, "image/png".into(), None, None)
        );
        // A header claiming more pixels than may be decoded.
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&100_000u32.to_be_bytes());
        png.extend_from_slice(&100_000u32.to_be_bytes());
        png.extend_from_slice(&[8, 6, 0, 0, 0, 0, 0, 0, 0]);
        assert!(shrink(&png, 64).is_none());
    }

    #[test]
    fn a_16_mb_picture_shrinks() {
        // About as big as a phone may be sent: noise doesn't compress.
        let png = encoded(&photo(2330, 2330), image::ImageFormat::Png);
        assert!((15 << 20..16 << 20).contains(&png.len()), "{}", png.len());
        let started = std::time::Instant::now();
        let (media_type, image, _) = decoded(&reply(&png, "image/png".into(), None, Some(512)));
        assert_eq!((media_type.as_str(), image.width()), ("image/jpeg", 512));
        eprintln!("16 MB picture shrunk in {:?}", started.elapsed());
    }

    /// A PNG's signature and header, and no pixels: `width` x `height`, RGBA, 16 bits.
    fn png_header(width: u32, height: u32) -> Vec<u8> {
        fn crc32(bytes: &[u8]) -> u32 {
            let mut crc = !0u32;
            for &b in bytes {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    crc = if crc & 1 == 1 { (crc >> 1) ^ 0xedb8_8320 } else { crc >> 1 };
                }
            }
            !crc
        }
        let mut chunk = b"IHDR".to_vec();
        chunk.extend_from_slice(&width.to_be_bytes());
        chunk.extend_from_slice(&height.to_be_bytes());
        chunk.extend_from_slice(&[16, 6, 0, 0, 0]);
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
        png.extend_from_slice(&chunk);
        png.extend_from_slice(&crc32(&chunk).to_be_bytes());
        // An empty first data chunk, which the decoder reads up to.
        png.extend_from_slice(&[0, 0, 0, 0]);
        png.extend_from_slice(b"IDAT");
        png.extend_from_slice(&crc32(b"IDAT").to_be_bytes());
        png
    }

    #[test]
    fn a_picture_too_big_to_decode_within_the_edge_limit_is_refused() {
        // 16384 x 16384 RGBA16: inside the edge limit, but 2 GiB decoded.
        let png = png_header(MAX_DECODE_EDGE, MAX_DECODE_EDGE);
        let decoder = ImageReader::new(Cursor::new(&png))
            .with_guessed_format()
            .unwrap()
            .into_decoder()
            .unwrap();
        assert!(too_big(&decoder));
        assert!(shrink(&png, 64).is_none());
        let small = png_header(1024, 1024);
        let decoder = ImageReader::new(Cursor::new(&small))
            .with_guessed_format()
            .unwrap()
            .into_decoder()
            .unwrap();
        assert!(!too_big(&decoder));
    }

    #[test]
    fn opaque_rgba_becomes_jpeg() {
        let opaque = DynamicImage::ImageRgba8(photo(800, 600).to_rgba8());
        let png = encoded(&opaque, image::ImageFormat::Png);
        let (media_type, image, _) = decoded(&reply(&png, "image/png".into(), None, Some(200)));
        assert_eq!((media_type.as_str(), image.width()), ("image/jpeg", 200));
    }
}
