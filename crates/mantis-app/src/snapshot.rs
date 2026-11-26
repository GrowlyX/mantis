//! Capture Mantis's own window to a PNG.
//!
//! A process may read back its own windows without the screen-recording
//! permission, so this works on a machine reached only over SSH. It exists so
//! the interface can be looked at and compared without someone at the screen:
//! `MANTIS_SNAPSHOT=out.png MANTIS_STATE=select=U2,tab=parts mantis`.

use anyhow::{Context, Result, bail};
use core_graphics::geometry::{CGPoint, CGRect, CGSize};
use core_graphics::window::{create_image, kCGWindowImageBestResolution, kCGWindowImageBoundsIgnoreFraming, kCGWindowListOptionIncludingWindow};
use gpui::Window;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::ffi::{CStr, c_char, c_void};
use std::path::Path;

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_msgSend();
    fn sel_registerName(name: *const c_char) -> *const c_void;
}

fn sel(name: &CStr) -> *const c_void {
    unsafe { sel_registerName(name.as_ptr()) }
}

/// The window server's id for this window.
pub fn window_id(window: &Window) -> Option<u32> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(h) = handle.as_raw() else { return None };
    let view = h.ns_view.as_ptr();
    // -[NSView window] then -[NSWindow windowNumber].
    unsafe {
        let get_window: unsafe extern "C" fn(*mut c_void, *const c_void) -> *mut c_void = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let get_number: unsafe extern "C" fn(*mut c_void, *const c_void) -> isize = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let ns_window = get_window(view, sel(c"window"));
        if ns_window.is_null() {
            return None;
        }
        u32::try_from(get_number(ns_window, sel(c"windowNumber"))).ok()
    }
}

pub fn capture(window_id: u32, path: &Path) -> Result<()> {
    // A null rect means "the window's own bounds".
    let null = CGRect::new(&CGPoint::new(f64::INFINITY, f64::INFINITY), &CGSize::new(0.0, 0.0));
    let image = create_image(null, kCGWindowListOptionIncludingWindow, window_id, kCGWindowImageBoundsIgnoreFraming | kCGWindowImageBestResolution).context("the window server returned no image")?;
    let (w, h, stride) = (image.width(), image.height(), image.bytes_per_row());
    if image.bits_per_pixel() != 32 || w == 0 || h == 0 {
        bail!("unexpected image format: {} bits, {w}x{h}", image.bits_per_pixel());
    }
    let data = image.data();
    let bytes = data.bytes();
    let mut rgba = Vec::with_capacity(w * h * 4);
    for row in 0..h {
        for px in bytes[row * stride..row * stride + w * 4].chunks_exact(4) {
            // The window server hands back BGRA.
            rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
    }
    image::save_buffer(path, &rgba, w as u32, h as u32, image::ColorType::Rgba8)?;
    Ok(())
}
