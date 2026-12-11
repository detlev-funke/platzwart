//! What counts as text: the one rule the content search and the preview
//! share, so a file the preview shows as text is also searched as text.
//! And how a text file is written – its encoding, byte order mark and line
//! endings –, so that the preview can write it back the same way.

use std::borrow::Cow;
use std::io::{self, Write as _};
use std::path::Path;
use std::time::SystemTime;
use std::sync::OnceLock;

/// How much of the start decides between text and binary data.
const SAMPLE: usize = 8192;

/// How a text file's bytes are characters.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Encoding {
    /// UTF-8.
    Utf8,
    /// UTF-16, little end first (what Windows writes).
    Utf16Le,
    /// UTF-16, big end first.
    Utf16Be,
    /// A code page of the web's standard (Windows-125x, ISO 8859, KOI8,
    /// Shift_JIS, GBK, Big5, EUC-KR).
    Legacy(&'static encoding_rs::Encoding),
    /// The DOS code page of the USA.
    Dos437,
    /// The DOS code page of Western Europe.
    Dos850,
}

impl Encoding {
    /// Its name as shown: "UTF-8", "windows-1252", "DOS 850" …
    pub fn name(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Utf16Le => "UTF-16 LE",
            Encoding::Utf16Be => "UTF-16 BE",
            Encoding::Legacy(encoding) => encoding.name(),
            Encoding::Dos437 => "DOS 437",
            Encoding::Dos850 => "DOS 850",
        }
    }

    /// The encodings a text can be read as, the Unicode ones first.
    pub fn choices() -> Vec<Encoding> {
        use encoding_rs as e;
        let mut all = vec![Encoding::Utf8, Encoding::Utf16Le, Encoding::Utf16Be];
        all.extend(
            [
                e::WINDOWS_1252,
                e::WINDOWS_1250,
                e::WINDOWS_1251,
                e::WINDOWS_1253,
                e::WINDOWS_1254,
                e::WINDOWS_1257,
                e::ISO_8859_15,
                e::ISO_8859_2,
                e::KOI8_R,
                e::SHIFT_JIS,
                e::GBK,
                e::BIG5,
                e::EUC_KR,
            ]
            .map(Encoding::Legacy),
        );
        all.extend([Encoding::Dos437, Encoding::Dos850]);
        // The system's own code page is among them, wherever it is.
        if !all.contains(&Encoding::fallback()) {
            all.insert(3, Encoding::fallback());
        }
        all
    }

    /// What text that is not UTF-8 is read as: the system's code page on
    /// Windows (Windows-1252 in Western Europe), else Windows-1252.
    pub fn fallback() -> Encoding {
        static FALLBACK: OnceLock<Encoding> = OnceLock::new();
        *FALLBACK.get_or_init(|| Encoding::Legacy(system_code_page()))
    }
}

#[cfg(windows)]
fn system_code_page() -> &'static encoding_rs::Encoding {
    // SAFETY: no arguments, no state.
    let page = unsafe { windows_sys::Win32::Globalization::GetACP() };
    code_page(page).unwrap_or(encoding_rs::WINDOWS_1252)
}

#[cfg(not(windows))]
fn system_code_page() -> &'static encoding_rs::Encoding {
    encoding_rs::WINDOWS_1252
}

/// The encoding of a Windows code page number (1252 …), if there is one.
#[cfg_attr(not(windows), allow(dead_code))]
fn code_page(page: u32) -> Option<&'static encoding_rs::Encoding> {
    use encoding_rs as e;
    Some(match page {
        874 => e::WINDOWS_874,
        932 => e::SHIFT_JIS,
        936 => e::GBK,
        949 => e::EUC_KR,
        950 => e::BIG5,
        1250 => e::WINDOWS_1250,
        1251 => e::WINDOWS_1251,
        1252 => e::WINDOWS_1252,
        1253 => e::WINDOWS_1253,
        1254 => e::WINDOWS_1254,
        1255 => e::WINDOWS_1255,
        1256 => e::WINDOWS_1256,
        1257 => e::WINDOWS_1257,
        1258 => e::WINDOWS_1258,
        _ => return None,
    })
}

