//! HEIC 기본 이미지 디코딩.

use crate::decode::{MAX_PIXELS, Out, check_size, rgba_to_px};

pub fn decode(data: &[u8]) -> Result<Out, String> {
    // 그리드 타일의 동시 디코딩에 드는 메모리를 제한한다.
    let options = heifer::Options::new()
        .with_max_threads(2)
        .with_max_pixels(MAX_PIXELS);
    // 기본 아이템의 회전/반전과 알파를 처리하고 ICC 또는 nclx를 sRGB로 변환한다.
    let image = heifer::decode_srgb_rgba8(data, &options).map_err(|e| e.to_string())?;
    let (w, h) = (image.width, image.height);
    check_size(w, h)?;
    let expected_len = (w as usize)
        .checked_mul(h as usize)
        .and_then(|pixels| pixels.checked_mul(4));
    if expected_len != Some(image.data.len()) || image.data.is_empty() {
        return Err("invalid HEIC pixel buffer size".into());
    }
    Ok((w, h, rgba_to_px(&image.data), "HEIC".into()))
}

#[cfg(test)]
mod tests {
    use crate::{decode, source};

    // 합성 알파 차트 (256×256 기본 이미지 + 64×64 썸네일).
    const SAMPLE: &[u8] = include_bytes!("../tests/fixtures/alpha-steps.heic");

    #[test]
    fn decodes_primary_heic_and_composites_alpha() {
        // 확장자가 틀려도 ftyp 브랜드로 판별
        for name in ["nested/alpha.HEIC", "alpha.HeIf", "renamed.jpg"] {
            let image = decode::decode(SAMPLE.to_vec(), name).unwrap();
            assert_eq!((image.w, image.h), (256, 256));
            assert_eq!(image.px.len(), 256 * 256);
            assert_eq!(image.format, "HEIC");
            assert!(image.anim.is_none());
            assert_eq!(image.px[128 * 256 + 16], decode::BG);
            assert_eq!(image.px[128 * 256 + 80], 0x521212);
        }
    }

    #[test]
    fn jpeg_named_heic_falls_back_to_raster() {
        let mut jpeg = Vec::new();
        image::RgbImage::from_pixel(2, 2, image::Rgb([200, 10, 10]))
            .write_to(&mut std::io::Cursor::new(&mut jpeg), image::ImageFormat::Jpeg)
            .unwrap();
        let image = decode::decode(jpeg, "photo.heic").unwrap();
        assert_eq!((image.w, image.h, image.format.as_str()), (2, 2, "JPEG"));
    }

    #[test]
    fn heic_extensions_are_images() {
        assert!(source::is_image("nested/alpha.HEIC") && source::is_image("alpha.HeIf"));
    }

    #[test]
    fn rejects_heic_without_a_primary_item() {
        assert!(decode::decode(SAMPLE[..24].to_vec(), "broken.heic").is_err());
    }
}
