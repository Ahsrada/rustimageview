//! 바이트 → 화면용 픽셀(0x00RRGGBB, 배경과 알파 합성 완료) 디코딩.

use std::io::Cursor;
use std::sync::Arc;
#[cfg(windows)]
use std::time::Duration;

use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader};

use crate::source::ext_of;

pub const BG: u32 = 0x181818;

pub struct Decoded {
    /// 원본 크기 (방향 보정 후). 배율·정보 표시 기준
    pub w: u32,
    pub h: u32,
    /// px 버퍼 크기. 큰 이미지의 맞춤용 축소본이면 w/h보다 작음
    pub pw: u32,
    pub ph: u32,
    /// 첫 프레임 (정지 이미지는 이것뿐)
    pub px: Vec<u32>,
    pub bytes: u64,
    pub format: String,
    pub exif: Vec<String>,
    /// 애니메이션이면 원본(압축된) 바이트만 보관. 프레임은 재생하면서 한 장씩 디코딩한다.
    pub anim: Option<Anim>,
    /// SVG면 벡터 트리 보관 → 배율이 바뀌면 그 크기로 다시 그림 (확대해도 선명)
    pub svg: Option<Arc<resvg::usvg::Tree>>,
}

#[derive(Clone)]
pub struct Anim {
    #[cfg(windows)]
    pub format: ImageFormat,
    #[cfg(windows)]
    pub data: Arc<[u8]>,
    #[cfg(windows)]
    pub first_delay: Duration,
}

pub fn decode(data: Vec<u8>, name: &str) -> Result<Decoded, String> {
    let ext = ext_of(name);
    let bytes = data.len() as u64;
    let (mut anim, mut svg) = (None, None);
    let mut exif = Vec::new();
    let (w, h, px, format) = if ext == "svg" || ext == "svgz" {
        let (out, tree) = decode_svg(&data)?;
        svg = Some(Arc::new(tree));
        out
    } else if ext == "jxl" || is_jxl(&data) {
        decode_jxl(&data, &mut exif)?
    } else if ext == "avif" || is_avif(&data) {
        let out = crate::avif::decode(&data)?;
        exif = crate::metadata::from_container(&data);
        out
    } else if is_heic(&data) || (matches!(ext.as_str(), "heic" | "heif") && data.get(4..8) == Some(b"ftyp")) {
        // 확장자만 heic이고 내용이 JPEG/PNG인 파일은 아래 일반 경로로
        let out = crate::heic::decode(&data)?;
        // 방향은 heifer가 irot/imir로 이미 적용함 (EXIF Orientation은 표시만)
        exif = crate::metadata::from_container(&data);
        out
    } else {
        let (out, a) = decode_raster(data, &ext, &mut exif)?;
        anim = a;
        out
    };
    Ok(Decoded { w, h, pw: w, ph: h, px, bytes, format, exif, anim, svg })
}

/// 축소 디코딩을 시도할 최소 원본 크기
const SCALE_MIN_PX: u64 = 8_000_000;

/// 맞춤 보기용: 8MP 이상 baseline JPEG은 창(vw×vh)을 채우는 가장 작은 1/2~1/8 축소본만 디코딩,
/// 그 외 큰 정지 이미지(비-JPEG·progressive JPEG 등)는 디코딩 후 창 맞춤 크기로 줄여 원본 버퍼를 버림.
/// viewport는 축소 대상일 때만 호출
pub fn decode_fit(data: Vec<u8>, name: &str, viewport: impl FnOnce() -> Option<(u32, u32)>) -> Result<Decoded, String> {
    let mut vp = None;
    let mut viewport = Some(viewport);
    let mut get_vp = || *vp.get_or_insert_with(|| viewport.take().and_then(|f| f()));
    if let Some(head) = jpeg_header(&data).filter(|j| j.w as u64 * j.h as u64 >= SCALE_MIN_PX) {
        if let Some(d) = get_vp().and_then(|v| decode_jpeg_scaled(&data, &head, v)) {
            return Ok(d);
        }
    }
    let mut d = decode(data, name)?;
    if d.anim.is_none() && d.svg.is_none() && d.w as u64 * d.h as u64 >= SCALE_MIN_PX {
        if let Some(v) = get_vp() {
            shrink_to_fit(&mut d, v);
        }
    }
    Ok(d)
}