/// A text read: the characters and how they were written.
#[derive(Clone, Debug, PartialEq)]
pub struct Decoded {
    /// The characters.
    pub text: String,
    /// What they were read as.
    pub encoding: Encoding,
    /// It began with a byte order mark (left out of `text`).
    pub bom: bool,
}

/// How `bytes` are text – the encoding and whether a byte order mark
/// begins them –, or `None` for binary data:
/// - a byte order mark tells UTF-8 or UTF-16;
/// - UTF-16 without one shows by its zero bytes, every other one, in text
///   of mostly Latin letters;
/// - otherwise a NUL byte in the first 8 KiB means binary data;
/// - UTF-8, also with some bytes that are not (more valid characters
///   beyond ASCII than broken ones);
/// - else the system's code page ([`Encoding::fallback`]) – unless more
///   than 1 % of the first 8 KiB are control characters: binary data.
pub fn detect(bytes: &[u8]) -> Option<(Encoding, bool)> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Some((Encoding::Utf8, true));
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        return Some((Encoding::Utf16Le, true));
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        return Some((Encoding::Utf16Be, true));
    }
    let sample = &bytes[..bytes.len().min(SAMPLE)];
    if let Some(encoding) = utf16_without_bom(sample) {
        return Some((encoding, false));
    }
    if sample.contains(&0) {
        return None;
    }
    if mostly_utf8(bytes) {
        return Some((Encoding::Utf8, false));
    }
    let controls = sample.iter().filter(|&&b| is_control(char::from(b))).count();
    (controls * 100 <= sample.len()).then_some((Encoding::fallback(), false))
}

/// A control character that text does not have: not a tab, a line break,
/// a form feed, an escape (colours in logs) or DOS's end of file.
fn is_control(c: char) -> bool {
    (c < ' ' && !matches!(c, '\t' | '\n' | '\r' | '\x0b' | '\x0c' | '\x1a' | '\x1b')) || c == '\x7f'
}

/// UTF-16 of mostly Latin letters: one of each two bytes zero (at least
/// 40 % of the high bytes, at most 2 % of the low ones) – and few control
/// characters, unlike a table of small numbers.
fn utf16_without_bom(sample: &[u8]) -> Option<Encoding> {
    let pairs = sample.len() / 2;
    if pairs < 2 {
        return None;
    }
    let (mut first, mut second) = (0, 0);
    for pair in sample.as_chunks::<2>().0 {
        first += usize::from(pair[0] == 0);
        second += usize::from(pair[1] == 0);
    }
    let encoding = if second * 10 >= pairs * 4 && first * 50 <= pairs {
        Encoding::Utf16Le
    } else if first * 10 >= pairs * 4 && second * 50 <= pairs {
        Encoding::Utf16Be
    } else {
        return None;
    };
    let text = utf16(sample, encoding == Encoding::Utf16Le);
    let odd = text.chars().filter(|&c| is_control(c) || c == char::REPLACEMENT_CHARACTER).count();
    (odd * 100 <= text.chars().count()).then_some(encoding)
}

/// Valid UTF-8 – a character cut at the end too (a file read only in
/// part) –, or more characters beyond ASCII than broken bytes in it.
fn mostly_utf8(bytes: &[u8]) -> bool {
    match std::str::from_utf8(bytes) {
        Ok(_) => true,
        Err(err) if err.error_len().is_none() => true,
        Err(_) => {
            let (mut wide, mut broken) = (0usize, 0usize);
            for chunk in bytes.utf8_chunks() {
                wide += chunk.valid().chars().filter(|c| !c.is_ascii()).count();
                broken += usize::from(!chunk.invalid().is_empty());
            }
            wide > broken
        }
    }
}

fn utf16(bytes: &[u8], little: bool) -> String {
    let units: Vec<u16> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| if little { u16::from_le_bytes(pair) } else { u16::from_be_bytes(pair) })
        .collect();
    String::from_utf16_lossy(&units)
}

/// `bytes` as text, or `None` for binary data (see [`detect`]). What the
/// encoding has no character for becomes `�`.
pub fn decode(bytes: &[u8]) -> Option<Cow<'_, str>> {
    let (encoding, bom) = detect(bytes)?;
    Some(decode_cow(bytes, encoding, bom))
}

