//! Quick Look's preview in the window (QLPreviewView, Quartz): what the
//! Finder's space bar shows – PDFs to scroll, Office and iWork documents,
//! videos and sounds to play – in a view of its own placed over the
//! preview panel, a subview of the window's view. AppKit wants all of it on
//! the main thread, where Platzwart's UI runs; elsewhere it does nothing.

use std::cell::{Cell, RefCell};
use std::path::Path;

use objc2::rc::{Allocated, Retained};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{MainThreadMarker, msg_send};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSURL};

use crate::PreviewStatus;

#[link(name = "Quartz", kind = "framework")]
unsafe extern "C" {}

/// Endings Quick Look shows and Platzwart does not itself (text, pictures
/// and web pages it shows; archives it lists).
const ENDINGS: &[&str] = &[
    "pdf", "doc", "docx", "xls", "xlsx", "ppt", "pptx", "odt", "pages", "numbers", "key", "mov", "mp4", "m4v", "mp3", "m4a", "wav",
    "aif", "aiff", "aac", "heic", "heif", "psd", "ai", "eps", "usdz",
];

/// `QLPreviewViewStyleNormal`: with the controls a video needs.
const STYLE_NORMAL: usize = 0;

pub(crate) struct PreviewPane {
    /// The window's view (an NSView), if there is one and this is the
    /// main thread.
    parent: Option<Retained<AnyObject>>,
    /// The QLPreviewView, made when first needed.
    view: RefCell<Option<Retained<AnyObject>>>,
    status: Cell<PreviewStatus>,
}

impl PreviewPane {
    pub(crate) fn new(parent: isize, _background: u32) -> Self {
        let parent = (parent != 0 && MainThreadMarker::new().is_some())
            // SAFETY: the window's NSView, as the app's window handle gives
            // it; retained so it outlives this pane.
            .then(|| unsafe { Retained::retain(parent as *mut AnyObject) })
            .flatten();
        Self { parent, view: RefCell::new(None), status: Cell::new(PreviewStatus::Idle) }
    }

    pub(crate) fn has_handler(path: &Path) -> bool {
        path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| ENDINGS.iter().any(|known| known.eq_ignore_ascii_case(ext)))
    }

    pub(crate) fn show(&self, path: &Path) {
        let shown = (|| {
            MainThreadMarker::new()?;
            let url = NSURL::from_file_path(std::path::absolute(path).ok()?)?;
            let view = self.view()?;
            // SAFETY: a QLPreviewView; NSURL is a QLPreviewItem. Hidden until
            // placed.
            unsafe {
                let () = msg_send![&*view, setHidden: true];
                let () = msg_send![&*view, setPreviewItem: &*url];
            }
            Some(())
        })();
        self.status.set(if shown.is_some() { PreviewStatus::Showing } else { PreviewStatus::Failed });
    }

    pub(crate) fn clear(&self) {
        if MainThreadMarker::new().is_some()
            && let Some(view) = self.view.borrow().as_ref()
        {
            let nothing: Option<&AnyObject> = None;
            // SAFETY: a QLPreviewView; nil is no item.
            unsafe {
                let () = msg_send![&**view, setPreviewItem: nothing];
                let () = msg_send![&**view, setHidden: true];
            }
        }
        self.status.set(PreviewStatus::Idle);
    }

    pub(crate) fn place(&self, rect: (i32, i32, i32, i32), visible: bool) {
        if MainThreadMarker::new().is_none() {
            return;
        }
        let (Some(parent), Some(view)) = (&self.parent, self.view.borrow().clone()) else { return };
        // SAFETY: NSView's and NSWindow's methods, of the types AppKit
        // declares.
        unsafe {
            let window: Option<Retained<AnyObject>> = msg_send![&**parent, window];
            let scale: f64 = match &window {
                Some(window) => msg_send![&**window, backingScaleFactor],
                None => 1.0,
            };
            let bounds: NSRect = msg_send![&**parent, bounds];
            let flipped: bool = msg_send![&**parent, isFlipped];
            let (x, y, width, height) = crate::pictures::view_frame(rect, scale, bounds.size.height, flipped);
            let frame = NSRect::new(NSPoint::new(x, y), NSSize::new(width, height));
            let () = msg_send![&*view, setFrame: frame];
            let () = msg_send![&*view, setHidden: !visible];
        }
    }

    pub(crate) fn status(&self) -> PreviewStatus {
        self.status.get()
    }

    /// The QLPreviewView, made and put into the window's view the first
    /// time; `None` without a window or without Quick Look.
    fn view(&self) -> Option<Retained<AnyObject>> {
        if let Some(view) = self.view.borrow().as_ref() {
            return Some(view.clone());
        }
        let parent = self.parent.as_ref()?;
        let class = AnyClass::get(c"QLPreviewView")?;
        // SAFETY: QLPreviewView's initializer and NSView's methods, of the
        // types the headers declare.
        let view: Retained<AnyObject> = unsafe {
            let view: Allocated<AnyObject> = msg_send![class, alloc];
            let view: Option<Retained<AnyObject>> = msg_send![view, initWithFrame: NSRect::ZERO, style: STYLE_NORMAL];
            let view = view?;
            let () = msg_send![&*view, setHidden: true];
            let () = msg_send![&**parent, addSubview: &*view];
            view
        };
        *self.view.borrow_mut() = Some(view.clone());
        Some(view)
    }
}

impl Drop for PreviewPane {
    fn drop(&mut self) {
        if MainThreadMarker::new().is_none() {
            // Not to be touched off the main thread: left to the window.
            return;
        }
        if let Some(view) = self.view.get_mut().take() {
            // SAFETY: a QLPreviewView in the window's view.
            unsafe {
                let () = msg_send![&*view, close];
                let () = msg_send![&*view, removeFromSuperview];
            }
        }
    }
}