/// 큰 정지 이미지의 캐시 메모리 절감: 창 맞춤 크기로 줄여 버퍼만 교체하고 원본은 즉시 해제
fn shrink_to_fit(d: &mut Decoded, (vw, vh): (u32, u32)) {
    if vw == 0 || vh == 0 {
        return;
    }
    let s = (vw as f64 / d.w as f64).min(vh as f64 / d.h as f64).min(1.0);
    // 맞춤 보기에서 원본 재요청이 바로 걸리지 않도록 올림해 맞춤 배율 이상을 보장
    let tw = ((d.w as f64 * s).ceil() as u32).max(1);
    let th = ((d.h as f64 * s).ceil() as u32).max(1);
    // 픽셀 수가 절반 이하로 줄어들 때만 축소해 불필요한 리사이즈·재디코딩 방지
    if tw >= d.w || th >= d.h || tw as u64 * th as u64 * 2 > d.w as u64 * d.h as u64 {
        return;
    }
    let mut resizer = fast_image_resize::Resizer::new();
    let px = resize(&mut resizer, &d.px, d.pw, d.ph, tw, th);
    d.px = px;
    d.pw = tw;
    d.ph = th;
}

pub fn resize(resizer: &mut fast_image_resize::Resizer, px: &[u32], w: u32, h: u32, sw: u32, sh: u32) -> Vec<u32> {
    use fast_image_resize as fir;
    let mut out = vec![0u32; sw as usize * sh as usize];
    let src = fir::images::ImageRef::new(w, h, bytemuck::cast_slice(px), fir::PixelType::U8x4).unwrap();
    let mut dst =
        fir::images::Image::from_slice_u8(sw, sh, bytemuck::cast_slice_mut(&mut out), fir::PixelType::U8x4).unwrap();
    let alg = if sw < w {
        fir::ResizeAlg::Convolution(fir::FilterType::CatmullRom)
    } else {
        fir::ResizeAlg::Convolution(fir::FilterType::Bilinear)
    };
    let opts = fir::ResizeOptions::new().resize_alg(alg).use_alpha(false);
    let _ = resizer.resize(&src, &mut dst, &opts);
    out
}

struct JpegHeader<'a> {
    w: u32,
    h: u32,
    exif: Option<&'a [u8]>,
}

/// SOF0/SOF1(8비트 Huffman 순차)이고 첫 SOS가 모든 성분(회색 1 또는 YCbCr 3)을 담은 JPEG만 통과.
/// progressive·lossless·산술 부호화·CMYK 등은 None → 기존 경로
fn jpeg_header(d: &[u8]) -> Option<JpegHeader<'_>> {
    if !d.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let (mut i, mut sof, mut exif) = (2, None, None);
    loop {
        while d.get(i..i + 2)? == [0xFF, 0xFF] {
            i += 1; // 채움 바이트
        }
        let (&0xFF, &m) = (d.get(i)?, d.get(i + 1)?) else { return None };
        let len = u16::from_be_bytes([*d.get(i + 2)?, *d.get(i + 3)?]) as usize;
        let seg = d.get(i + 4..(i + 2 + len).max(i + 4))?;
        match m {
            0xC0 | 0xC1 if seg.len() >= 6 && seg[0] == 8 && matches!(seg[5], 1 | 3) => {
                let (h, w) = (u16::from_be_bytes([seg[1], seg[2]]), u16::from_be_bytes([seg[3], seg[4]]));
                sof = Some((w as u32, h as u32, seg[5]));
            }
            0xC0..=0xCF if !matches!(m, 0xC4 | 0xC8 | 0xCC) => return None,
            0xE1 if seg.starts_with(b"Exif\0\0") => exif = Some(&seg[6..]), // zune과 같이 마지막 것을 씀
            0xDA => {
                let (w, h, n) = sof?;
                return (len >= 2 && seg.first() == Some(&n) && w > 0 && h > 0).then_some(JpegHeader { w, h, exif });
            }
            0xD0..=0xD9 | 0x01 => return None,
            _ if len < 2 => return None,
            _ => {}
        }
        i += 2 + len;
    }
}

