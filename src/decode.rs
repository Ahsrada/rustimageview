//! 바이트 → 화면용 픽셀(0x00RRGGBB, 배경과 알파 합성 완료) 디코딩.

use std::io::Cursor;
use std::sync::Arc;
use std::time::Duration;

use image::{AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader};

use crate::source::ext_of;

pub const BG: u32 = 0x181818;

pub struct Decoded {
    pub w: u32,
    pub h: u32,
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
    pub format: ImageFormat,
    pub data: Arc<[u8]>,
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
    Ok(Decoded { w, h, px, bytes, format, exif, anim, svg })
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
            let first_delay = frame_delay(&first);
            let buf = first.into_buffer();
            let (w, h) = buf.dimensions();
            let px = rgba_to_px(buf.as_raw());
            let name = if f == ImageFormat::Png { "APNG".into() } else { format };
            return Ok(((w, h, px, name), animated.then(|| Anim { format: f, data, first_delay })));
        }
    }
    let mut dec = reader.into_decoder().map_err(|e| e.to_string())?;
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
    let mut img = DynamicImage::from_decoder(dec).map_err(|e| e.to_string())?;
    if let Some(o) = orient {
        img.apply_orientation(o);
    }
    let (w, h) = (img.width(), img.height());
    let px = match img {
        DynamicImage::ImageRgb8(b) => b.pixels().map(|p| rgb(p[0], p[1], p[2])).collect(),
        DynamicImage::ImageLuma8(b) => b.pixels().map(|p| rgb(p[0], p[0], p[0])).collect(),
        other => rgba_to_px(other.into_rgba8().as_raw()),
    };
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

fn decode_jxl(data: &[u8], exif: &mut Vec<String>) -> Result<Out, String> {
    let img = jxl_oxide::JxlImage::builder().read(Cursor::new(data)).map_err(|e| e.to_string())?;
    check_size(img.width(), img.height())?;
    if let Ok(jxl_oxide::AuxBoxData::Data(raw)) = img.aux_boxes().first_exif() {
        if let Some(tiff) = raw.payload().get(raw.tiff_header_offset() as usize..).filter(|tiff| tiff.len() <= 1024 * 1024) {
            *exif = crate::metadata::from_tiff(tiff.to_vec());
        }
    }
    let render = img.render_frame(0).map_err(|e| e.to_string())?;
    // Render가 출력 평면을 소유하므로 디코더 캐시는 픽셀 변환 전에 해제함.
    drop(img);
    let mut stream = render.stream();
    let (w, h, c) = (stream.width(), stream.height(), stream.channels() as usize);
    let mut px = Vec::with_capacity(w as usize * h as usize);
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
    Ok((w, h, px, "JXL".into()))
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
