//! Hearing that the network changed, so the paired computers' clients try
//! again at once (rather than when their backoff ends) and pick the right
//! path: whether this computer is on a local network (Wi-Fi, Ethernet) and
//! whether Tailscale is up.
//!
//! On the Mac, Network.framework's path monitor calls back on a dispatch
//! queue of its own whenever the path changes, and once at the start.
//! Nothing polls. Elsewhere there's no monitor: the clients assume both
//! paths may work and back off as usual.

/// Watches the network until dropped.
pub struct Monitor {
    #[cfg(target_os = "macos")]
    _inner: mac::PathMonitor,
}

impl Monitor {
    /// Call `changed(on_lan, on_tailnet)` now and on every change, from
    /// another thread (perhaps once more after the monitor is dropped). It
    /// mustn't panic: it runs on a dispatch queue, where that aborts.
    pub fn start(changed: impl Fn(bool, bool) + Send + Sync + 'static) -> Result<Self, String> {
        #[cfg(target_os = "macos")]
        {
            Ok(Monitor { _inner: mac::PathMonitor::start(changed)? })
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = changed;
            Ok(Monitor {})
        }
    }
}

#[cfg(target_os = "macos")]
mod mac {
    //! `nw_path_monitor_*` (Network.framework) on a serial dispatch queue.

    use std::ffi::{c_char, c_int, c_void};

    use block2::RcBlock;

    type NwObject = *mut c_void;

    /// `nw_path_status_satisfied`.
    const SATISFIED: c_int = 1;
    /// `nw_interface_type_wifi` and `nw_interface_type_wired`.
    const WIFI: c_int = 1;
    const WIRED: c_int = 3;

    #[link(name = "Network", kind = "framework")]
    unsafe extern "C" {
        fn nw_path_monitor_create() -> NwObject;
        fn nw_path_monitor_set_queue(monitor: NwObject, queue: NwObject);
        fn nw_path_monitor_set_update_handler(
            monitor: NwObject,
            handler: &block2::Block<dyn Fn(NwObject)>,
        );
        fn nw_path_monitor_start(monitor: NwObject);
        fn nw_path_monitor_cancel(monitor: NwObject);
        fn nw_path_get_status(path: NwObject) -> c_int;
        fn nw_path_uses_interface_type(path: NwObject, kind: c_int) -> bool;
        fn nw_release(object: NwObject);
    }

    unsafe extern "C" {
        fn dispatch_queue_create(label: *const c_char, attr: *const c_void) -> NwObject;
        fn dispatch_release(object: NwObject);
    }

    /// A started monitor and its queue, both owned: cancelled and released
    /// when dropped.
    pub struct PathMonitor {
        monitor: NwObject,
        queue: NwObject,
    }

    // SAFETY: Network.framework and dispatch objects are thread-safe
    // reference-counted objects; this one is only cancelled and released,
    // once, by whoever drops it.
    unsafe impl Send for PathMonitor {}

    impl PathMonitor {
        pub fn start(changed: impl Fn(bool, bool) + Send + Sync + 'static) -> Result<Self, String> {
            // SAFETY: a NUL-terminated label (copied) and a null attribute
            // (serial); returns a queue we own, or null.
            let queue = unsafe {
                dispatch_queue_create(c"hal.computers.network".as_ptr(), std::ptr::null())
            };
            if queue.is_null() {
                return Err("no dispatch queue".into());
            }
            // SAFETY: returns a monitor we own, or null.
            let monitor = unsafe { nw_path_monitor_create() };
            if monitor.is_null() {
                // SAFETY: the queue made above, released once.
                unsafe { dispatch_release(queue) };
                return Err("no path monitor".into());
            }
            let handler = RcBlock::new(move |path: NwObject| {
                if path.is_null() {
                    return;
                }
                // SAFETY: the path the monitor passes, valid for the call.
                let status = unsafe { nw_path_get_status(path) };
                // SAFETY: as above.
                let wifi = unsafe { nw_path_uses_interface_type(path, WIFI) };
                // SAFETY: as above.
                let wired = unsafe { nw_path_uses_interface_type(path, WIRED) };
                let lan = status == SATISFIED && (wifi || wired);
                changed(lan, crate::remote::tailscale_up());
            });
            // SAFETY: `monitor` and `queue` are live objects we own; the
            // monitor retains the queue.
            unsafe { nw_path_monitor_set_queue(monitor, queue) };
            // SAFETY: a live monitor; the handler block is copied by it,
            // which keeps the copy (and what it captured) until the monitor
            // is released. It's called only on `queue`, after `start`.
            unsafe { nw_path_monitor_set_update_handler(monitor, &handler) };
            // SAFETY: a live monitor with its queue and handler set.
            unsafe { nw_path_monitor_start(monitor) };
            Ok(PathMonitor { monitor, queue })
        }
    }

    impl Drop for PathMonitor {
        fn drop(&mut self) {
            // SAFETY: the monitor made in `start`, owned by this value alone.
            // Cancelling is asynchronous: an update already queued may still
            // run after this returns. That's sound (the handler block, and
            // what it captured, belong to the monitor), so `changed` may be
            // called once after the monitor is dropped.
            unsafe { nw_path_monitor_cancel(self.monitor) };
            // SAFETY: as above; not used after.
            unsafe { nw_release(self.monitor) };
            // SAFETY: as above; the monitor retained the queue for as long as
            // it needs it.
            unsafe { dispatch_release(self.queue) };
        }
    }

    #[cfg(test)]
    mod tests {
        use std::sync::mpsc;

        use super::*;

        #[test]
        fn the_monitor_says_where_things_stand_at_once() {
            let (tx, rx) = mpsc::channel();
            let monitor = PathMonitor::start(move |lan, tailnet| {
                let _ = tx.send((lan, tailnet));
            })
            .unwrap();
            assert!(rx.recv_timeout(std::time::Duration::from_secs(5)).is_ok());
            drop(monitor);
        }
    }
}