fn decode_jpeg_scaled(data: &[u8], head: &JpegHeader, (vw, vh): (u32, u32)) -> Option<Decoded> {
    check_size(head.w, head.h).ok()?;
    let orient = head.exif.and_then(image::metadata::Orientation::from_exif_chunk);
    use image::metadata::Orientation::*;
    let turned = matches!(orient, Some(Rotate90 | Rotate270 | Rotate90FlipH | Rotate270FlipH));
    // 창 맞춤 목표 크기 (원본 방향 기준)
    let (ow, oh) = if turned { (head.h, head.w) } else { (head.w, head.h) };
    let s = (vw as f64 / ow as f64).min(vh as f64 / oh as f64).min(1.0);
    let (tw, th) = if turned { (oh as f64 * s, ow as f64 * s) } else { (ow as f64 * s, oh as f64 * s) };
    // 양 축 모두 목표 이상인 가장 작은 축소본
    let den = [8, 4, 2].into_iter().find(|&k| head.w.div_ceil(k) as f64 >= tw.ceil() && head.h.div_ceil(k) as f64 >= th.ceil())?;
    let (bw, bh) = (head.w.div_ceil(den), head.h.div_ceil(den));
    let mut dec = jpeg_decoder::Decoder::new(Cursor::new(data));
    dec.set_max_decoding_buffer_size(512 << 20);
    if dec.scale(bw as u16, bh as u16).ok()? != (bw as u16, bh as u16) {
        return None;
    }
    let raw = dec.decode().ok()?;
    let info = dec.info()?;
    let img = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => DynamicImage::ImageRgb8(image::RgbImage::from_raw(bw, bh, raw)?),
        jpeg_decoder::PixelFormat::L8 => DynamicImage::ImageLuma8(image::GrayImage::from_raw(bw, bh, raw)?),
        _ => return None,
    };
    let (pw, ph, px) = to_px(img, orient);
    Some(Decoded {
        w: ow,
        h: oh,
        pw,
        ph,
        px,
        bytes: data.len() as u64,
        format: "JPEG".into(),
        exif: head.exif.map(|e| crate::metadata::from_tiff(e.to_vec())).unwrap_or_default(),
        anim: None,
        svg: None,
    })
}

/// 방향 적용 후 화면 픽셀로 변환
fn to_px(mut img: DynamicImage, orient: Option<image::metadata::Orientation>) -> (u32, u32, Vec<u32>) {
    if let Some(o) = orient {
        img.apply_orientation(o);
    }
    let (w, h) = (img.width(), img.height());
    let px = match img {
        DynamicImage::ImageRgb8(b) => b.pixels().map(|p| rgb(p[0], p[1], p[2])).collect(),
        DynamicImage::ImageLuma8(b) => b.pixels().map(|p| rgb(p[0], p[0], p[0])).collect(),
        other => rgba_to_px(other.into_rgba8().as_raw()),
    };
    (w, h, px)
}

pub type Out = (u32, u32, Vec<u32>, String);

