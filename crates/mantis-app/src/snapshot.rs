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
    fn objc_getClass(name: *const c_char) -> *mut c_void;
}

/// The window's NSView.
fn ns_view(window: &Window) -> Option<*mut c_void> {
    let handle = HasWindowHandle::window_handle(window).ok()?;
    let RawWindowHandle::AppKit(h) = handle.as_raw() else { return None };
    Some(h.ns_view.as_ptr())
}

/// Have GPUI draw one frame on the next turn of the run loop, whether or not the window can
/// be seen. macOS stops the display link of a window that is covered or not in front, which
/// a snapshot run's window is on purpose, so it is called on a timer to keep animations and
/// menus moving for the picture.
pub fn draw_soon(window: &Window) {
    let Some(view) = ns_view(window) else { return };
    unsafe {
        let layer_of: unsafe extern "C" fn(*mut c_void, *const c_void) -> *mut c_void = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        // Deferred, because drawing re-enters the app, which is borrowed while this runs.
        let perform: unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void, *mut c_void, f64) = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let layer = layer_of(view, sel(c"layer"));
        perform(view, sel(c"performSelector:withObject:afterDelay:"), sel(c"displayLayer:"), layer, 0.0);
    }
}

/// A pointer press or release.
#[derive(Copy, Clone)]
pub enum Press {
    LeftDown,
    LeftUp,
    RightDown,
    RightUp,
}

#[repr(C)]
#[derive(Copy, Clone)]
struct NsPoint {
    x: f64,
    y: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGEventSetIntegerValueField(event: *mut c_void, field: u32, value: i64);
}

/// Queue a pointer event on this app's own window, so a scripted run can press what a person
/// would. GPUI keeps its event dispatch private, so an AppKit event addressed to the window is
/// the way in. `x` and `y` are points from the top left of the window's content. Main thread only.
pub fn post_mouse(window: &Window, press: Press, x: f64, y: f64) {
    type Make = unsafe extern "C" fn(*mut c_void, *const c_void, usize, NsPoint, usize, f64, isize, *mut c_void, isize, isize, f32) -> *mut c_void;
    let Some(id) = window_id(window) else { return };
    // AppKit measures up from the bottom of the content.
    let y = f64::from(f32::from(window.viewport_size().height)) - y;
    // NSEventType, and whether the button is the right one.
    let (kind, right, pressure): (usize, bool, f32) = match press {
        Press::LeftDown => (1, false, 1.0),
        Press::LeftUp => (2, false, 0.0),
        Press::RightDown => (3, true, 1.0),
        Press::RightUp => (4, true, 0.0),
    };
    unsafe {
        let (event_class, app_class, info_class) = (objc_getClass(c"NSEvent".as_ptr()), objc_getClass(c"NSApplication".as_ptr()), objc_getClass(c"NSProcessInfo".as_ptr()));
        if event_class.is_null() || app_class.is_null() || info_class.is_null() {
            return;
        }
        let make: Make = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let object: unsafe extern "C" fn(*mut c_void, *const c_void) -> *mut c_void = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let seconds: unsafe extern "C" fn(*mut c_void, *const c_void) -> f64 = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let wrap: unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void) -> *mut c_void = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let post: unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void, i8) = std::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let app = object(app_class, sel(c"sharedApplication"));
        let uptime = seconds(object(info_class, sel(c"processInfo")), sel(c"systemUptime"));
        let selector = sel(c"mouseEventWithType:location:modifierFlags:timestamp:windowNumber:context:eventNumber:clickCount:pressure:");
        let mut event = make(event_class, selector, kind, NsPoint { x, y }, 0, uptime, id as isize, std::ptr::null_mut(), 0, 1, pressure);
        if event.is_null() {
            return;
        }
        if right {
            // The constructor cannot say which button it was, and GPUI reads the button number,
            // so every press would arrive as the left one. Set it on the event underneath and
            // wrap that again.
            const BUTTON_NUMBER: u32 = 3; // kCGMouseEventButtonNumber
            let cg = object(event, sel(c"CGEvent"));
            if !cg.is_null() {
                CGEventSetIntegerValueField(cg, BUTTON_NUMBER, 1);
                let again = wrap(event_class, sel(c"eventWithCGEvent:"), cg);
                if !again.is_null() {
                    event = again;
                }
            }
        }
        post(app, sel(c"postEvent:atStart:"), event, 0);
    }
}

fn sel(name: &CStr) -> *const c_void {
    unsafe { sel_registerName(name.as_ptr()) }
}

/// The window server's id for this window.
pub fn window_id(window: &Window) -> Option<u32> {
    let view = ns_view(window)?;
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
        for px in bytes[row * stride..row * stride + w * 4].as_chunks::<4>().0 {
            // The window server hands back BGRA.
            rgba.extend_from_slice(&[px[2], px[1], px[0], 255]);
        }
    }
    image::save_buffer(path, &rgba, w as u32, h as u32, image::ColorType::Rgba8)?;
    Ok(())
}
