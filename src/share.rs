//! Native platform Share sheet integration for Anvil Scribe.
//!
//! On macOS, presents Apple's native `NSSharingServicePicker` anchored to the
//! clicked point inside the GPUI window's `NSView`. On Linux/Windows, returns
//! a clean fallback instructing the caller to copy to clipboard and inform the
//! user. Invoked strictly on explicit user clicks — never automatically.

use gpui::{Pixels, Point, Window};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub enum ShareOutcome {
    /// Native OS share picker was presented.
    Presented,
    /// Platform has no native share sheet; caller should copy to clipboard and display note.
    FallbackCopy(&'static str),
    /// Text was empty or window handle could not be acquired.
    Unavailable(&'static str),
}

#[cfg(target_os = "macos")]
pub fn share_text(text: &str, anchor: Point<Pixels>, window: &Window) -> ShareOutcome {
    use objc2::AnyThread;
    use objc2::runtime::AnyObject;
    use objc2_app_kit::{NSSharingServicePicker, NSView};
    use objc2_foundation::{NSArray, NSPoint, NSRect, NSRectEdge, NSSize, NSString};
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};

    if text.trim().is_empty() {
        return ShareOutcome::Unavailable("Nothing to share.");
    }

    let Ok(window_handle) = HasWindowHandle::window_handle(window) else {
        return ShareOutcome::Unavailable("Unable to locate window for Share sheet.");
    };

    let RawWindowHandle::AppKit(appkit_handle) = window_handle.as_raw() else {
        return ShareOutcome::Unavailable("Native AppKit view unavailable.");
    };

    // SAFETY: GPUI's `AppKitWindowHandle` holds a valid `NSView` pointer for the live window,
    // and `share_text` runs synchronously on the main UI thread during an explicit user click.
    let ns_view: &NSView = unsafe { &*appkit_handle.ns_view.as_ptr().cast::<NSView>() };
    let view_bounds = ns_view.bounds();

    let x = f32::from(anchor.x) as f64;
    let raw_y = f32::from(anchor.y) as f64;
    let is_flipped = ns_view.isFlipped();
    let y = if is_flipped {
        raw_y.clamp(0.0, view_bounds.size.height.max(1.0))
    } else {
        (view_bounds.size.height - raw_y).clamp(0.0, view_bounds.size.height.max(1.0))
    };

    let anchor_rect = NSRect::new(NSPoint::new(x, y), NSSize::new(1.0, 1.0));
    let preferred_edge = if is_flipped {
        NSRectEdge::MaxY
    } else {
        NSRectEdge::MinY
    };

    let ns_string = NSString::from_str(text);
    let obj_ref: &AnyObject = ns_string.as_ref();
    let items = NSArray::from_slice(&[obj_ref]);

    // SAFETY: `items` contains a valid `NSString`, which conforms to `NSPasteboardWriting`.
    let picker = unsafe { NSSharingServicePicker::initWithItems(NSSharingServicePicker::alloc(), &items) };
    picker.showRelativeToRect_ofView_preferredEdge(anchor_rect, ns_view, preferred_edge);

    ShareOutcome::Presented
}

#[cfg(not(target_os = "macos"))]
pub fn share_text(text: &str, _anchor: Point<Pixels>, _window: &Window) -> ShareOutcome {
    if text.trim().is_empty() {
        return ShareOutcome::Unavailable("Nothing to share.");
    }
    ShareOutcome::FallbackCopy(
        "Copied to clipboard (native Share sheet is available on macOS).",
    )
}