/// `bytes` as text (see [`detect`]), with how they were written; `None`
/// for binary data.
pub fn read(bytes: &[u8]) -> Option<Decoded> {
    let (encoding, _) = detect(bytes)?;
    Some(decode_as(bytes, encoding))
}

/// `bytes` read as `encoding` (a byte order mark of it left out).
pub fn decode_as(bytes: &[u8], encoding: Encoding) -> Decoded {
    let bom = match encoding {
        Encoding::Utf8 => bytes.starts_with(&[0xEF, 0xBB, 0xBF]),
        Encoding::Utf16Le => bytes.starts_with(&[0xFF, 0xFE]),
        Encoding::Utf16Be => bytes.starts_with(&[0xFE, 0xFF]),
        _ => false,
    };
    Decoded { text: decode_cow(bytes, encoding, bom).into_owned(), encoding, bom }
}

fn decode_cow(bytes: &[u8], encoding: Encoding, bom: bool) -> Cow<'_, str> {
    let skip = match (encoding, bom) {
        (Encoding::Utf8, true) => 3,
        (Encoding::Utf16Le | Encoding::Utf16Be, true) => 2,
        _ => 0,
    };
    let bytes = &bytes[skip.min(bytes.len())..];
    match encoding {
        Encoding::Utf8 => String::from_utf8_lossy(bytes),
        Encoding::Utf16Le => Cow::Owned(utf16(bytes, true)),
        Encoding::Utf16Be => Cow::Owned(utf16(bytes, false)),
        Encoding::Legacy(encoding) => encoding.decode_without_bom_handling(bytes).0,
        Encoding::Dos437 => Cow::Owned(bytes.iter().map(|&b| dos_char(&DOS_437, b)).collect()),
        Encoding::Dos850 => Cow::Owned(bytes.iter().map(|&b| dos_char(&DOS_850, b)).collect()),
    }
}

/// `text` written in `encoding` (after a byte order mark with `bom`, for
/// UTF-8 and UTF-16); `None` if the encoding lacks one of its characters.
pub fn encode(text: &str, encoding: Encoding, bom: bool) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(text.len() + 3);
    match encoding {
        Encoding::Utf8 => {
            if bom {
                out.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
            }
            out.extend_from_slice(text.as_bytes());
        }
        Encoding::Utf16Le | Encoding::Utf16Be => {
            let little = encoding == Encoding::Utf16Le;
            let unit = |u: u16| if little { u.to_le_bytes() } else { u.to_be_bytes() };
            if bom {
                out.extend_from_slice(&unit(0xFEFF));
            }
            for u in text.encode_utf16() {
                out.extend_from_slice(&unit(u));
            }
        }
        Encoding::Legacy(legacy) => {
            let (bytes, used, unmappable) = legacy.encode(text);
            if unmappable || used != legacy {
                return None;
            }
            out.extend_from_slice(&bytes);
        }
        Encoding::Dos437 | Encoding::Dos850 => {
            let table = if encoding == Encoding::Dos437 { &DOS_437 } else { &DOS_850 };
            let reverse = dos_reverse(encoding == Encoding::Dos437, table);
            for c in text.chars() {
                if c.is_ascii() {
                    out.push(c as u8);
                } else {
                    let ix = reverse.binary_search_by_key(&c, |&(c, _)| c).ok()?;
                    out.push(reverse[ix].1);
                }
            }
        }
    }
    Some(out)
}

/// Whether `bytes`, read as `decoded` says, are written back as they are:
/// nothing was replaced, no byte order mark lost or added.
pub fn round_trips(bytes: &[u8], decoded: &Decoded) -> bool {
    encode(&decoded.text, decoded.encoding, decoded.bom).is_some_and(|again| again == bytes)
}

/// How lines end in a text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineEnding {
    /// No line break at all.
    None,
    /// Unix: `\n`.
    Lf,
    /// Windows: `\r\n`.
    CrLf,
    /// Old Macs: `\r`.
    Cr,
    /// More than one kind.
    Mixed,
}

impl LineEnding {
    /// As shown: "LF", "CRLF" …; empty without line breaks.
    pub fn name(self) -> &'static str {
        match self {
            LineEnding::None => "",
            LineEnding::Lf => "LF",
            LineEnding::CrLf => "CRLF",
            LineEnding::Cr => "CR",
            LineEnding::Mixed => "CRLF/LF",
        }
    }
}

