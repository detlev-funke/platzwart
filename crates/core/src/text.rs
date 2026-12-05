//! What counts as text: the one rule the content search and the preview
//! share, so a file the preview shows as text is also searched as text.

use std::borrow::Cow;

/// `bytes` as text: UTF-16 with a byte order mark (either order), else
/// UTF-8 with or without one (what is not valid UTF-8 becomes `�`). `None`
/// for binary data: a NUL byte in the first 8 KiB of what is not UTF-16.
pub fn decode(bytes: &[u8]) -> Option<Cow<'_, str>> {
    if let Some(rest) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|&c| u16::from_le_bytes(c)).collect();
        return Some(Cow::Owned(String::from_utf16_lossy(&units)));
    }
    if let Some(rest) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = rest.as_chunks::<2>().0.iter().map(|&c| u16::from_be_bytes(c)).collect();
        return Some(Cow::Owned(String::from_utf16_lossy(&units)));
    }
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if bytes[..bytes.len().min(8192)].contains(&0) {
        return None;
    }
    Some(String::from_utf8_lossy(bytes))
}

#[cfg(test)]
mod tests {
    use super::decode;

    #[test]
    fn text_and_binary() {
        assert_eq!(decode(b"\xEF\xBB\xBFHallo").as_deref(), Some("Hallo"));
        assert_eq!(decode(&[0xFF, 0xFE, b'H', 0, b'i', 0]).as_deref(), Some("Hi"));
        assert_eq!(decode(&[0xFE, 0xFF, 0, b'H', 0, b'i']).as_deref(), Some("Hi"));
        assert_eq!(decode(b"PNG\0\0binary"), None);
        assert_eq!(decode(b"").as_deref(), Some(""));
    }
}
