//! Pictures the user attaches to a message for another computer's thread,
//! between attaching and sending: in memory only, never written to this
//! computer's disk.
//!
//! An import for a remote thread (a paste into its composer, or
//! `import-attachments-for` with its id) is downscaled as any other
//! (`attachments::prepare`), then held here under a handle,
//! `remote:~:attachment/<id>.<ext>`. The prefix makes every host call that
//! takes a path refuse it, as for other computers' pictures, and an `image`
//! node draws it from here (`images::element`). Sending takes the bytes
//! from here (`actions::send`); the send then holds them until it's done.
//!
//! At most [`MAX_BYTES`] in all: the oldest go first. A picture that went is
//! refused when sent ("attach it again").

use std::{collections::HashMap, sync::Arc};

use gpui::{App, Global};

use crate::attachments::Attachment;

/// The most bytes held, in all.
pub const MAX_BYTES: usize = 64 * 1024 * 1024;
/// What a handle starts with: the qualified prefix and a "server" no
/// paired computer has (server ids never contain `~`).
const PREFIX: &str = "remote:~:attachment/";

/// A picture held for sending: one copy of its bytes, as the image the
/// composer draws (and a send copies off the main thread).
#[derive(Clone, Debug)]
pub struct Held {
    pub image: Arc<gpui::Image>,
    pub media_type: String,
    pub name: String,
    /// When it came, for eviction.
    order: u64,
}

/// The pictures held, by handle.
#[derive(Debug, Default)]
pub struct Outgoing {
    held: HashMap<String, Held>,
    bytes: usize,
    clock: u64,
}

impl Global for Outgoing {}

impl Outgoing {
    /// Hold picture `bytes` (already fit for sending), and say what it's
    /// attached as. `None` if it alone is past [`MAX_BYTES`], or isn't a
    /// picture type this app draws.
    pub fn hold(&mut self, bytes: Vec<u8>, media_type: String, name: String) -> Option<Attachment> {
        let handle = format!(
            "{PREFIX}{}.{}",
            uuid::Uuid::new_v4().simple(),
            crate::attachments::extension_for(&media_type)
        );
        self.hold_at(handle, bytes, media_type, name)
    }

    /// [`Outgoing::hold`] under `handle`: a picture a failed send gives
    /// back, under the handle the composer still has.
    pub fn hold_at(
        &mut self,
        handle: String,
        bytes: Vec<u8>,
        media_type: String,
        name: String,
    ) -> Option<Attachment> {
        if bytes.len() > MAX_BYTES {
            log!("[computers] {name} is too big to hold for sending ({} bytes)", bytes.len());
            return None;
        }
        let Some(format) = gpui::ImageFormat::from_mime_type(&media_type) else {
            log!("[computers] {name}: can't hold a {media_type} picture for sending");
            return None;
        };
        self.remove(&handle);
        self.clock += 1;
        self.bytes += bytes.len();
        let held = Held {
            image: Arc::new(gpui::Image::from_bytes(format, bytes)),
            media_type: media_type.clone(),
            name: name.clone(),
            order: self.clock,
        };
        self.held.insert(handle.clone(), held);
        self.evict();
        Some(Attachment { path: handle.into(), media_type, name })
    }

    /// Down to [`MAX_BYTES`], oldest first.
    fn evict(&mut self) {
        while self.bytes > MAX_BYTES {
            let Some(oldest) =
                self.held.iter().min_by_key(|(_, h)| h.order).map(|(k, _)| k.clone())
            else {
                break;
            };
            self.remove(&oldest);
        }
    }

    /// The picture `handle` names, if it's still held.
    pub fn get(&self, handle: &str) -> Option<&Held> {
        self.held.get(handle)
    }

    /// Let picture `handle` go (it was sent: the send holds it now).
    pub fn remove(&mut self, handle: &str) {
        if let Some(held) = self.held.remove(handle) {
            self.bytes -= held.image.bytes.len();
        }
    }

    /// How many bytes are held.
    #[cfg(test)]
    pub fn bytes(&self) -> usize {
        self.bytes
    }
}

/// Whether `path` names a picture held here.
pub fn is_handle(path: &str) -> bool {
    path.starts_with(PREFIX)
}

/// What to draw for handle `path`: the picture, or nothing once it went.
pub fn image(path: &str, cx: &App) -> Option<Arc<gpui::Image>> {
    cx.try_global::<Outgoing>()?.get(path).map(|held| held.image.clone())
}

/// Hold pictures `prepared` (fit for sending: bytes, type, name), on the
/// main thread, and say what they're attached as.
pub fn hold_all(prepared: Vec<(Vec<u8>, String, String)>, cx: &mut App) -> Vec<Attachment> {
    let outgoing = cx.default_global::<Outgoing>();
    prepared
        .into_iter()
        .filter_map(|(bytes, media_type, name)| outgoing.hold(bytes, media_type, name))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_are_remote_and_never_a_path_here() {
        let mut out = Outgoing::default();
        let a = out.hold(vec![1, 2, 3], "image/png".into(), "shot.png".into()).unwrap();
        let path = a.path.to_string_lossy().into_owned();
        assert!(is_handle(&path) && path.ends_with(".png"));
        assert!(crate::computers::ids::refuse_path(&path).is_err());
        assert!(crate::computers::images::is_handle(&path));
        assert_eq!(out.get(&path).map(|h| h.image.bytes.as_slice()), Some(&[1u8, 2, 3][..]));
        out.remove(&path);
        assert!(out.get(&path).is_none());
        assert_eq!(out.bytes(), 0);
    }

    /// A picture given back under its handle draws and sends again.
    #[test]
    fn a_picture_comes_back_under_its_handle() {
        let mut out = Outgoing::default();
        let a = out.hold(vec![1, 2, 3], "image/png".into(), "shot.png".into()).unwrap();
        let handle = a.path.to_string_lossy().into_owned();
        out.remove(&handle);
        let back =
            out.hold_at(handle.clone(), vec![1, 2, 3], "image/png".into(), "shot.png".into());
        assert_eq!(back.map(|b| b.path.to_string_lossy().into_owned()), Some(handle.clone()));
        assert_eq!(out.get(&handle).map(|h| h.name.as_str()), Some("shot.png"));
        // Twice: held once.
        out.hold_at(handle.clone(), vec![1, 2, 3], "image/png".into(), "shot.png".into());
        assert_eq!(out.bytes(), 3);
    }

    #[test]
    fn bounded_oldest_out_first() {
        let mut out = Outgoing::default();
        let third = MAX_BYTES / 3 + 1;
        let first = out.hold(vec![0; third], "image/png".into(), "1".into()).unwrap();
        let second = out.hold(vec![0; third], "image/png".into(), "2".into()).unwrap();
        let last = out.hold(vec![0; third], "image/png".into(), "3".into()).unwrap();
        assert!(out.bytes() <= MAX_BYTES);
        assert!(out.get(&first.path.to_string_lossy()).is_none());
        assert!(out.get(&second.path.to_string_lossy()).is_some());
        assert!(out.get(&last.path.to_string_lossy()).is_some());
        assert!(out.hold(vec![0; MAX_BYTES + 1], "image/png".into(), "big".into()).is_none());
        assert!(out.hold(vec![0], "text/plain".into(), "odd".into()).is_none());
    }
}
