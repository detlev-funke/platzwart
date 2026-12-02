//! Thumbnails as Explorer shows them in its large views: from the system's
//! thumbnail cache, made by the thumbnail handler of the type when missing
//! (images, videos, PDFs, Office files …), else the file's large icon.

use std::path::Path;

use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{DeleteObject, HGDIOBJ};
use windows::Win32::System::Com::IBindCtx;
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF, SIIGBF_RESIZETOFIT, SIIGBF_THUMBNAILONLY,
};
use windows::core::PCWSTR;

use super::{com, icon, path};
use crate::Icon;

pub(crate) fn thumbnail(file: &Path, size: u32, only_thumbnail: bool) -> Option<Icon> {
    com::ensure_initialized();
    let wide = path::wide_nul(file.as_os_str())?;
    let flags: SIIGBF = if only_thumbnail { SIIGBF_RESIZETOFIT | SIIGBF_THUMBNAILONLY } else { SIIGBF_RESIZETOFIT };
    let size = size.clamp(16, 1024) as i32;
    // SAFETY: COM is initialized on this thread; `wide` is NUL-terminated
    // and outlives the call; the bitmap returned is ours and deleted below.
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>).ok()?;
        let bitmap = factory.GetImage(SIZE { cx: size, cy: size }, flags).ok()?;
        let picture = icon::menu_bitmap_to_icon(bitmap.0);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        picture
    }
}
