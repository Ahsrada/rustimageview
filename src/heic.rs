//! HEIC 기본 이미지 디코딩.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::decode::{MAX_PIXELS, Out, check_size, rgb, rgba_to_px};

/// 작은 그리드는 분할 오버헤드가 더 커 1MP 이상만 적용.
const BAND_MIN_PIXELS: u64 = 1_000_000;
/// 워커들의 임시 RGBA8 버퍼 합계가 과도하게 커지지 않도록 상한을 둔다.
const BAND_SCRATCH_BUDGET: usize = 128 * 1024 * 1024;

pub fn decode(data: &[u8]) -> Result<Out, String> {
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());

    if let Some(out) = try_decode_grid_bands(data, cores)? {
        return Ok(out);
    }

    let options = heifer::Options::new()
        .with_max_threads(cores.min(4))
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
    let px = if image.has_alpha {
        rgba_to_px(&image.data)
    } else {
        opaque_rgba_to_px(&image.data)
    };
    Ok((w, h, px, "HEIC".into()))
}

#[inline]
fn opaque_rgba_to_px(raw: &[u8]) -> Vec<u32> {
    raw.chunks_exact(4).map(|p| rgb(p[0], p[1], p[2])).collect()
}

/// 단일 스레드 ICC 색변환을 병렬화하고 전체 RGBA8·u32 이중 버퍼를 피하기 위해 타일 행 밴드별로 디코딩한다.
fn try_decode_grid_bands(data: &[u8], cores: usize) -> Result<Option<Out>, String> {
    let Ok(file) = heifer::HeifFile::parse(data) else {
        return Ok(None);
    };
    let Ok(info) = heifer::item_info(&file, file.primary_id) else {
        return Ok(None);
    };
    let (w, h) = (info.width, info.height);
    if w == 0 || h == 0 {
        return Ok(None);
    }
    check_size(w, h)?;

    // 알파는 heifer가 전체 디코딩으로 fallback하고, 10/12비트 HDR tone_map은 전체 최댓값을 스캔하므로 제외.
    if info.item_type != heifer::FourCC(*b"grid")
        || info.has_alpha
        || info.bit_depth != 8
        || (w as u64) * (h as u64) < BAND_MIN_PIXELS
    {
        return Ok(None);
    }
    // ICC 없이 PQ(16)/HLG(18) nclx가 들어있는 비표준 8비트 파일은 전체 경로로 보낸다.
    if file.icc_profile(file.primary_id).ok().flatten().is_none() && has_hdr_nclx(data) {
        return Ok(None);
    }

    let Ok(grid) = file.grid(file.primary_id) else {
        return Ok(None);
    };
    let tiles = file.referenced_items(file.primary_id, b"dimg");
    if tiles.is_empty() || tiles.len() != grid.rows as usize * grid.columns as usize {
        return Ok(None);
    }
    let Some((tw, th)) = file.image_size(tiles[0]).ok().flatten() else {
        return Ok(None);
    };
    if tw == 0 || th == 0 {
        return Ok(None);
    }
    // 모든 타일이 단순 HEVC 항목일 때만 region 디코딩이 타일 단위로 동작한다.
    let all_hevc = tiles
        .iter()
        .all(|&t| file.item(t).is_ok_and(|it| matches!(&it.item_type.0, b"hvc1" | b"hev1")));
    if !all_hevc {
        return Ok(None);
    }

    // 90°/270° 회전 시 표시 세로축은 원본 그리드의 가로 타일 크기에 대응한다.
    let swapped =
        w == grid.output_height && h == grid.output_width && grid.output_width != grid.output_height;
    let band_h = if swapped { tw } else { th };
    if h <= band_h {
        return Ok(None);
    }

    let mut y_ranges = Vec::new();
    let mut y = 0u32;
    while y < h {
        let bh = band_h.min(h - y);
        y_ranges.push((y, bh));
        y += bh;
    }

    let band_bytes = (w as usize).saturating_mul(band_h as usize).saturating_mul(4).max(1);
    let mem_workers = (BAND_SCRATCH_BUDGET / band_bytes).max(1);
    let workers = cores.min(8).min(mem_workers).min(y_ranges.len()).max(1);

    let mut px = vec![0u32; w as usize * h as usize];
    let mut jobs: Vec<Mutex<Option<(heifer::Region, &mut [u32])>>> =
        Vec::with_capacity(y_ranges.len());
    let mut rest = px.as_mut_slice();
    for &(by, bh) in &y_ranges {
        let (dst, tail) = rest.split_at_mut(w as usize * bh as usize);
        rest = tail;
        jobs.push(Mutex::new(Some((heifer::Region::new(0, by, w, bh), dst))));
    }

    let next = AtomicUsize::new(0);
    let first_err: Mutex<Option<String>> = Mutex::new(None);
    let band_opts = heifer::Options::new()
        .with_max_threads(1)
        .with_max_pixels(MAX_PIXELS);

    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                if first_err.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
                    break;
                }
                let idx = next.fetch_add(1, Ordering::Relaxed);
                if idx >= jobs.len() {
                    break;
                }
                let Some((region, dst)) =
                    jobs[idx].lock().unwrap_or_else(|e| e.into_inner()).take()
                else {
                    continue;
                };
                match heifer::decode_region_srgb_rgba8(data, region, &band_opts) {
                    Ok(img) => {
                        let expected = region.width as usize * region.height as usize * 4;
                        if img.data.len() != expected {
                            let mut err = first_err.lock().unwrap_or_else(|e| e.into_inner());
                            err.get_or_insert_with(|| "invalid HEIC pixel buffer size".into());
                            break;
                        }
                        for (o, p) in dst.iter_mut().zip(img.data.chunks_exact(4)) {
                            *o = rgb(p[0], p[1], p[2]);
                        }
                    }
                    Err(e) => {
                        let mut err = first_err.lock().unwrap_or_else(|e| e.into_inner());
                        err.get_or_insert_with(|| e.to_string());
                        break;
                    }
                }
            });
        }
    });

    if let Some(err) = first_err.into_inner().unwrap_or_else(|e| e.into_inner()) {
        return Err(err);
    }
    Ok(Some((w, h, px, "HEIC".into())))
}

