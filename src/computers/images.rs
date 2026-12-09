//! Pictures in other computers' threads (a message's attachments), as
//! memory-backed handles (stage 4 of `docs/design/desktop-remote-client.md`).
//!
//! A remote item's picture reaches plugins as the handle
//! `remote:<server>:image/<thread>/<ref>`: qualified, so every host call
//! that takes a path refuses it, and nothing reads this computer's disk
//! for it. An `image` node (or `thumbnail:` one) with a handle draws it from
//! here: fetched from its computer the first time a view draws it, checked
//! before it's decoded ([`hal_remote_client::limits::image_size_ok`]), kept
//! in memory only, at most [`CACHE_BYTES`] in all (the least recently drawn
//! go first, and come back when drawn again). The thread's views draw
//! again when it comes.

use std::{collections::HashMap, sync::Arc};

use gpui::{App, ImageSource, Img, img};
use hal_remote_client::Error;

use super::panels::Session;
use hal_remote_proto::{self as proto, Request, Response};

use super::{Remotes, ids::qualify};
use crate::plugins::{
    interests::{self, Change},
    runtime::wit::hal::plugin::host::Topic,
};

/// The most picture bytes held, across every computer.
pub const CACHE_BYTES: usize = 48 * 1024 * 1024;
/// The biggest picture taken from a computer.
const MAX_BYTES: usize = 16 * 1024 * 1024;
/// What a handle has after the server.
const IMAGE: &str = "image/";

/// The handle of picture `image` of thread `thread` on server `server`.
pub fn handle(server: &str, thread: &str, image: &proto::ImageRef) -> String {
    qualify(server, &format!("{IMAGE}{thread}/{}", image.0))
}

/// What stands for the thread in the handle of a picture a remote panel
/// shows ([`view_handle`]): no thread id looks like it.
const VIEWS: &str = "~views";

/// The handle of picture `image` a panel of server `server` shows: drawn as
/// a thread's are, and its views draw again when it comes.
pub fn view_handle(server: &str, image: &proto::ImageRef) -> String {
    handle(server, VIEWS, image)
}

/// (server, thread, ref) of a handle.
fn parse(handle: &str) -> Option<(&str, &str, &str)> {
    let rest = handle.strip_prefix(super::ids::PREFIX)?;
    let (server, inner) = rest.split_once(':')?;
    let (thread, image) = inner.strip_prefix(IMAGE)?.split_once('/')?;
    (!server.is_empty() && !thread.is_empty() && !image.is_empty())
        .then_some((server, thread, image))
}

/// Whether `path` (an `image` node's) is a remote picture's handle, or
/// anything else on another computer: never a file here.
pub fn is_handle(path: &str) -> bool {
    super::ids::is_remote(path)
}

/// Whether `path` is the handle of a picture in a thread on another
/// computer ([`handle`]).
pub fn is_picture(path: &str) -> bool {
    parse(path).is_some()
}

/// Picture `path` (a [`handle`]) as held here, once it came: a message
/// forked with its pictures sends them again from memory.
pub fn held(path: &str, cx: &App) -> Option<Arc<gpui::Image>> {
    let (server, _, image) = parse(path)?;
    let key = (server.to_owned(), image.to_owned());
    match cx.try_global::<Remotes>()?.pictures.held.get(&key)? {
        Picture::Ready { image, .. } => Some(image.clone()),
        Picture::Loading | Picture::Failed => None,
    }
}

#[derive(Debug)]
enum Picture {
    Loading,
    Ready { image: Arc<gpui::Image>, bytes: usize, used: u64 },
    Failed,
}

/// The pictures held, by (server, ref).
#[derive(Debug, Default)]
pub struct Pictures {
    held: HashMap<(String, String), Picture>,
    bytes: usize,
    clock: u64,
}

impl Pictures {
    /// Picture (server, ref) if it's here, noting it was drawn.
    fn get(&mut self, key: &(String, String)) -> Option<&mut Picture> {
        self.clock += 1;
        let clock = self.clock;
        let picture = self.held.get_mut(key)?;
        if let Picture::Ready { used, .. } = picture {
            *used = clock;
        }
        Some(picture)
    }

