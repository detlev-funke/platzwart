//! What a photo tells about itself (EXIF): when it was taken, with which
//! camera and lens, how it was exposed, how large it is. Read from JPEG,
//! TIFF (and the raw formats built on it), HEIF, PNG and WebP files.

use std::io::BufReader;
use std::path::Path;

use exif::{In, Reader, Tag, Value};

/// When a photo was taken, as the camera wrote it: local time there,
/// without a time zone. Orders by time.
#[allow(missing_docs)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Taken {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

/// What a photo's EXIF data says; each part `None` where it says nothing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Photo {
    /// When it was taken (the original's time, else when it was digitized or saved).
    pub taken: Option<Taken>,
    /// Make and model ("Canon EOS R6"), the make not twice.
    pub camera: Option<String>,
    /// The lens model.
    pub lens: Option<String>,
    /// Width in pixels.
    pub width: Option<u32>,
    /// Height in pixels.
    pub height: Option<u32>,
    /// Seconds the shutter was open.
    pub exposure: Option<f64>,
    /// The f-number.
    pub aperture: Option<f64>,
    /// ISO speed.
    pub iso: Option<u32>,
    /// Millimetres.
    pub focal_length: Option<f64>,
}

/// Endings of files that may carry EXIF data.
const PHOTO_ENDINGS: &[&str] = &[
    "jpg", "jpeg", "jpe", "jfif", "tif", "tiff", "heic", "heif", "png", "webp", "dng", "cr2", "nef", "nrw", "arw", "orf", "rw2", "pef",
    "srw",
];

/// Whether a file of this name may carry EXIF data (by its ending).
pub fn is_photo(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(stem, ending)| !stem.is_empty() && PHOTO_ENDINGS.contains(&ending.to_lowercase().as_str()))
}

/// The EXIF data of the file at `path`; `None` if it has none (or cannot
/// be read).
pub fn read(path: &Path) -> Option<Photo> {
    let file = std::fs::File::open(path).ok()?;
    let exif = Reader::new().read_from_container(&mut BufReader::new(file)).ok()?;
    let photo = from_exif(&exif);
    (photo != Photo::default()).then_some(photo)
}

fn from_exif(exif: &exif::Exif) -> Photo {
    let field = |tag: Tag| exif.get_field(tag, In::PRIMARY);
    let text = |tag: Tag| match &field(tag)?.value {
        Value::Ascii(parts) => {
            let text = String::from_utf8_lossy(parts.first()?).trim().trim_end_matches('\0').trim().to_string();
            (!text.is_empty()).then_some(text)
        }
        _ => None,
    };
    let number = |tag: Tag| match &field(tag)?.value {
        Value::Rational(values) => values.first().filter(|r| r.denom != 0).map(|r| r.to_f64()),
        Value::SRational(values) => values.first().filter(|r| r.denom != 0).map(|r| r.to_f64()),
        value => value.get_uint(0).map(f64::from),
    };
    let whole = |tag: Tag| field(tag)?.value.get_uint(0);
    let taken = [Tag::DateTimeOriginal, Tag::DateTimeDigitized, Tag::DateTime].into_iter().find_map(|tag| match &field(tag)?.value {
        Value::Ascii(parts) => {
            let time = exif::DateTime::from_ascii(parts.first()?).ok()?;
            (time.year > 0 && (1..=12).contains(&time.month) && (1..=31).contains(&time.day)).then_some(Taken {
                year: time.year,
                month: time.month,
                day: time.day,
                hour: time.hour,
                minute: time.minute,
                second: time.second,
            })
        }
        _ => None,
    });
    let camera = match (text(Tag::Make), text(Tag::Model)) {
        (Some(make), Some(model)) if model.to_lowercase().starts_with(&make.to_lowercase()) => Some(model),
        (Some(make), Some(model)) => Some(format!("{make} {model}")),
        (make, model) => model.or(make),
    };
    Photo {
        taken,
        camera,
        lens: text(Tag::LensModel),
        width: whole(Tag::PixelXDimension).or_else(|| whole(Tag::ImageWidth)),
        height: whole(Tag::PixelYDimension).or_else(|| whole(Tag::ImageLength)),
        exposure: number(Tag::ExposureTime).filter(|t| *t > 0.0),
        aperture: number(Tag::FNumber).filter(|f| *f > 0.0),
        iso: whole(Tag::PhotographicSensitivity).filter(|iso| *iso > 0),
        focal_length: number(Tag::FocalLength).filter(|f| *f > 0.0),
    }
}

/// An exposure time as photographers write it: "1/250 s", "2 s".
pub fn exposure_text(seconds: f64) -> String {
    if seconds < 1.0 {
        format!("1/{} s", (1.0 / seconds).round())
    } else {
        format!("{} s", (seconds * 10.0).round() / 10.0)
    }
}

