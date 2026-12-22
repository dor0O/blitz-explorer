//! Декодирование картинок в RGBA8: поверхности DDS/PVR (BCn, ETC, PVRTC, ASTC,
//! несжатые), WebP/PNG/JPEG/TGA/BMP (через crate `image`), карты высот.

use crate::texture::{PixelFormat, Surface, TextureInfo};
use crate::util::{FormatError, Reader, Result};

/// RGBA8 без премультипликации.
#[derive(Clone)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl std::fmt::Debug for RgbaImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RgbaImage({}x{})", self.width, self.height)
    }
}

impl RgbaImage {
    pub fn new(width: u32, height: u32) -> Self {
        RgbaImage { width, height, pixels: vec![0; width as usize * height as usize * 4] }
    }

    pub fn pixel(&self, x: u32, y: u32) -> [u8; 4] {
        let i = (y as usize * self.width as usize + x as usize) * 4;
        [self.pixels[i], self.pixels[i + 1], self.pixels[i + 2], self.pixels[i + 3]]
    }

    /// Сохранить в PNG.
    pub fn to_png(&self) -> std::result::Result<Vec<u8>, String> {
        let mut out = Vec::new();
        let enc = image::codecs::png::PngEncoder::new(&mut out);
        use image::ImageEncoder;
        enc.write_image(&self.pixels, self.width, self.height, image::ExtendedColorType::Rgba8)
            .map_err(|e| e.to_string())?;
        Ok(out)
    }

    /// Вырезать прямоугольник (обрезается по краям картинки); None, если он пустой.
    pub fn crop(&self, x: i64, y: i64, w: i64, h: i64) -> Option<RgbaImage> {
        let x0 = x.clamp(0, self.width as i64);
        let y0 = y.clamp(0, self.height as i64);
        let x1 = (x + w).clamp(0, self.width as i64);
        let y1 = (y + h).clamp(0, self.height as i64);
        if x1 <= x0 || y1 <= y0 {
            return None;
        }
        let (cw, ch) = ((x1 - x0) as u32, (y1 - y0) as u32);
        let mut out = RgbaImage::new(cw, ch);
        for row in 0..ch as usize {
            let src = ((y0 as usize + row) * self.width as usize + x0 as usize) * 4;
            let dst = row * cw as usize * 4;
            out.pixels[dst..dst + cw as usize * 4].copy_from_slice(&self.pixels[src..src + cw as usize * 4]);
        }
        Some(out)
    }

    /// Уменьшить вдвое (для превью и загрузки огромных картинок).
    pub fn half(&self) -> RgbaImage {
        let w = (self.width / 2).max(1);
        let h = (self.height / 2).max(1);
        let mut out = RgbaImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let mut acc = [0u32; 4];
                for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                    let sx = (x * 2 + dx).min(self.width - 1);
                    let sy = (y * 2 + dy).min(self.height - 1);
                    let p = self.pixel(sx, sy);
                    for c in 0..4 {
                        acc[c] += p[c] as u32;
                    }
                }
                let i = (y as usize * w as usize + x as usize) * 4;
                for c in 0..4 {
                    out.pixels[i + c] = ((acc[c] + 2) / 4) as u8;
                }
            }
        }
        out
    }
}

fn bgra_to_rgba(buf: &[u32], out: &mut [u8]) {
    for (i, &p) in buf.iter().enumerate() {
        let b = p.to_le_bytes();
        out[i * 4] = b[2];
        out[i * 4 + 1] = b[1];
        out[i * 4 + 2] = b[0];
        out[i * 4 + 3] = b[3];
    }
}

fn expand_bits(v: u32, bits: u32) -> u8 {
    if bits == 0 {
        return 0;
    }
    if bits >= 8 {
        return (v >> (bits - 8)) as u8;
    }
    let max = (1u32 << bits) - 1;
    ((v * 255 + max / 2) / max) as u8
}

fn mask_channel(px: u32, mask: u32) -> Option<u8> {
    if mask == 0 {
        return None;
    }
    let shift = mask.trailing_zeros();
    let bits = (mask >> shift).count_ones();
    Some(expand_bits((px & mask) >> shift, bits))
}

