//! The layout to come back to: which panels were open and how big the
//! docks and the split of the right dock were. Saved whenever it changes,
//! applied at startup.

use platzwart_core::browse;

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
    /// Sizes of the parts of the right dock, top to bottom (if split).
    pub right_split: Vec<f32>,
}

impl Default for Layout {
    fn default() -> Self {
        Self { left: None, right: None, bottom: None, folders: true, treemap: true, details: true, preview: false, console: false, right_split: Vec::new() }
    }
}

impl Layout {
    /// The saved layout, or `None` the first time.
    pub fn load() -> Option<Self> {
        // Tests start with the default layout.
        let text = std::fs::read_to_string(file().filter(|_| !cfg!(test))?).ok()?;
        Some(Self::parse(&text))
    }

    pub fn save(&self) {
        // Tests must not touch the real settings.
        if let Some(file) = file().filter(|_| !cfg!(test)) {
            if let Some(dir) = file.parent() {
                let _ = std::fs::create_dir_all(dir);
            }
            let _ = std::fs::write(file, self.to_text());
        }
    }

    pub fn to_text(&self) -> String {
        let size = |v: Option<f32>| v.map(|v| format!("{v:.0}")).unwrap_or_default();
        let flag = |b: bool| if b { "1" } else { "0" };
        let split: Vec<String> = self.right_split.iter().map(|v| format!("{v:.0}")).collect();
        format!(
            "version={VERSION}\nleft={}\nright={}\nbottom={}\nfolders={}\ntreemap={}\ndetails={}\npreview={}\nconsole={}\nright_split={}\n",
            size(self.left),
            size(self.right),
            size(self.bottom),
            flag(self.folders),
            flag(self.treemap),
            flag(self.details),
            flag(self.preview),
            flag(self.console),
            split.join(","),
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

fn file() -> Option<std::path::PathBuf> {
    browse::config_dir().map(|d| d.join("layout.txt"))
}

#[cfg(test)]
mod tests {
    use super::Layout;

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
            right_split: vec![400.0, 260.0],
        };
        assert_eq!(Layout::parse(&layout.to_text()), layout);
        assert_eq!(Layout::parse(""), Layout::default());
        // A file from before Details moved to the top keeps all but the split.
        let old = Layout::parse("left=300\nright_split=500,320\n");
        assert_eq!(old.left, Some(300.0));
        assert!(old.right_split.is_empty());
    }
}