/// ICC 없는 8비트 파일에 PQ(16)/HLG(18) nclx가 있으면 전역 tone_map 이음매를 피하려고 제외한다.
fn has_hdr_nclx(data: &[u8]) -> bool {
    let scan = |slice: &[u8]| {
        slice.windows(12).any(|w| {
            &w[0..8] == b"colrnclx" && matches!(u16::from_be_bytes([w[10], w[11]]), 16 | 18)
        })
    };
    const WINDOW: usize = 64 * 1024;
    if data.len() <= WINDOW * 2 {
        scan(data)
    } else {
        scan(&data[..WINDOW]) || scan(&data[data.len() - WINDOW..])
    }
}

#[cfg(test)]
mod tests {
    use crate::{decode, source};

    // 합성 알파 차트 (256×256 기본 이미지 + 64×64 썸네일).
    const SAMPLE: &[u8] = include_bytes!("../tests/fixtures/alpha-steps.heic");
    // 무알파 8비트 1MP+ 그리드 (1100×960 → irot 90° CCW → 960×1100, 타일 512×512).
    const GRID_ROT90: &[u8] = include_bytes!("../tests/fixtures/grid-rot90.heic");

    #[test]
    fn grid_band_path_matches_full_decode_bit_for_bit() {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        let (w, h, px, fmt) = super::try_decode_grid_bands(GRID_ROT90, cores)
            .unwrap()
            .expect("1MP+ 8-bit opaque HEVC grid must take the band path");
        assert_eq!((w, h, fmt.as_str()), (960, 1100, "HEIC"));

        let opts = heifer::Options::new()
            .with_max_threads(cores.min(4))
            .with_max_pixels(decode::MAX_PIXELS);
        let full = heifer::decode_srgb_rgba8(GRID_ROT90, &opts).unwrap();
        let ref_px = decode::rgba_to_px(&full.data);
        assert_eq!((w, h), (full.width, full.height));
        assert_eq!(px, ref_px);
    }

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