fn f16_to_u8(h: u16) -> u8 {
    let f = half::f16::from_bits(h).to_f32();
    (f.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

fn f32_to_u8(f: f32) -> u8 {
    (f.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

/// Декодировать одну поверхность текстуры.
/// BC6H. Отдельно от остальных: texture2ddecoder неверно читает блоки с 16-битными крайними
/// цветами (а их даёт любая одноцветная область).
fn decode_bc6h(src: &[u8], signed: bool, img: &mut RgbaImage) -> Result<()> {
    let (w, h) = (img.width as usize, img.height as usize);
    if src.len() < w.div_ceil(4) * h.div_ceil(4) * 16 {
        return Err(FormatError::invalid("не хватает данных поверхности"));
    }
    for (i, b) in src.chunks_exact(16).take(w.div_ceil(4) * h.div_ceil(4)).enumerate() {
        let (bx, by) = (i % w.div_ceil(4) * 4, i / w.div_ceil(4) * 4);
        let mut px = [half::f16::ZERO; 48];
        block_compression::decode::decode_block_bc6h(b, &mut px, 12, signed);
        for y in 0..4.min(h - by) {
            for x in 0..4.min(w - bx) {
                let o = ((by + y) * w + bx + x) * 4;
                let c = &px[y * 12 + x * 3..];
                img.pixels[o..o + 4].copy_from_slice(&[f16_to_u8(c[0].to_bits()), f16_to_u8(c[1].to_bits()), f16_to_u8(c[2].to_bits()), 255]);
            }
        }
    }
    Ok(())
}

pub fn decode_surface(data: &[u8], info: &TextureInfo, s: &Surface) -> Result<RgbaImage> {
    let src = data
        .get(s.offset..s.offset + s.len)
        .ok_or_else(|| FormatError::invalid("поверхность выходит за пределы данных"))?;
    let (w, h) = (s.width as usize, s.height as usize);
    let mut img = RgbaImage::new(s.width, s.height);
    use PixelFormat::*;
    let compressed: Option<fn(&[u8], usize, usize, &mut [u32]) -> std::result::Result<(), &'static str>> = match info.format {
        Bc1 => Some(texture2ddecoder::decode_bc1a),
        Bc2 => Some(texture2ddecoder::decode_bc2),
        Bc3 => Some(texture2ddecoder::decode_bc3),
        Bc4 | Bc4S => Some(texture2ddecoder::decode_bc4),
        Bc5 | Bc5S => Some(texture2ddecoder::decode_bc5),
        Bc7 => Some(texture2ddecoder::decode_bc7),
        Etc1 => Some(texture2ddecoder::decode_etc1),
        Etc2Rgb => Some(texture2ddecoder::decode_etc2_rgb),
        Etc2Rgba => Some(texture2ddecoder::decode_etc2_rgba8),
        Etc2RgbA1 => Some(texture2ddecoder::decode_etc2_rgba1),
        EacR11 => Some(texture2ddecoder::decode_eacr),
        EacRg11 => Some(texture2ddecoder::decode_eacrg),
        Pvrtc2Rgb | Pvrtc2Rgba => Some(texture2ddecoder::decode_pvrtc_2bpp),
        Pvrtc4Rgb | Pvrtc4Rgba => Some(texture2ddecoder::decode_pvrtc_4bpp),
        _ => None,
    };
    if let Bc6hU | Bc6hS = info.format {
        decode_bc6h(src, info.format == Bc6hS, &mut img)?;
        return Ok(img);
    }
    if let Some(f) = compressed {
        let mut buf = vec![0u32; w * h];
        f(src, w, h, &mut buf).map_err(|e| FormatError::invalid(format!("декодер {}: {e}", info.format.name())))?;
        bgra_to_rgba(&buf, &mut img.pixels);
        return Ok(img);
    }
    if let Astc(bw, bh) = info.format {
        let mut buf = vec![0u32; w * h];
        texture2ddecoder::decode_astc(src, w, h, bw as usize, bh as usize, &mut buf)
            .map_err(|e| FormatError::invalid(format!("декодер ASTC: {e}")))?;
        bgra_to_rgba(&buf, &mut img.pixels);
        return Ok(img);
    }
    let n = w * h;
    let out = &mut img.pixels;
    let need = |bpp: usize| -> Result<()> {
        if src.len() < n * bpp {
            Err(FormatError::invalid("не хватает данных поверхности"))
        } else {
            Ok(())
        }
    };
    match info.format {
        Masked { bpp, r, g, b, a } => {
            let bytes = (bpp as usize).div_ceil(8).max(1);
            need(bytes)?;
            let luminance = r != 0 && g == 0 && b == 0;
            for i in 0..n {
                let mut px = 0u32;
                for k in 0..bytes.min(4) {
                    px |= (src[i * bytes + k] as u32) << (8 * k);
                }
                let rv = mask_channel(px, r).unwrap_or(0);
                let gv = if luminance { rv } else { mask_channel(px, g).unwrap_or(0) };
                let bv = if luminance { rv } else { mask_channel(px, b).unwrap_or(0) };
                let av = mask_channel(px, a);
                let (rv, gv, bv, av) = if r == 0 && g == 0 && b == 0 {
                    // Только альфа: показываем как оттенки серого.
                    let x = av.unwrap_or(255);
                    (x, x, x, x)
                } else {
                    (rv, gv, bv, av.unwrap_or(255))
                };
                out[i * 4..i * 4 + 4].copy_from_slice(&[rv, gv, bv, av]);
            }
        }
        Channels8 { order, count } => {
            let c = count as usize;
            need(c)?;
            for i in 0..n {
                let mut px = [0u8, 0, 0, 255];
                let mut lum = None;
                let mut alpha_only = c == 1;
                for k in 0..c {
                    let v = src[i * c + k];
                    match order[k] {
                        b'r' => {
                            px[0] = v;
                            alpha_only = false
                        }
                        b'g' => px[1] = v,
                        b'b' => px[2] = v,
                        b'a' => px[3] = v,
                        b'l' => {
                            lum = Some(v);
                            alpha_only = false
                        }
                        _ => {}
                    }
                }
                if let Some(l) = lum {
                    px[0] = l;
                    px[1] = l;
                    px[2] = l;
                }
                if alpha_only && order[0] == b'a' {
                    let a = px[3];
                    px = [a, a, a, a];
                } else if c == 1 && order[0] == b'r' {
                    px[1] = px[0];
                    px[2] = px[0];
                }
                out[i * 4..i * 4 + 4].copy_from_slice(&px);
            }
        }
        R8 => {
            need(1)?;
            for i in 0..n {
                let v = src[i];
                out[i * 4..i * 4 + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        A8 => {
            need(1)?;
            for i in 0..n {
                let v = src[i];
                out[i * 4..i * 4 + 4].copy_from_slice(&[v, v, v, v]);
            }
        }
        Rg8 => {
            need(2)?;
            for i in 0..n {
                out[i * 4..i * 4 + 4].copy_from_slice(&[src[i * 2], src[i * 2 + 1], 0, 255]);
            }
        }
        B5G6R5 => {
            need(2)?;
            for i in 0..n {
                let v = u16::from_le_bytes([src[i * 2], src[i * 2 + 1]]) as u32;
                out[i * 4..i * 4 + 4].copy_from_slice(&[
                    expand_bits(v >> 11 & 31, 5),
                    expand_bits(v >> 5 & 63, 6),
                    expand_bits(v & 31, 5),
                    255,
                ]);
            }
        }
        B5G5R5A1 => {
            need(2)?;
            for i in 0..n {
                let v = u16::from_le_bytes([src[i * 2], src[i * 2 + 1]]) as u32;
                out[i * 4..i * 4 + 4].copy_from_slice(&[
                    expand_bits(v >> 10 & 31, 5),
                    expand_bits(v >> 5 & 31, 5),
                    expand_bits(v & 31, 5),
                    if v & 0x8000 != 0 { 255 } else { 0 },
                ]);
            }
        }
        B4G4R4A4 => {
            need(2)?;
            for i in 0..n {
                let v = u16::from_le_bytes([src[i * 2], src[i * 2 + 1]]) as u32;
                out[i * 4..i * 4 + 4].copy_from_slice(&[
                    expand_bits(v >> 8 & 15, 4),
                    expand_bits(v >> 4 & 15, 4),
                    expand_bits(v & 15, 4),
                    expand_bits(v >> 12 & 15, 4),
                ]);
            }
        }
        Rgba4444 => {
            need(2)?;
            for i in 0..n {
                let v = u16::from_le_bytes([src[i * 2], src[i * 2 + 1]]) as u32;
                out[i * 4..i * 4 + 4].copy_from_slice(&[
                    expand_bits(v >> 12 & 15, 4),
                    expand_bits(v >> 8 & 15, 4),
                    expand_bits(v >> 4 & 15, 4),
                    expand_bits(v & 15, 4),
                ]);
            }
        }
        Rgba5551 => {
            need(2)?;
            for i in 0..n {
                let v = u16::from_le_bytes([src[i * 2], src[i * 2 + 1]]) as u32;
                out[i * 4..i * 4 + 4].copy_from_slice(&[
                    expand_bits(v >> 11 & 31, 5),
                    expand_bits(v >> 6 & 31, 5),
                    expand_bits(v >> 1 & 31, 5),
                    if v & 1 != 0 { 255 } else { 0 },
                ]);
            }
        }
        R16 => {
            need(2)?;
            for i in 0..n {
                let v = src[i * 2 + 1];
                out[i * 4..i * 4 + 4].copy_from_slice(&[v, v, v, 255]);
            }
        }
        Rgba16 => {
            need(8)?;
            for i in 0..n {
                for c in 0..4 {
                    out[i * 4 + c] = src[i * 8 + c * 2 + 1];
                }
            }
        }
        R16F | Rg16F | Rgba16F => {
            let c = match info.format {
                R16F => 1,
                Rg16F => 2,
                _ => 4,
            };
            need(c * 2)?;
            for i in 0..n {
                let mut px = [0u8, 0, 0, 255];
                for k in 0..c {
                    px[k] = f16_to_u8(u16::from_le_bytes([src[(i * c + k) * 2], src[(i * c + k) * 2 + 1]]));
                }
                if c == 1 {
                    px[1] = px[0];
                    px[2] = px[0];
                }
                out[i * 4..i * 4 + 4].copy_from_slice(&px);
            }
        }
        R32F | Rg32F | Rgba32F => {
            let c = match info.format {
                R32F => 1,
                Rg32F => 2,
                _ => 4,
            };
            need(c * 4)?;
            for i in 0..n {
                let mut px = [0u8, 0, 0, 255];
                for k in 0..c {
                    let o = (i * c + k) * 4;
                    px[k] = f32_to_u8(f32::from_le_bytes(src[o..o + 4].try_into().unwrap()));
                }
                if c == 1 {
                    px[1] = px[0];
                    px[2] = px[0];
                }
                out[i * 4..i * 4 + 4].copy_from_slice(&px);
            }
        }
        Rgb10A2 => {
            need(4)?;
            for i in 0..n {
                let v = u32::from_le_bytes(src[i * 4..i * 4 + 4].try_into().unwrap());
                out[i * 4..i * 4 + 4].copy_from_slice(&[
                    expand_bits(v & 1023, 10),
                    expand_bits(v >> 10 & 1023, 10),
                    expand_bits(v >> 20 & 1023, 10),
                    expand_bits(v >> 30 & 3, 2),
                ]);
            }
        }
        other => {
            return Err(FormatError::invalid(format!("формат {} пока не декодируется", other.name())));
        }
    }
    Ok(img)
}

/// Сведения о «простой» картинке (WebP/PNG/JPEG/TGA/BMP).
#[derive(Debug, Clone)]
pub struct ImageMeta {
    pub kind: &'static str,
    pub fields: Vec<(String, String)>,
}

pub fn sniff_image(data: &[u8]) -> Option<&'static str> {
    if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
        Some("WebP")
    } else if data.starts_with(&[0x89, b'P', b'N', b'G']) {
        Some("PNG")
    } else if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some("JPEG")
    } else if data.starts_with(b"BM") && data.len() > 26 {
        Some("BMP")
    } else {
        None
    }
}

/// Декодировать WebP/PNG/JPEG/TGA/BMP. `ext` — подсказка (для TGA без сигнатуры).
pub fn decode_image(data: &[u8], ext: &str) -> Result<(RgbaImage, ImageMeta)> {
    let kind = sniff_image(data).unwrap_or(if ext.eq_ignore_ascii_case("tga") { "TGA" } else { "?" });
    let fmt = match kind {
        "WebP" => image::ImageFormat::WebP,
        "PNG" => image::ImageFormat::Png,
        "JPEG" => image::ImageFormat::Jpeg,
        "BMP" => image::ImageFormat::Bmp,
        "TGA" => image::ImageFormat::Tga,
        _ => return Err(FormatError::invalid("неизвестный формат картинки")),
    };
    let mut fields = vec![("Формат".to_string(), kind.to_string())];
    if kind == "WebP" {
        // Тип кодирования по первому чанку.
        if data.len() >= 16 {
            let chunk = String::from_utf8_lossy(&data[12..16]).to_string();
            fields.push(("Чанк".into(), chunk.trim().to_string()));
        }
    }
    let img = image::load_from_memory_with_format(data, fmt).map_err(|e| FormatError::invalid(format!("{kind}: {e}")))?;
    fields.push(("Цвет".into(), format!("{:?}", img.color())));
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    fields.push(("Размер".into(), format!("{w} × {h}")));
    Ok((RgbaImage { width: w, height: h, pixels: rgba.into_raw() }, ImageMeta { kind, fields }))
}

/// Карта высот DAVA (.heightmap): u32 размер, u32 размер тайла, затем u16 × размер².
pub struct Heightmap {
    pub size: u32,
    pub tile: u32,
    pub heights: Vec<u16>,
}

pub fn parse_heightmap(data: &[u8]) -> Result<Heightmap> {
    let mut r = Reader::new(data);
    let size = r.u32()?;
    let tile = r.u32()?;
    let n = size as usize * size as usize;
    if size == 0 || size > 16384 || r.remaining() < n * 2 {
        return Err(FormatError::invalid(format!("размер карты высот {size} не сходится с длиной файла")));
    }
    let raw: Vec<u16> = r.bytes(n * 2)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    // Высоты лежат тайлами tile×tile (тайлы по строкам, внутри тайла — по строкам).
    let s = size as usize;
    let t = tile as usize;
    let heights = if t > 1 && t < s && s % t == 0 {
        let mut h = vec![0u16; n];
        let mut k = 0;
        for ty in (0..s).step_by(t) {
            for tx in (0..s).step_by(t) {
                for yy in 0..t {
                    let row = (ty + yy) * s + tx;
                    h[row..row + t].copy_from_slice(&raw[k..k + t]);
                    k += t;
                }
            }
        }
        h
    } else {
        raw
    };
    Ok(Heightmap { size, tile, heights })
}

impl Heightmap {
    /// Картинка в оттенках серого с растяжкой диапазона.
    pub fn to_image(&self) -> RgbaImage {
        let mn = *self.heights.iter().min().unwrap_or(&0) as f32;
        let mx = *self.heights.iter().max().unwrap_or(&1) as f32;
        let k = if mx > mn { 255.0 / (mx - mn) } else { 0.0 };
        let mut img = RgbaImage::new(self.size, self.size);
        for (i, &v) in self.heights.iter().enumerate() {
            let g = ((v as f32 - mn) * k) as u8;
            img.pixels[i * 4..i * 4 + 4].copy_from_slice(&[g, g, g, 255]);
        }
        img
    }
}

/// Признак .heightmap по содержимому.
pub fn looks_like_heightmap(data: &[u8]) -> bool {
    if data.len() < 8 {
        return false;
    }
    let size = u32::from_le_bytes(data[..4].try_into().unwrap()) as usize;
    size > 0 && size <= 16384 && data.len() == 8 + size * size * 2
}
