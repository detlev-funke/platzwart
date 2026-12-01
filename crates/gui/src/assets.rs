//! The asset source: gpui-component's default icons plus the Lucide icons
//! Platzwart uses on top. Without a registered source no icon is drawn.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        ArrowUp,
        CalendarDays,
        CaseSensitive,
        ChevronDown,
        ChevronUp,
        Cloud,
        ExternalLink,
        File,
        FileArchive,
        FileCode,
        FileSpreadsheet,
        FileText,
        Film,
        Folder,
        FolderOpen,
        HardDrive,
        Image,
        List,
        Monitor,
        Music,
        Regex,
        Star,
        Usb,
        WholeWord
    ]
);

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}