fn decode_raster(data: Vec<u8>, ext: &str, exif: &mut Vec<String>) -> Result<(Out, Option<Anim>), String> {
    let mut reader = ImageReader::new(Cursor::new(&data[..])).with_guessed_format().map_err(|e| e.to_string())?;
    if reader.format().is_none() {
        if let Some(f) = ImageFormat::from_extension(ext) {
            reader.set_format(f);
        }
    }
    let fmt = reader.format();
    if matches!(fmt, Some(ImageFormat::Png | ImageFormat::WebP)) {
        *exif = crate::metadata::from_container(&data);
    }
    let format = fmt.map(|f| format!("{f:?}").to_uppercase()).unwrap_or_else(|| ext.to_uppercase());
    if let Some(f) = fmt.filter(|f| matches!(f, ImageFormat::Gif | ImageFormat::WebP | ImageFormat::Png)) {
        // GIF는 미리 판별하지 않고 프레임 순회로 바로 첫 장을 얻음 (같은 프레임 중복 디코딩 방지)
        if f == ImageFormat::Gif || is_animated(f, &data) {
            let data: Arc<[u8]> = data.into();
            let mut frames = frames(f, data.clone()).map_err(|e| e.to_string())?;
            let first = frames.next().ok_or("no frames")?.map_err(|e| e.to_string())?;
            let animated = f != ImageFormat::Gif || matches!(frames.next(), Some(Ok(_)));
            #[cfg(windows)]
            let first_delay = frame_delay(&first);
            let buf = first.into_buffer();
            let (w, h) = buf.dimensions();
            let px = rgba_to_px(buf.as_raw());
            let name = if f == ImageFormat::Png { "APNG".into() } else { format };
            #[cfg(windows)]
            let anim = animated.then(|| Anim { format: f, data, first_delay });
            #[cfg(not(windows))]
            let anim = animated.then_some(Anim {});
            return Ok(((w, h, px, name), anim));
        }
    }
    let mut dec = reader.into_decoder().map_err(|e| e.to_string())?;
    if fmt == Some(ImageFormat::Jpeg) {
        // into_decoder 경로는 ImageReader::decode의 출력 크기 검사를 거치지 않음
        let (w, h) = dec.dimensions();
        check_size(w, h)?;
        if dec.total_bytes() > 512 << 20 {
            return Err(format!("image too large: {w}×{h}"));
        }
    }
    let orient = if fmt == Some(ImageFormat::Jpeg) {
        // EXIF가 없는 JPEG의 스캔 데이터까지 재탐색하지 않고 기존 회전 판독용 헤더를 재사용함.
        let raw = dec.exif_metadata().ok().flatten();
        let orient = raw.as_deref().and_then(image::metadata::Orientation::from_exif_chunk);
        if let Some(raw) = raw {
            *exif = crate::metadata::from_tiff(raw);
        }
        orient
    } else {
        dec.orientation().ok()
    };
    let img = DynamicImage::from_decoder(dec).map_err(|e| e.to_string())?;
    let (w, h, px) = to_px(img, orient);
    if fmt == Some(ImageFormat::Tiff) {
        // TIFF 자체가 EXIF 컨테이너이므로 파일 버퍼를 옮겨 그대로 사용함.
        *exif = crate::metadata::from_tiff(data);
    }
    Ok(((w, h, px, format), None))
}

/// 애니메이션 WebP/APNG인지 (헤더만 확인)
fn is_animated(f: ImageFormat, data: &[u8]) -> bool {
    let c = Cursor::new(data);
    match f {
        ImageFormat::WebP => image::codecs::webp::WebPDecoder::new(c).is_ok_and(|d| d.has_animation()),
        ImageFormat::Png => image::codecs::png::PngDecoder::new(c).is_ok_and(|d| d.is_apng().unwrap_or(false)),
        _ => false,
    }
}

/// 애니메이션 프레임 순회자 (원본 바이트를 공유하며 한 장씩 디코딩)
pub fn frames(f: ImageFormat, data: Arc<[u8]>) -> image::ImageResult<image::Frames<'static>> {
    let c = Cursor::new(data);
    Ok(match f {
        ImageFormat::Gif => image::codecs::gif::GifDecoder::new(c)?.into_frames(),
        ImageFormat::WebP => image::codecs::webp::WebPDecoder::new(c)?.into_frames(),
        _ => image::codecs::png::PngDecoder::new(c)?.apng()?.into_frames(),
    })
}

