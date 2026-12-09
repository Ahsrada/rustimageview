//! 바이트 → 화면용 픽셀(0x00RRGGBB, 배경과 알파 합성 완료) 디코딩.

use std::io::Cursor;

use image::{DynamicImage, ImageDecoder, ImageReader};

use crate::source::ext_of;

pub const BG: u32 = 0x181818;

pub struct Decoded {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u32>,
    pub bytes: u64,
    pub format: String,
}

pub fn decode(data: &[u8], name: &str) -> Result<Decoded, String> {
    let ext = ext_of(name);
    let bytes = data.len() as u64;
    let (w, h, px, format) = if ext == "svg" || ext == "svgz" {
        decode_svg(data)?
    } else if ext == "jxl" || is_jxl(data) {
        decode_jxl(data)?
    } else {
        decode_raster(data, &ext)?
    };
    Ok(Decoded { w, h, px, bytes, format })
}

type Out = (u32, u32, Vec<u32>, String);

fn decode_raster(data: &[u8], ext: &str) -> Result<Out, String> {
    let mut reader = ImageReader::new(Cursor::new(data)).with_guessed_format().map_err(|e| e.to_string())?;
    if reader.format().is_none() {
        if let Some(f) = image::ImageFormat::from_extension(ext) {
            reader.set_format(f);
        }
    }
    let format = reader.format().map(|f| format!("{f:?}").to_uppercase()).unwrap_or_else(|| ext.to_uppercase());
    let mut dec = reader.into_decoder().map_err(|e| e.to_string())?;
    let orient = dec.orientation().ok();
    let mut img = DynamicImage::from_decoder(dec).map_err(|e| e.to_string())?;
    if let Some(o) = orient {
        img.apply_orientation(o);
    }
    let (w, h) = (img.width(), img.height());
    let px = match img {
        DynamicImage::ImageRgb8(b) => b.pixels().map(|p| rgb(p[0], p[1], p[2])).collect(),
        DynamicImage::ImageLuma8(b) => b.pixels().map(|p| rgb(p[0], p[0], p[0])).collect(),
        other => other.into_rgba8().pixels().map(|p| blend(p[0], p[1], p[2], p[3])).collect(),
    };
    Ok((w, h, px, format))
}

fn is_jxl(d: &[u8]) -> bool {
    d.starts_with(&[0xFF, 0x0A]) || d.starts_with(&[0, 0, 0, 0x0C, b'J', b'X', b'L', b' '])
}

fn decode_jxl(data: &[u8]) -> Result<Out, String> {
    let img = jxl_oxide::JxlImage::builder().read(Cursor::new(data)).map_err(|e| e.to_string())?;
    let render = img.render_frame(0).map_err(|e| e.to_string())?;
    let mut stream = render.stream();
    let (w, h, c) = (stream.width(), stream.height(), stream.channels() as usize);
    let mut buf = vec![0u8; w as usize * h as usize * c];
    stream.write_to_buffer(&mut buf);
    let px = match c {
        1 => buf.iter().map(|&v| rgb(v, v, v)).collect(),
        2 => buf.chunks_exact(2).map(|p| blend(p[0], p[0], p[0], p[1])).collect(),
        3 => buf.chunks_exact(3).map(|p| rgb(p[0], p[1], p[2])).collect(),
        _ => buf.chunks_exact(c).map(|p| blend(p[0], p[1], p[2], p[3])).collect(),
    };
    Ok((w, h, px, "JXL".into()))
}

fn decode_svg(data: &[u8]) -> Result<Out, String> {
    use resvg::{tiny_skia, usvg};
    let tree = usvg::Tree::from_data(data, &usvg::Options::default(), &usvg::Resolvers::default())
        .map_err(|e| e.to_string())?;
    let size = tree.size();
    let max = size.width().max(size.height()).max(1.0);
    // 작은 SVG는 최소 1024px로 렌더, 최대 8192px
    let s = (1024.0 / max).max(1.0).min(8192.0 / max);
    let (w, h) = ((size.width() * s).ceil().max(1.0) as u32, (size.height() * s).ceil().max(1.0) as u32);
    let mut pm = tiny_skia::Pixmap::new(w, h).ok_or("invalid svg size")?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(s, s), &mut pm.as_mut());
    // tiny-skia는 premultiplied RGBA
    let px = pm
        .data()
        .chunks_exact(4)
        .map(|p| {
            let inv = 255 - p[3] as u32;
            let bg = |sh: u32| (BG >> sh) & 0xFF;
            let c = |v: u8, sh: u32| (v as u32 + (bg(sh) * inv + 127) / 255).min(255);
            (c(p[0], 16) << 16) | (c(p[1], 8) << 8) | c(p[2], 0)
        })
        .collect();
    Ok((w, h, px, "SVG".into()))
}

#[inline]
fn rgb(r: u8, g: u8, b: u8) -> u32 {
    ((r as u32) << 16) | ((g as u32) << 8) | b as u32
}

#[inline]
fn blend(r: u8, g: u8, b: u8, a: u8) -> u32 {
    if a == 255 {
        return rgb(r, g, b);
    }
    let a = a as u32;
    let mix = |v: u8, sh: u32| (v as u32 * a + ((BG >> sh) & 0xFF) * (255 - a) + 127) / 255;
    (mix(r, 16) << 16) | (mix(g, 8) << 8) | mix(b, 0)
}
