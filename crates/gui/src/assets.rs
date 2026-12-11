//! The asset source: gpui-component's default icons plus the Lucide icons
//! Platzwart uses on top. Without a registered source no icon is drawn.

use std::borrow::Cow;

use gpui_kit::{AssetSource, Result, SharedString};

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        AppWindow,
        Archive,
        ArrowDownUp,
        ArrowLeft,
        ArrowRight,
        ArrowUp,
        CalendarDays,
        CircleStop,
        CaseSensitive,
        ChevronRight,
        Columns3,
        ChevronDown,
        ChevronUp,
        Clipboard,
        ClipboardCopy,
        ClipboardList,
        ClipboardPaste,
        Copy,
        Ellipsis,
        Binary,
        Eye,
        EyeOff,
        Cloud,
        Code,
        ExternalLink,
        Clock,
        Hash,
        File,
        FileType,
        FileArchive,
        FileCode,
        FileSpreadsheet,
        FileText,
        Film,
        Folder,
        FolderInput,
        GitBranch,
        FolderOpen,
        FolderRoot,
        FolderSearch,
        Funnel,
        Grip,
        GripHorizontal,
        HardDrive,
        House,
        Image,
        Info,
        LayoutGrid,
        LayoutList,
        List,
        ListIndentIncrease,
        Monitor,
        Music,
        PackageOpen,
        PanelRight,
        Pencil,
        Pin,
        PinOff,
        Plus,
        RefreshCw,
        Regex,
        ReplaceAll,
        Scissors,
        Search,
        Images,
        Key,
        KeyRound,
        Lock,
        LockOpen,
        Server,
        Wifi,
        Smartphone,
        Send,
        Settings,
        ShieldCheck,
        SquareTerminal,
        Star,
        TextCursorInput,
        TextWrap,
        Undo2,
        Trash,
        Usb,
        WholeWord,
        Wrench,
        X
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