/// 헤더에 적힌 크기만 믿고 거대한 메모리를 잡다 죽지 않도록 (image 크레이트 기본 한도 512MB와 동일 수준)
pub const MAX_PIXELS: u64 = 128 * 1024 * 1024;

pub fn check_size(w: u32, h: u32) -> Result<(), String> {
    if w as u64 * h as u64 > MAX_PIXELS { Err(format!("image too large: {w}×{h}")) } else { Ok(()) }
}

#[cfg(windows)]
pub fn frame_delay(f: &image::Frame) -> Duration {
    let (n, d) = f.delay().numer_denom_ms();
    let ms = if d == 0 { 0 } else { n / d };
    // 브라우저와 동일: 너무 짧은 지연(0~10ms)은 100ms로
    Duration::from_millis(if ms <= 10 { 100 } else { ms as u64 })
}

pub fn rgba_to_px(raw: &[u8]) -> Vec<u32> {
    raw.chunks_exact(4).map(|p| blend(p[0], p[1], p[2], p[3])).collect()
}

fn is_avif(d: &[u8]) -> bool {
    d.len() > 12 && &d[4..8] == b"ftyp" && (&d[8..12] == b"avif" || &d[8..12] == b"avis")
}

/// ftyp의 주 브랜드나 호환 브랜드가 HEVC 계열인지 (mif1만 있는 파일은 AVIF일 수 있어 제외)
fn is_heic(d: &[u8]) -> bool {
    if d.len() < 16 || &d[4..8] != b"ftyp" {
        return false;
    }
    let end = (u32::from_be_bytes([d[0], d[1], d[2], d[3]]) as usize).clamp(16, d.len());
    std::iter::once(&d[8..12])
        .chain(d[16..end].chunks_exact(4))
        .any(|b| matches!(b, b"heic" | b"heix" | b"heim" | b"heis" | b"hevc" | b"hevx" | b"hevm" | b"hevs"))
}

fn is_jxl(d: &[u8]) -> bool {
    d.starts_with(&[0xFF, 0x0A]) || d.starts_with(&[0, 0, 0, 0x0C, b'J', b'X', b'L', b' '])
}

/// 큰 단일 프레임 VarDCT JXL을 가로 2등분할 Y 좌표 (방향 적용 후 기준).
/// 경계를 그룹(보통 256px) 안쪽에 둬 EPF/Gabor 패딩이 인접 그룹 1줄만 겹치게 함.
fn jxl_strip_split(img: &jxl_oxide::JxlImage) -> Option<u32> {
    let (w, h) = (img.width(), img.height());
    if (w as u64) * (h as u64) < 4_000_000 || img.num_loaded_frames() != 1 {
        return None;
    }
    let fh = img.frame_header(0)?;
    let ih = img.image_header();
    if fh.encoding != jxl_oxide::frame::Encoding::VarDct
        || !fh.frame_type.is_normal_frame()
        || !fh.is_last
        || fh.x0 != 0
        || fh.y0 != 0
        || fh.width != ih.size.width
        || fh.height != ih.size.height
        || fh.upsampling != 1
        || fh.ec_upsampling.iter().any(|&u| u != 1)
    {
        return None;
    }
    let g = fh.group_dim();
    let groups = h.div_ceil(g);
    if groups < 6 {
        return None;
    }
    // 16px 여유로 EPF(최대 6) + Gabor(1) + YCbCr(1) + 8px 정렬 패딩을 그룹 안에 가둠.
    let raw_split = ((groups / 2) * g).saturating_sub(16);
    let split = if matches!(ih.metadata.orientation, 3 | 4 | 7 | 8) {
        h.checked_sub(raw_split)?
    } else {
        raw_split
    };
    (split > 0 && split < h).then_some(split)
}