    fn put(&mut self, key: (String, String), mut picture: Picture) {
        if let Picture::Ready { used, .. } = &mut picture {
            self.clock += 1;
            *used = self.clock;
        }
        if let Some(Picture::Ready { bytes, .. }) = self.held.remove(&key) {
            self.bytes -= bytes;
        }
        if let Picture::Ready { bytes, .. } = &picture {
            self.bytes += bytes;
        }
        self.held.insert(key, picture);
        self.evict();
    }

    /// Down to [`CACHE_BYTES`], least recently drawn first.
    fn evict(&mut self) {
        while self.bytes > CACHE_BYTES {
            let oldest = self
                .held
                .iter()
                .filter_map(|(k, p)| match p {
                    Picture::Ready { used, .. } => Some((*used, k.clone())),
                    _ => None,
                })
                .min();
            let Some((_, key)) = oldest else { break };
            if let Some(Picture::Ready { bytes, .. }) = self.held.remove(&key) {
                self.bytes -= bytes;
            }
        }
    }

    /// Server `server` came back: what failed is asked again when drawn.
    pub fn reconnected(&mut self, server: &str) {
        self.held.retain(|(s, _), p| s != server || !matches!(p, Picture::Failed));
    }

    /// Server `server` was forgotten: its pictures go.
    pub fn forget_server(&mut self, server: &str) {
        let gone: Vec<(String, String)> =
            self.held.keys().filter(|(s, _)| s == server).cloned().collect();
        for key in gone {
            if let Some(Picture::Ready { bytes, .. }) = self.held.remove(&key) {
                self.bytes -= bytes;
            }
        }
    }
}

/// What draws the picture `path` names (a handle): from memory once it's
/// here, nothing until then. Never reads a file.
pub fn element(path: &str, cx: &mut App) -> Img {
    let nothing = || img(ImageSource::Custom(Arc::new(|_, _| None)));
    // One the user attached here for another computer, not yet sent.
    if super::outgoing::is_handle(path) {
        return super::outgoing::image(path, cx)
            .map_or_else(nothing, |i| img(ImageSource::Image(i)));
    }
    let Some((server, thread, image)) = parse(path) else { return nothing() };
    if !cx.has_global::<Remotes>() {
        return nothing();
    }
    let key = (server.to_owned(), image.to_owned());
    match cx.global_mut::<Remotes>().pictures.get(&key) {
        Some(Picture::Ready { image, .. }) => img(ImageSource::Image(image.clone())),
        Some(Picture::Loading | Picture::Failed) => nothing(),
        None => {
            // Fetched once it's drawn, after this frame's drawing.
            cx.global_mut::<Remotes>().pictures.put(key.clone(), Picture::Loading);
            let thread = thread.to_owned();
            cx.defer(move |cx| fetch(key, thread, cx));
            nothing()
        }
    }
}

/// Fetch picture `key` for thread `thread` (its views draw it).
fn fetch(key: (String, String), thread: String, cx: &mut App) {
    let (server, image) = key.clone();
    let (tx, rx) = futures::channel::oneshot::channel();
    let request = Request::Image { image: proto::ImageRef(image), max_px: None };
    let sent = cx.try_global::<super::Global_>().is_some_and(|g| {
        g.model.run_on(&server, Box::new(move |s: &mut Session| s.request(request, tx, None)))
    });
    if !sent {
        cx.global_mut::<Remotes>().pictures.put(key, Picture::Failed);
        return;
    }
    cx.spawn(async move |cx| {
        let reply = rx.await.unwrap_or(Err(Error::Disconnected));
        let decoded = cx.background_executor().spawn(async move { checked(reply) }).await;
        cx.update(|cx| {
            let picture = match decoded {
                Some((image, bytes)) => Picture::Ready { image, bytes, used: 0 },
                None => Picture::Failed,
            };
            if cx.has_global::<Remotes>() {
                cx.global_mut::<Remotes>().pictures.put(key.clone(), picture);
            }
            if thread == VIEWS {
                super::panels::picture_came(&key.0, cx);
            } else {
                let thread = qualify(&key.0, &thread);
                interests::bump(Change::thread(Topic::ThreadItems, thread), cx);
            }
        });
    })
    .detach();
}