/// How the lines of `text` end.
pub fn line_ending(text: &str) -> LineEnding {
    let bytes = text.as_bytes();
    let (mut lf, mut crlf, mut cr) = (false, false, false);
    let mut ix = 0;
    while ix < bytes.len() {
        match bytes[ix] {
            b'\r' if bytes.get(ix + 1) == Some(&b'\n') => {
                crlf = true;
                ix += 1;
            }
            b'\r' => cr = true,
            b'\n' => lf = true,
            _ => {}
        }
        ix += 1;
    }
    match (lf, crlf, cr) {
        (false, false, false) => LineEnding::None,
        (true, false, false) => LineEnding::Lf,
        (false, true, false) => LineEnding::CrLf,
        (false, false, true) => LineEnding::Cr,
        _ => LineEnding::Mixed,
    }
}

/// `text` with the line breaks typed (`\n`) as the file's own: in a file
/// of CRLF lines `\r\n`, of CR lines `\r`. Files of mixed lines (or none)
/// keep what they have.
pub fn with_line_ending(text: &str, ending: LineEnding) -> Cow<'_, str> {
    let new = match ending {
        LineEnding::CrLf => "\r\n",
        LineEnding::Cr => "\r",
        _ => return Cow::Borrowed(text),
    };
    let bytes = text.as_bytes();
    let lone = |ix: usize| bytes[ix] == b'\n' && (ix == 0 || bytes[ix - 1] != b'\r');
    if !(0..bytes.len()).any(lone) {
        return Cow::Borrowed(text);
    }
    let mut out = String::with_capacity(text.len() + text.len() / 32);
    let mut from = 0;
    for ix in (0..bytes.len()).filter(|&ix| lone(ix)) {
        out.push_str(&text[from..ix]);
        out.push_str(new);
        from = ix + 1;
    }
    out.push_str(&text[from..]);
    Cow::Owned(out)
}

/// When a file was changed last, and its size: whether someone else
/// changed it since it was read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    /// When it was changed last (if the system tells).
    pub modified: Option<SystemTime>,
    /// Its size.
    pub len: u64,
}

impl Stamp {
    /// The file's as it is now (blocking).
    pub fn of(path: &Path) -> io::Result<Self> {
        Ok(Self::from(&std::fs::metadata(path)?))
    }
}

impl From<&std::fs::Metadata> for Stamp {
    fn from(meta: &std::fs::Metadata) -> Self {
        Self { modified: meta.modified().ok(), len: meta.len() }
    }
}

/// Why text was not saved.
#[derive(Debug)]
pub enum SaveError {
    /// It holds a character the encoding has none for.
    Unwritable,
    /// Reading or writing failed.
    Io(io::Error),
}

/// Writes `text` over the file at `path` (blocking): as `encoding` (with a
/// byte order mark if `bom`), its typed line breaks as the file's own (see
/// [`with_line_ending`]). Safely: to a new file beside it first, which then
/// takes the old one's place – on Windows keeping its attributes, rights
/// and creation time –, so a failure in between leaves the old file whole.
/// Gives the file's new [`Stamp`].
pub fn save(path: &Path, text: &str, encoding: Encoding, bom: bool, ending: LineEnding) -> Result<Stamp, SaveError> {
    let text = with_line_ending(text, ending);
    let bytes = encode(&text, encoding, bom).ok_or(SaveError::Unwritable)?;
    // A link: the file it leads to.
    let path = std::fs::canonicalize(path).map_err(SaveError::Io)?;
    replace_file(&path, &bytes).map_err(SaveError::Io)?;
    Stamp::of(&path).map_err(SaveError::Io)
}