fn decode_jxl(data: &[u8], exif: &mut Vec<String>) -> Result<Out, String> {
    let mut img = jxl_oxide::JxlImage::builder().read(Cursor::new(data)).map_err(|e| e.to_string())?;
    let (w, h) = (img.width(), img.height());
    check_size(w, h)?;
    if let Ok(jxl_oxide::AuxBoxData::Data(raw)) = img.aux_boxes().first_exif() {
        if let Some(tiff) = raw.payload().get(raw.tiff_header_offset() as usize..).filter(|tiff| tiff.len() <= 1024 * 1024) {
            *exif = crate::metadata::from_tiff(tiff.to_vec());
        }
    }
    if let Some(split) = jxl_strip_split(&img) {
        img.set_image_region(jxl_oxide::CropInfo { left: 0, top: 0, width: w, height: split });
        let top = img.render_frame(0).map_err(|e| e.to_string())?;
        let mut px = Vec::with_capacity(w as usize * h as usize);
        append_jxl_render(&top, &mut px);
        drop(top);
        img.set_image_region(jxl_oxide::CropInfo { left: 0, top: split, width: w, height: h - split });
        let bottom = img.render_frame(0).map_err(|e| e.to_string())?;
        // Render가 출력 평면을 소유하므로 디코더 캐시는 픽셀 변환 전에 해제함.
        drop(img);
        append_jxl_render(&bottom, &mut px);
        return Ok((w, h, px, "JXL".into()));
    }
    let render = img.render_frame(0).map_err(|e| e.to_string())?;
    // Render가 출력 평면을 소유하므로 디코더 캐시는 픽셀 변환 전에 해제함.
    drop(img);
    let mut px = Vec::with_capacity(w as usize * h as usize);
    append_jxl_render(&render, &mut px);
    Ok((w, h, px, "JXL".into()))
}

fn append_jxl_render(render: &jxl_oxide::Render, px: &mut Vec<u32>) {
    let mut stream = render.stream();
    let (w, h, c) = (stream.width(), stream.height(), stream.channels() as usize);
    let mut row = vec![0u8; w as usize * c];
    for _ in 0..h {
        stream.write_to_buffer(&mut row);
        match c {
            1 => px.extend(row.iter().map(|&v| rgb(v, v, v))),
            2 => px.extend(row.chunks_exact(2).map(|p| blend(p[0], p[0], p[0], p[1]))),
            3 => px.extend(row.chunks_exact(3).map(|p| rgb(p[0], p[1], p[2]))),
            _ => px.extend(row.chunks_exact(c).map(|p| blend(p[0], p[1], p[2], p[3]))),
        }
    }
}

/// 기본 크기는 SVG에 적힌 크기 그대로 (긴 변 최대 4096px). 확대/축소는 render_svg로 다시 그림
fn decode_svg(data: &[u8]) -> Result<(Out, resvg::usvg::Tree), String> {
    use resvg::usvg;
    let tree = usvg::Tree::from_data(data, &usvg::Options::default(), &usvg::Resolvers::default())
        .map_err(|e| e.to_string())?;
    let size = tree.size();
    let s = (4096.0 / size.width().max(size.height())).min(1.0);
    let (w, h) = ((size.width() * s).round().max(1.0) as u32, (size.height() * s).round().max(1.0) as u32);
    let px = render_svg(&tree, w, h);
    Ok(((w, h, px, "SVG".into()), tree))
}

/// SVG를 w×h 크기에 맞춰 그림 (배경과 합성된 화면 픽셀)
pub fn render_svg(tree: &resvg::usvg::Tree, w: u32, h: u32) -> Vec<u32> {
    render_svg_region(tree, w, h, 0, 0, w, h)
}