/// A picture's reply, if it's one this app draws: a known format, not too
/// big in bytes or pixels (checked before it's decoded).
fn checked(reply: Result<Response, Error>) -> Option<(Arc<gpui::Image>, usize)> {
    let (format, bytes) = checked_bytes(reply)?;
    let len = bytes.len();
    Some((Arc::new(gpui::Image::from_bytes(format, bytes)), len))
}

/// A picture's reply as its format and bytes, if it's one this app draws
/// ([`checked`]).
pub fn checked_bytes(reply: Result<Response, Error>) -> Option<(gpui::ImageFormat, Vec<u8>)> {
    use base64::Engine as _;
    let Ok(Response::Image { media_type, data_base64, .. }) = reply else { return None };
    if data_base64.len() > MAX_BYTES / 3 * 4 + 4 {
        return None;
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(data_base64.as_bytes()).ok()?;
    let format = match media_type.as_str() {
        "image/png" => gpui::ImageFormat::Png,
        "image/jpeg" => gpui::ImageFormat::Jpeg,
        "image/gif" => gpui::ImageFormat::Gif,
        "image/webp" => gpui::ImageFormat::Webp,
        _ => return None,
    };
    let (width, height) = image::ImageReader::new(std::io::Cursor::new(&bytes))
        .with_guessed_format()
        .ok()?
        .into_dimensions()
        .ok()?;
    if !hal_remote_client::limits::image_size_ok(width, height) {
        return None;
    }
    Some((format, bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: &str = "0123456789abcdef";

    #[test]
    fn handles_name_a_server_thread_and_ref_and_are_never_local() {
        let h = handle(S, "t1", &proto::ImageRef("a/b.png".into()));
        assert_eq!(parse(&h), Some((S, "t1", "a/b.png")));
        assert!(is_handle(&h));
        assert!(crate::computers::ids::refuse_path(&h).is_err());
        assert_eq!(parse("/tmp/a.png"), None);
        assert_eq!(parse(&qualify(S, "t1")), None);
    }

    #[test]
    fn what_isnt_a_picture_this_app_draws_is_refused_before_decoding() {
        use base64::Engine as _;
        let encode = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let reply = |media: &str, data: String| {
            Ok(Response::Image { media_type: media.into(), data_base64: data, scale: None })
        };
        assert!(checked(reply("image/png", encode(b"not a png"))).is_none());
        assert!(checked(reply("image/tiff", encode(&[0; 8]))).is_none());
        assert!(checked(Err(Error::Disconnected)).is_none());
        // A PNG header claiming a picture too big to decode.
        let mut huge = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new(&mut huge);
        use image::ImageEncoder as _;
        encoder.write_image(&[0; 1], 1, 1, image::ExtendedColorType::L8).ok();
        assert!(checked(reply("image/png", encode(&huge))).is_some());
        // Width and height live at bytes 16..24 of a PNG's IHDR.
        huge[16..20].copy_from_slice(&100_000u32.to_be_bytes());
        huge[20..24].copy_from_slice(&100_000u32.to_be_bytes());
        assert!(checked(reply("image/png", encode(&huge))).is_none());
    }

    #[test]
    fn the_cache_is_bounded_least_recently_drawn_first() {
        let mut pictures = Pictures::default();
        let picture = |n: usize| Picture::Ready {
            image: Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Png, Vec::new())),
            bytes: n,
            used: 0,
        };
        let key = |r: &str| (S.to_owned(), r.to_owned());
        pictures.put(key("a"), picture(CACHE_BYTES / 2));
        pictures.put(key("b"), picture(CACHE_BYTES / 2));
        pictures.get(&key("a"));
        pictures.put(key("c"), picture(CACHE_BYTES / 2));
        assert!(pictures.held.contains_key(&key("a")));
        assert!(!pictures.held.contains_key(&key("b")));
        assert!(pictures.bytes <= CACHE_BYTES);
        pictures.forget_server(S);
        assert_eq!(pictures.bytes, 0);
    }
}
