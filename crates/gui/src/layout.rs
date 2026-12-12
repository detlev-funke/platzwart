//! The layout to come back to: which panels were open and how big the
//! docks and the split of the right dock were. Saved whenever it changes,
//! applied at startup.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use platzwart_core::settings;

/// The stamp of the layout written last (one write at a time), and the
/// next stamp to give.
static WRITTEN: Mutex<u64> = Mutex::new(0);
static STAMPS: AtomicU64 = AtomicU64::new(1);

/// Raised when the meaning of the saved values changes; older files keep
/// only what still means the same. 2: Details above the treemap (before:
/// below), so the old split of the right dock no longer fits.
const VERSION: u32 = 2;

#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    /// Widths of the left and right dock, height of the bottom dock.
    pub left: Option<f32>,
    pub right: Option<f32>,
    pub bottom: Option<f32>,
    pub folders: bool,
    pub treemap: bool,
    pub details: bool,
    pub preview: bool,
    pub console: bool,
    /// The Changes panel (see `changes_panel`).
    pub changes: bool,
    /// Sizes of the parts of the right dock, top to bottom (if split).
    pub right_split: Vec<f32>,
    /// The first preview's pin (the Preview panel's).
    pub first_preview: PreviewPin,
    /// The previews opened beside the first, with their pins.
    pub more_previews: Vec<PreviewPin>,
}

/// Whether a preview is pinned, and the file it keeps.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PreviewPin {
    pub pinned: bool,
    pub file: Option<PathBuf>,
}

impl PreviewPin {
    /// `0`, or `1` and after a tab the file kept (left out if its name has
    /// a line break).
    fn to_text(&self) -> String {
        let file = self.file.as_ref().map(|f| f.to_string_lossy()).filter(|f| !f.contains(['\n', '\r']));
        match (self.pinned, file) {
            (false, _) => "0".into(),
            (true, None) => "1".into(),
            (true, Some(file)) => format!("1\t{file}"),
        }
    }

    fn parse(value: &str) -> Self {
        let (flag, file) = value.split_once('\t').map_or((value, None), |(flag, file)| (flag, Some(file)));
        let pinned = flag.trim() == "1";
        Self { pinned, file: file.filter(|f| pinned && !f.is_empty()).map(PathBuf::from) }
    }
}

impl Default for Layout {
    fn default() -> Self {
        Self { left: None, right: None, bottom: None, folders: true, treemap: true, details: true, preview: false, console: false, changes: false, right_split: Vec::new(), first_preview: PreviewPin::default(), more_previews: Vec::new() }
    }
}

impl Layout {
    /// The saved layout, or `None` the first time.
    pub fn load() -> Option<Self> {
        let text = settings::read(FILE)?;
        Some(Self::parse(&text))
    }

    pub fn save(&self) {
        let _ = settings::write(FILE, &self.to_text());
    }

    /// A stamp for a layout about to be written: newer than all before.
    pub fn stamp() -> u64 {
        STAMPS.fetch_add(1, Ordering::Relaxed)
    }

    /// Writes it – unless a newer one (by [`Self::stamp`]) was written
    /// already: written on threads, they may come in any order.
    pub fn save_stamped(&self, stamp: u64) -> bool {
        let mut written = WRITTEN.lock().unwrap_or_else(PoisonError::into_inner);
        if stamp <= *written {
            return false;
        }
        self.save();
        *written = stamp;
        true
    }

    pub fn to_text(&self) -> String {
        let size = |v: Option<f32>| v.map(|v| format!("{v:.0}")).unwrap_or_default();
        let flag = |b: bool| if b { "1" } else { "0" };
        let split: Vec<String> = self.right_split.iter().map(|v| format!("{v:.0}")).collect();
        let more: String = self.more_previews.iter().map(|pin| format!("more_preview={}\n", pin.to_text())).collect();
        format!(
            "version={VERSION}\nleft={}\nright={}\nbottom={}\nfolders={}\ntreemap={}\ndetails={}\npreview={}\nconsole={}\nchanges={}\nright_split={}\nfirst_preview={}\n{more}",
            size(self.left),
            size(self.right),
            size(self.bottom),
            flag(self.folders),
            flag(self.treemap),
            flag(self.details),
            flag(self.preview),
            flag(self.console),
            flag(self.changes),
            split.join(","),
            self.first_preview.to_text(),
        )
    }

    pub fn parse(text: &str) -> Self {
        let mut layout = Self::default();
        let mut version = 1;
        for line in text.lines() {
            let Some((key, value)) = line.split_once('=') else { continue };
            let size = value.trim().parse::<f32>().ok().filter(|v| *v > 0.0);
            let flag = value.trim() != "0";
            match key.trim() {
                "version" => version = value.trim().parse().unwrap_or(1),
                "left" => layout.left = size,
                "right" => layout.right = size,
                "bottom" => layout.bottom = size,
                "folders" => layout.folders = flag,
                "treemap" => layout.treemap = flag,
                "details" => layout.details = flag,
                "preview" => layout.preview = flag,
                "console" => layout.console = flag,
                "changes" => layout.changes = flag,
                "first_preview" => layout.first_preview = PreviewPin::parse(value),
                "more_preview" => layout.more_previews.push(PreviewPin::parse(value)),
                "right_split" => {
                    layout.right_split = value.split(',').filter_map(|v| v.trim().parse::<f32>().ok()).collect();
                }
                _ => {}
            }
        }
        if version < VERSION {
            layout.right_split.clear();
        }
        layout
    }
}

const FILE: &str = "layout.txt";

#[cfg(test)]
mod tests {
    use super::{Layout, PreviewPin};
    use std::path::PathBuf;

    /// Written on threads in any order, an older layout never goes over a
    /// newer one.
    #[test]
    fn an_older_layout_is_not_written_over_a_newer() {
        let layout = Layout::default();
        let (older, newer) = (Layout::stamp(), Layout::stamp());
        layout.save_stamped(newer);
        assert!(!layout.save_stamped(older), "the older one comes too late");
        // A newer one is written (unless a test beside this one wrote an
        // even newer one meanwhile).
        let newest = Layout::stamp();
        assert!(layout.save_stamped(newest) || *super::WRITTEN.lock().unwrap() > newest);
    }

    #[test]
    fn survives_a_round_trip() {
        let layout = Layout {
            left: Some(312.0),
            right: Some(480.0),
            bottom: None,
            folders: true,
            treemap: false,
            details: true,
            preview: true,
            console: true,
            changes: true,
            right_split: vec![400.0, 260.0],
            first_preview: PreviewPin { pinned: true, file: Some(PathBuf::from(if cfg!(windows) { r"C:\Bilder\a=b.jpg" } else { "/Bilder/a=b.jpg" })) },
            more_previews: vec![PreviewPin::default(), PreviewPin { pinned: true, file: None }],
        };
        assert_eq!(Layout::parse(&layout.to_text()), layout);
        assert_eq!(Layout::parse(""), Layout::default());
        // A file from before Details moved to the top keeps all but the split.
        let old = Layout::parse("left=300\nright_split=500,320\n");
        assert_eq!(old.left, Some(300.0));
        assert!(old.right_split.is_empty());
    }
}