/// SVG를 sw×sh 크기로 키웠을 때 (x, y)부터 w×h 영역만 그림 (아주 큰 확대에서 화면에 보이는 부분만)
pub fn render_svg_region(tree: &resvg::usvg::Tree, sw: u32, sh: u32, x: u32, y: u32, w: u32, h: u32) -> Vec<u32> {
    use resvg::tiny_skia;
    let Some(mut pm) = tiny_skia::Pixmap::new(w, h) else { return vec![BG; w as usize * h as usize] };
    let size = tree.size();
    let (kx, ky) = (sw as f32 / size.width(), sh as f32 / size.height());
    let t = tiny_skia::Transform::from_row(kx, 0.0, 0.0, ky, -(x as f32), -(y as f32));
    resvg::render(tree, t, &mut pm.as_mut());
    // tiny-skia는 premultiplied RGBA
    pm.data()
        .chunks_exact(4)
        .map(|p| {
            let inv = 255 - p[3] as u32;
            let bg = |sh: u32| (BG >> sh) & 0xFF;
            let c = |v: u8, sh: u32| (v as u32 + (bg(sh) * inv + 127) / 255).min(255);
            (c(p[0], 16) << 16) | (c(p[1], 8) << 8) | c(p[2], 0)
        })
        .collect()
}

#[inline]
pub fn rgb(r: u8, g: u8, b: u8) -> u32 {
    ((r as u32) << 16) | ((g as u32) << 8) | b as u32
}

