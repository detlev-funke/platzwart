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
    // Up to the largest size the system's thumbnail cache keeps.
    let size = size.clamp(16, 2560) as i32;
    // SAFETY: COM is initialized on this thread; `wide` is NUL-terminated
    // and outlives the call.
    let factory: IShellItemImageFactory =
        unsafe { SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None::<&IBindCtx>).ok()? };
    // Asked for "thumbnail or icon" at once, the shell often gives the icon
    // for a file it has no thumbnail cached of (photos never opened in
    // Explorer): ask for the thumbnail – made by the type's handler when
    // missing – and only then for the icon.
    let thumbnail = image(&factory, size, SIIGBF_RESIZETOFIT | SIIGBF_THUMBNAILONLY);
    if only_thumbnail || thumbnail.is_some() {
        return thumbnail;
    }
    image(&factory, size, SIIGBF_RESIZETOFIT)
}

fn image(factory: &IShellItemImageFactory, size: i32, flags: SIIGBF) -> Option<Icon> {
    // SAFETY: the factory was made on this thread (COM initialized); the
    // bitmap returned is ours and deleted below.
    unsafe {
        let bitmap = factory.GetImage(SIZE { cx: size, cy: size }, flags).ok()?;
        let picture = icon::menu_bitmap_to_icon(bitmap.0);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        picture
    }
}