/// Test photos for other crates: a JPEG with nothing but EXIF data – the
/// time taken (`"2023:07:14 18:30:05"`) and the camera's model.
#[doc(hidden)]
pub fn sample_jpeg(taken: &str, model: &str) -> Vec<u8> {
    use exif::{Field, Value};
    let fields = [
        Field { tag: Tag::DateTimeOriginal, ifd_num: In::PRIMARY, value: Value::Ascii(vec![taken.as_bytes().to_vec()]) },
        Field { tag: Tag::Model, ifd_num: In::PRIMARY, value: Value::Ascii(vec![model.as_bytes().to_vec()]) },
    ];
    let mut writer = exif::experimental::Writer::new();
    for field in &fields {
        writer.push_field(field);
    }
    let mut tiff = std::io::Cursor::new(Vec::new());
    if writer.write(&mut tiff, false).is_err() {
        return Vec::new();
    }
    let tiff = tiff.into_inner();
    let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
    jpeg.extend_from_slice(&((2 + 6 + tiff.len()) as u16).to_be_bytes());
    jpeg.extend_from_slice(b"Exif\0\0");
    jpeg.extend_from_slice(&tiff);
    jpeg.extend_from_slice(&[0xFF, 0xD9]);
    jpeg
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{Photo, Taken, exposure_text, is_photo, read};
    use exif::{Field, In, Rational, Tag, Value};

    /// A JPEG holding nothing but EXIF data with these fields – enough for
    /// the reader (the picture itself is never looked at).
    pub fn jpeg_with(fields: &[Field]) -> Vec<u8> {
        let mut writer = exif::experimental::Writer::new();
        for field in fields {
            writer.push_field(field);
        }
        let mut tiff = std::io::Cursor::new(Vec::new());
        writer.write(&mut tiff, false).unwrap();
        let tiff = tiff.into_inner();
        let mut jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1];
        jpeg.extend_from_slice(&((2 + 6 + tiff.len()) as u16).to_be_bytes());
        jpeg.extend_from_slice(b"Exif\0\0");
        jpeg.extend_from_slice(&tiff);
        jpeg.extend_from_slice(&[0xFF, 0xD9]);
        jpeg
    }

    pub fn field(tag: Tag, value: Value) -> Field {
        Field { tag, ifd_num: In::PRIMARY, value }
    }

    pub fn ascii(text: &str) -> Value {
        Value::Ascii(vec![text.as_bytes().to_vec()])
    }

    #[test]
    fn a_photo_tells_about_itself() {
        let dir = std::env::temp_dir().join(format!("platzwart-exif-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fields = [
            field(Tag::Make, ascii("Canon")),
            field(Tag::Model, ascii("Canon EOS R6")),
            field(Tag::DateTimeOriginal, ascii("2023:07:14 18:30:05")),
            field(Tag::ExposureTime, Value::Rational(vec![Rational { num: 1, denom: 250 }])),
            field(Tag::FNumber, Value::Rational(vec![Rational { num: 28, denom: 10 }])),
            field(Tag::PhotographicSensitivity, Value::Short(vec![400])),
            field(Tag::FocalLength, Value::Rational(vec![Rational { num: 50, denom: 1 }])),
            field(Tag::PixelXDimension, Value::Long(vec![6000])),
            field(Tag::PixelYDimension, Value::Long(vec![4000])),
            field(Tag::LensModel, ascii("RF 50mm F1.8 STM")),
        ];
        let path = dir.join("foto.jpg");
        std::fs::write(&path, jpeg_with(&fields)).unwrap();
        let photo = read(&path).expect("EXIF read");
        assert_eq!(
            photo,
            Photo {
                taken: Some(Taken { year: 2023, month: 7, day: 14, hour: 18, minute: 30, second: 5 }),
                camera: Some("Canon EOS R6".into()),
                lens: Some("RF 50mm F1.8 STM".into()),
                width: Some(6000),
                height: Some(4000),
                exposure: Some(0.004),
                aperture: Some(2.8),
                iso: Some(400),
                focal_length: Some(50.0),
            }
        );
        // The make once, and in front when the model lacks it.
        std::fs::write(&path, jpeg_with(&[field(Tag::Make, ascii("NIKON")), field(Tag::Model, ascii("Z 6"))])).unwrap();
        assert_eq!(read(&path).unwrap().camera.as_deref(), Some("NIKON Z 6"));
        // Not a photo, or none in it: nothing.
        std::fs::write(&path, b"no picture").unwrap();
        assert_eq!(read(&path), None);
        std::fs::remove_dir_all(&dir).ok();

        assert!(is_photo("IMG_0001.JPG") && is_photo("a.heic") && is_photo("raw.CR2"));
        assert!(!is_photo("notiz.txt") && !is_photo(".jpg") && !is_photo("jpg"));
        assert_eq!((exposure_text(0.004), exposure_text(2.0), exposure_text(1.0 / 60.0)), ("1/250 s".into(), "2 s".into(), "1/60 s".into()));
    }
}