#[inline]
pub fn blend(r: u8, g: u8, b: u8, a: u8) -> u32 {
    if a == 255 {
        return rgb(r, g, b);
    }
    let a = a as u32;
    let mix = |v: u8, sh: u32| (v as u32 * a + ((BG >> sh) & 0xFF) * (255 - a) + 127) / 255;
    (mix(r, 16) << 16) | (mix(g, 8) << 8) | mix(b, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 4000×2000(8MP) 사분면 색 JPEG. orient가 있으면 그 EXIF 방향을 넣음
    fn quadrants(orient: Option<u8>) -> Vec<u8> {
        use image::{ExtendedColorType, ImageEncoder, codecs::jpeg::JpegEncoder};
        let (w, h) = (4000u32, 2000u32);
        let colors = [[220, 30, 30], [30, 200, 40], [40, 60, 210], [230, 220, 50]];
        let mut raw = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                raw.extend_from_slice(&colors[(y >= h / 2) as usize * 2 + (x >= w / 2) as usize]);
            }
        }
        let mut jpeg = Vec::new();
        let mut enc = JpegEncoder::new_with_quality(&mut jpeg, 90);
        if let Some(o) = orient {
            // TIFF IFD: Orientation = o
            let mut tiff = b"II\x2a\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0".to_vec();
            tiff[18] = o;
            enc.set_exif_metadata(tiff).unwrap();
        }
        enc.write_image(&raw, w, h, ExtendedColorType::Rgb8).unwrap();
        jpeg
    }

    #[test]
    fn fit_decode_shrinks_big_jpeg_in_all_orientations() {
        for o in 1..=8u8 {
            let jpeg = quadrants(Some(o));
            let full = decode(jpeg.clone(), "q.jpg").unwrap();
            let fit = decode_fit(jpeg, "q.jpg", || Some((1280, 900))).unwrap();
            let turned = o >= 5;
            // 원본 크기는 같고 버퍼만 축소: 1280×900 창 맞춤을 채우는 가장 작은 비율
            // (가로 4000×2000 → 1/2, 세로 2000×4000 → 450×900이 목표라 1/4)
            let den = if turned { 4 } else { 2 };
            assert_eq!((fit.w, fit.h), (full.w, full.h), "orientation {o}");
            assert_eq!((fit.w, fit.h), if turned { (2000, 4000) } else { (4000, 2000) });
            assert_eq!((fit.pw, fit.ph), (fit.w / den, fit.h / den), "orientation {o}");
            assert_eq!(fit.exif, full.exif);
            for (fx, fy) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)] {
                let at = |d: &Decoded| d.px[(fy * d.ph as f64) as usize * d.pw as usize + (fx * d.pw as f64) as usize];
                let (a, b) = (at(&full), at(&fit));
                let close = (0..3).all(|i| ((a >> (8 * i)) & 0xFF).abs_diff((b >> (8 * i)) & 0xFF) <= 6);
                assert!(close, "orientation {o} at {fx},{fy}: {a:06x} vs {b:06x}");
            }
        }
    }

    #[test]
    fn fit_decode_keeps_full_path_when_not_applicable() {
        let jpeg = quadrants(None);
        // 창이 원본보다 크면 축소 없음
        let big = decode_fit(jpeg.clone(), "q.jpg", || Some((5000, 3000))).unwrap();
        assert_eq!((big.pw, big.ph), (4000, 2000));
        // progressive(SOF2) 표시가 있으면 축소 대상 아님
        let sof = jpeg.windows(2).position(|m| m == [0xFF, 0xC0]).unwrap();
        let mut progressive = jpeg.clone();
        progressive[sof + 1] = 0xC2;
        assert!(jpeg_header(&progressive).is_none());
        assert!(jpeg_header(&jpeg).is_some());
        // 8MP 미만은 viewport를 묻지 않고 기존 경로
        let mut small = Vec::new();
        image::RgbImage::new(64, 32).write_to(&mut Cursor::new(&mut small), ImageFormat::Jpeg).unwrap();
        let d = decode_fit(small, "s.jpg", || panic!("viewport asked")).unwrap();
        assert_eq!((d.w, d.h, d.pw, d.ph), (64, 32, 64, 32));
        // 잘린 헤더는 패닉 없이 None
        for n in 0..jpeg.len().min(700) {
            let _ = jpeg_header(&jpeg[..n]);
        }
    }

    #[test]
    fn fit_decode_shrinks_big_png() {
        use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
        let (w, h) = (4000u32, 2000u32);
        let colors = [[220u8, 30, 30], [30, 200, 40], [40, 60, 210], [230, 220, 50]];
        let mut raw = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                raw.extend_from_slice(&colors[(y >= h / 2) as usize * 2 + (x >= w / 2) as usize]);
            }
        }
        let mut png = Vec::new();
        PngEncoder::new_with_quality(
            &mut png,
            image::codecs::png::CompressionType::Fast,
            image::codecs::png::FilterType::NoFilter,
        )
        .write_image(&raw, w, h, ExtendedColorType::Rgb8)
        .unwrap();
        let fit = decode_fit(png, "big.png", || Some((1280, 900))).unwrap();
        assert_eq!((fit.w, fit.h), (w, h));
        assert_eq!((fit.pw, fit.ph), (1280, 640));
        assert_eq!(fit.px.len(), 1280 * 640);
        for (i, (fx, fy)) in [(0.25, 0.25), (0.75, 0.25), (0.25, 0.75), (0.75, 0.75)].into_iter().enumerate() {
            let p = fit.px[(fy * fit.ph as f64) as usize * fit.pw as usize + (fx * fit.pw as f64) as usize];
            let exp = rgb(colors[i][0], colors[i][1], colors[i][2]);
            let close = (0..3).all(|c| ((p >> (8 * c)) & 0xFF).abs_diff((exp >> (8 * c)) & 0xFF) <= 4);
            assert!(close, "quadrant {i}: {p:06x} vs {exp:06x}");
        }
    }

    #[test]
    fn jxl_strip_decode_matches_full_render() {
        const SAMPLE: &[u8] = include_bytes!("../tests/fixtures/strip-o7.jxl");
        let img = jxl_oxide::JxlImage::builder().read(Cursor::new(SAMPLE)).unwrap();
        assert_eq!(img.image_header().metadata.orientation, 7);
        assert!(jxl_strip_split(&img).is_some());
        let (w, h) = (img.width(), img.height());
        let render = img.render_frame(0).unwrap();
        drop(img);
        let mut full = Vec::with_capacity(w as usize * h as usize);
        append_jxl_render(&render, &mut full);

        let mut exif = Vec::new();
        let (dw, dh, px, fmt) = decode_jxl(SAMPLE, &mut exif).unwrap();
        assert_eq!((dw, dh, fmt.as_str()), (w, h, "JXL"));
        assert!(px == full, "strip decode differed from full render");
    }
}