/// Puts `bytes` in the place of the file at `path` (blocking), by way of a
/// new file beside it.
fn replace_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let new = path.with_file_name(format!(".{name}.platzwart-{}.tmp", std::process::id()));
    let written = (|| {
        let mut file = std::fs::File::create(&new)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        put_in_place(&new, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    written
}

#[cfg(windows)]
fn put_in_place(new: &Path, path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::{REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW};
    let wide = |p: &Path| p.as_os_str().encode_wide().chain(std::iter::once(0)).collect::<Vec<u16>>();
    let (target, source) = (wide(path), wide(new));
    // SAFETY: both paths are NUL-terminated wide strings that live through
    // the call; the backup name and the reserved pointers may be null.
    let replaced = unsafe {
        ReplaceFileW(target.as_ptr(), source.as_ptr(), std::ptr::null(), REPLACEFILE_IGNORE_MERGE_ERRORS, std::ptr::null(), std::ptr::null())
    };
    if replaced != 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    // Gone meanwhile: the new file is the file now.
    if !path.exists() {
        return std::fs::rename(new, path);
    }
    Err(err)
}

#[cfg(not(windows))]
fn put_in_place(new: &Path, path: &Path) -> io::Result<()> {
    if let Ok(meta) = std::fs::metadata(path) {
        std::fs::set_permissions(new, meta.permissions())?;
    }
    std::fs::rename(new, path)
}

fn dos_char(table: &[char; 128], b: u8) -> char {
    if b < 0x80 { char::from(b) } else { table[usize::from(b - 0x80)] }
}

/// A DOS table's characters with their bytes, sorted by character.
fn dos_reverse(us: bool, table: &[char; 128]) -> &'static [(char, u8)] {
    static US: OnceLock<Vec<(char, u8)>> = OnceLock::new();
    static WEST: OnceLock<Vec<(char, u8)>> = OnceLock::new();
    (if us { &US } else { &WEST }).get_or_init(|| {
        let mut all: Vec<(char, u8)> = table.iter().enumerate().map(|(ix, &c)| (c, 0x80 + ix as u8)).collect();
        all.sort_unstable();
        all
    })
}

/// Code page 437: bytes 0x80 to 0xFF.
const DOS_437: [char; 128] = [
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å', //
    'É', 'æ', 'Æ', 'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ', //
    'á', 'í', 'ó', 'ú', 'ñ', 'Ñ', 'ª', 'º', '¿', '⌐', '¬', '½', '¼', '¡', '«', '»', //
    '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕', '╣', '║', '╗', '╝', '╜', '╛', '┐', //
    '└', '┴', '┬', '├', '─', '┼', '╞', '╟', '╚', '╔', '╩', '╦', '╠', '═', '╬', '╧', //
    '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█', '▄', '▌', '▐', '▀', //
    'α', 'ß', 'Γ', 'π', 'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ', '∞', 'φ', 'ε', '∩', //
    '≡', '±', '≥', '≤', '⌠', '⌡', '÷', '≈', '°', '∙', '·', '√', 'ⁿ', '²', '■', '\u{a0}',
];

/// Code page 850: bytes 0x80 to 0xFF.
const DOS_850: [char; 128] = [
    'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å', //
    'É', 'æ', 'Æ', 'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', 'ø', '£', 'Ø', '×', 'ƒ', //
    'á', 'í', 'ó', 'ú', 'ñ', 'Ñ', 'ª', 'º', '¿', '®', '¬', '½', '¼', '¡', '«', '»', //
    '░', '▒', '▓', '│', '┤', 'Á', 'Â', 'À', '©', '╣', '║', '╗', '╝', '¢', '¥', '┐', //
    '└', '┴', '┬', '├', '─', '┼', 'ã', 'Ã', '╚', '╔', '╩', '╦', '╠', '═', '╬', '¤', //
    'ð', 'Ð', 'Ê', 'Ë', 'È', 'ı', 'Í', 'Î', 'Ï', '┘', '┌', '█', '▄', '¦', 'Ì', '▀', //
    'Ó', 'ß', 'Ô', 'Ò', 'õ', 'Õ', 'µ', 'þ', 'Þ', 'Ú', 'Û', 'Ù', 'ý', 'Ý', '¯', '´', //
    '\u{ad}', '±', '‗', '¾', '¶', '§', '÷', '¸', '°', '¨', '·', '¹', '³', '²', '■', '\u{a0}',
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_and_binary() {
        assert_eq!(decode(b"\xEF\xBB\xBFHallo").as_deref(), Some("Hallo"));
        assert_eq!(decode(&[0xFF, 0xFE, b'H', 0, b'i', 0]).as_deref(), Some("Hi"));
        assert_eq!(decode(&[0xFE, 0xFF, 0, b'H', 0, b'i']).as_deref(), Some("Hi"));
        assert_eq!(decode(b"PNG\0\0binary"), None);
        assert_eq!(decode(b"").as_deref(), Some(""));
    }

    /// UTF-16 without a byte order mark, by its zero bytes – not a table
    /// of small numbers, which has them too.
    #[test]
    fn utf16_without_bom() {
        let le: Vec<u8> = "Grüße, Welt\r\n".encode_utf16().flat_map(u16::to_le_bytes).collect();
        let be: Vec<u8> = "Grüße, Welt\r\n".encode_utf16().flat_map(u16::to_be_bytes).collect();
        assert_eq!(detect(&le), Some((Encoding::Utf16Le, false)));
        assert_eq!(detect(&be), Some((Encoding::Utf16Be, false)));
        assert_eq!(decode(&le).as_deref(), Some("Grüße, Welt\r\n"));
        let numbers: Vec<u8> = (1u16..200).map(|n| n % 20).flat_map(u16::to_le_bytes).collect();
        assert_eq!(detect(&numbers), None);
    }

    /// Not UTF-8: the system's code page – unless it is full of control
    /// characters. A broken byte among many valid characters stays UTF-8.
    #[test]
    fn code_page_or_binary() {
        let ansi = b"Gr\xfc\xdfe aus K\xf6ln\r\n";
        assert_eq!(detect(ansi), Some((Encoding::fallback(), false)));
        assert_eq!(decode_as(ansi, Encoding::Legacy(encoding_rs::WINDOWS_1252)).text, "Grüße aus Köln\r\n");
        let noise: Vec<u8> = (0..400u32).map(|n| (n * 37 % 251 + 1) as u8).collect();
        assert_eq!(detect(&noise), None, "control characters: binary");
        let mostly = "äöü ÄÖÜ ß éèê – fast alles UTF-8 \u{1F600}".as_bytes().iter().copied().chain([0xFF]).collect::<Vec<u8>>();
        assert_eq!(detect(&mostly), Some((Encoding::Utf8, false)));
        // A character cut at the end (read only in part) is no reason to doubt.
        assert_eq!(detect(&"Grüße".as_bytes()[..3]), Some((Encoding::Utf8, false)));
    }

    /// Written back, every encoding gives the same bytes; what it lacks a
    /// character for is refused.
    #[test]
    fn encodings_round_trip() {
        let samples: &[(&[u8], Encoding)] = &[
            (b"\xEF\xBB\xBFmit BOM \xc3\xa4\n", Encoding::Utf8),
            ("ohne BOM ä\n".as_bytes(), Encoding::Utf8),
            (&[0xFF, 0xFE, b'a', 0, 0xE4, 0], Encoding::Utf16Le),
            (&[0, b'a', 0, 0xE4], Encoding::Utf16Be),
            (b"Gr\xfc\xdfe \x80", Encoding::Legacy(encoding_rs::WINDOWS_1252)),
            (b"\x84\x94\x81 \xc9\xcd\xbb", Encoding::Dos437),
            (b"\x84\x94\x81 \x9b\xd5", Encoding::Dos850),
        ];
        for &(bytes, encoding) in samples {
            let decoded = decode_as(bytes, encoding);
            assert!(round_trips(bytes, &decoded), "{encoding:?}: {:?}", decoded.text);
        }
        assert_eq!(decode_as(b"\x84\x94\x81\xc9\xcd\xbb", Encoding::Dos437).text, "äöü╔═╗");
        assert_eq!(decode_as(b"\x9b\xd5", Encoding::Dos850).text, "øı");
        assert_eq!(encode("€ und 中", Encoding::Legacy(encoding_rs::WINDOWS_1252), false), None);
        assert_eq!(encode("中", Encoding::Dos850, false), None);
        // A broken UTF-8 byte became `�`: written back it would differ.
        let broken = decode_as(b"a\xffb", Encoding::Utf8);
        assert!(!round_trips(b"a\xffb", &broken));
        // An odd byte of UTF-16 is lost.
        assert!(!round_trips(&[b'a', 0, b'b'], &decode_as(&[b'a', 0, b'b'], Encoding::Utf16Le)));
    }

    /// The DOS tables hold 128 different characters, none of them ASCII.
    #[test]
    fn dos_tables() {
        for table in [&DOS_437, &DOS_850] {
            let mut all: Vec<char> = table.to_vec();
            all.sort_unstable();
            all.dedup();
            assert_eq!(all.len(), 128);
            assert!(table.iter().all(|c| !c.is_ascii()));
        }
    }

    #[test]
    fn line_endings() {
        assert_eq!(line_ending("a\nb\n"), LineEnding::Lf);
        assert_eq!(line_ending("a\r\nb"), LineEnding::CrLf);
        assert_eq!(line_ending("a\rb"), LineEnding::Cr);
        assert_eq!(line_ending("a\r\nb\n"), LineEnding::Mixed);
        assert_eq!(line_ending("ab"), LineEnding::None);
        // Typed lines follow the file's own; mixed files keep theirs.
        assert_eq!(with_line_ending("a\r\nb\nc\n", LineEnding::CrLf), "a\r\nb\r\nc\r\n");
        assert_eq!(with_line_ending("a\rb\n", LineEnding::Cr), "a\rb\r");
        assert_eq!(with_line_ending("a\r\nb\n", LineEnding::Mixed), "a\r\nb\n");
        assert!(matches!(with_line_ending("a\r\nb", LineEnding::CrLf), Cow::Borrowed(_)));
    }

    /// Saved as read: the encoding, the byte order mark, the line breaks
    /// (typed ones as the file's own); the old file whole if a character
    /// has no byte in the encoding. No new file is left beside it.
    #[test]
    fn saved_as_read() {
        let dir = std::env::temp_dir().join(format!("platzwart-save-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("brief.txt");
        std::fs::write(&file, b"\xEF\xBB\xBFa\r\nb\r\n").unwrap();
        let decoded = read(&std::fs::read(&file).unwrap()).unwrap();
        assert!(decoded.bom);
        let typed = format!("{}c\n", decoded.text);
        let stamp = save(&file, &typed, Encoding::Utf8, true, LineEnding::CrLf).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"\xEF\xBB\xBFa\r\nb\r\nc\r\n");
        assert_eq!(stamp, Stamp::of(&file).unwrap());

        let old = dir.join("alt.txt");
        std::fs::write(&old, b"K\xF6ln\n").unwrap();
        let latin = Encoding::Legacy(encoding_rs::WINDOWS_1252);
        save(&old, "Köln €\n", latin, false, LineEnding::Lf).unwrap();
        assert_eq!(std::fs::read(&old).unwrap(), b"K\xF6ln \x80\n");
        assert!(matches!(save(&old, "Łódź\n", latin, false, LineEnding::Lf), Err(SaveError::Unwritable)));
        assert_eq!(std::fs::read(&old).unwrap(), b"K\xF6ln \x80\n", "the old file kept");
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left.len(), 2, "nothing beside them: {left:?}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// On Windows the file keeps what it was: hidden stays hidden, the
    /// time it was made stays.
    #[cfg(windows)]
    #[test]
    fn saved_in_place() {
        use std::os::windows::fs::MetadataExt as _;
        let dir = std::env::temp_dir().join(format!("platzwart-save-in-place-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("versteckt.txt");
        std::fs::write(&file, "a\n").unwrap();
        let status = std::process::Command::new("attrib").arg("+h").arg(&file).status().unwrap();
        assert!(status.success());
        let before = std::fs::metadata(&file).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        save(&file, "b\n", Encoding::Utf8, false, LineEnding::Lf).unwrap();
        let after = std::fs::metadata(&file).unwrap();
        assert_eq!(std::fs::read(&file).unwrap(), b"b\n");
        assert_ne!(after.file_attributes() & 2, 0, "still hidden");
        assert_eq!(after.creation_time(), before.creation_time());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn windows_code_pages() {
        assert_eq!(code_page(1252), Some(encoding_rs::WINDOWS_1252));
        assert_eq!(code_page(932), Some(encoding_rs::SHIFT_JIS));
        assert_eq!(code_page(65001), None);
        assert!(Encoding::choices().contains(&Encoding::fallback()));
    }
}
