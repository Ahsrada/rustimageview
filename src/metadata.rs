//! EXIF에서 오버레이에 표시할 값만 읽음.

use std::io::Cursor;

use exif::{Exif, In, Reader, Tag, Value};

pub fn from_container(data: &[u8]) -> Vec<String> {
    lines(Reader::new().read_from_container(&mut Cursor::new(data)).ok())
}

pub fn from_tiff(data: Vec<u8>) -> Vec<String> {
    lines(Reader::new().read_raw(data).ok())
}

fn lines(exif: Option<Exif>) -> Vec<String> {
    let Some(exif) = exif else { return Vec::new() };
    let fields = [
        (Tag::Make, "Make"),
        (Tag::Model, "Camera"),
        (Tag::LensModel, "Lens"),
        (Tag::DateTimeOriginal, "Taken"),
        (Tag::DateTime, "Modified"),
        (Tag::ExposureTime, "Shutter"),
        (Tag::FNumber, "Aperture"),
        (Tag::PhotographicSensitivity, "ISO"),
        (Tag::FocalLength, "Focal length"),
        (Tag::ExposureBiasValue, "Exposure bias"),
        (Tag::Flash, "Flash"),
        (Tag::WhiteBalance, "White balance"),
        (Tag::Orientation, "Orientation"),
        (Tag::GPSLatitude, "Latitude"),
        (Tag::GPSLongitude, "Longitude"),
        (Tag::ImageDescription, "Description"),
        (Tag::Artist, "Artist"),
        (Tag::Copyright, "Copyright"),
        (Tag::Software, "Software"),
    ];
    fields.iter().filter_map(|&(tag, label)| {
        let field = exif.get_field(tag, In::PRIMARY)?;
        let value = match &field.value {
            Value::Ascii(parts) => parts.iter().find_map(|part| text_value(part))?,
            Value::Short(values) if !values.is_empty() && values.len() <= 4 => {
                field.display_value().with_unit(()).to_string()
            }
            Value::Long(values) if !values.is_empty() && values.len() <= 4 => {
                field.display_value().with_unit(()).to_string()
            }
            Value::Rational(values) if values.len() == 3 && values.iter().all(|v| v.denom != 0)
                && matches!(tag, Tag::GPSLatitude | Tag::GPSLongitude) =>
            {
                let direction = if tag == Tag::GPSLatitude { Tag::GPSLatitudeRef } else { Tag::GPSLongitudeRef };
                let suffix = match exif.get_field(direction, In::PRIMARY).map(|f| &f.value) {
                    Some(Value::Ascii(parts)) => parts.first().and_then(|part| text_value(part)),
                    _ => None,
                };
                let mut coordinate = field.display_value().to_string();
                if let Some(suffix) = suffix {
                    coordinate.push(' ');
                    coordinate.push_str(&suffix);
                }
                coordinate
            }
            Value::Rational(values) if values.len() == 1 && values[0].denom != 0 =>
                field.display_value().with_unit(()).to_string(),
            Value::SRational(values) if values.len() == 1 && values[0].denom != 0 =>
                field.display_value().with_unit(()).to_string(),
            _ => return None,
        };
        Some(format!("{label}  {value}"))
    }).collect()
}

fn text_value(bytes: &[u8]) -> Option<String> {
    // 표시용 텍스트 한 줄만 유지하고 긴 코멘트로 오버레이 캐시가 커지지 않도록 함.
    let value: String = String::from_utf8_lossy(&bytes[..bytes.len().min(512)])
        .trim().chars().filter(|c| !c.is_control()).take(120).collect();
    (!value.trim().is_empty()).then_some(value)
}

#[cfg(test)]
#[test]
fn png_overlay_omits_missing_and_blank_fields() {
    use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};

    // TIFF IFD with Make = "Acme" and an empty Model.
    let tiff = b"II\x2a\0\x08\0\0\0\x02\0\x0f\x01\x02\0\x05\0\0\0\x26\0\0\0\x10\x01\x02\0\x01\0\0\0\0\0\0\0\0\0\0\0Acme\0";
    for has_exif in [false, true] {
        let mut png = Vec::new();
        let mut encoder = PngEncoder::new(&mut png);
        if has_exif {
            encoder.set_exif_metadata(tiff.to_vec()).unwrap();
        }
        encoder.write_image(&[10, 20, 30], 1, 1, ExtendedColorType::Rgb8).unwrap();
        let decoded = crate::decode::decode(png, "picture.png").unwrap();
        if has_exif {
            assert_eq!(decoded.exif, ["Make  Acme"]);
        } else {
            assert!(decoded.exif.is_empty());
        }
    }
}

#[cfg(test)]
#[test]
fn jpeg_overlay_keeps_orientation_handling() {
    use image::{ExtendedColorType, ImageEncoder, codecs::jpeg::JpegEncoder};

    // TIFF IFD with Make = "Acme" and Orientation = 6 (90°).
    let tiff = b"II\x2a\0\x08\0\0\0\x02\0\x0f\x01\x02\0\x05\0\0\0\x26\0\0\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0Acme\0";
    let mut jpeg = Vec::new();
    let mut encoder = JpegEncoder::new(&mut jpeg);
    encoder.set_exif_metadata(tiff.to_vec()).unwrap();
    encoder.write_image(&[10, 20, 30, 40, 50, 60], 2, 1, ExtendedColorType::Rgb8).unwrap();
    let decoded = crate::decode::decode(jpeg, "picture.jpg").unwrap();
    assert_eq!(decoded.exif.len(), 2);
    assert_eq!(decoded.exif[0], "Make  Acme");
    assert!(decoded.exif[1].starts_with("Orientation  "));
    assert_eq!((decoded.w, decoded.h), (1, 2));
}
