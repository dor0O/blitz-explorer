//! Кодирование картинок в форматы текстур игры и подмена картинки внутри готовой
//! текстуры: заголовок, формат, размер и число мипов остаются как у оригинала.

use block_compression::encode::{compress_rgba16, compress_rgba8};
use block_compression::{BC6HSettings, BC7Settings, CompressionVariant};

use crate::picture::{self, RgbaImage};
use crate::texture::{self, PixelFormat};

/// Закодировать картинку. Умеет BC1–BC7 (кроме знаковых) и несжатые 8 бит на канал.
/// `punch_through` — для BC1: прозрачные пиксели оставить прозрачными.
pub fn encode_surface(format: PixelFormat, img: &RgbaImage, punch_through: bool) -> Result<Vec<u8>, String> {
    let has_alpha = img.pixels.iter().skip(3).step_by(4).any(|&a| a < 255);
    let variant = match format {
        PixelFormat::Bc1 => CompressionVariant::BC1,
        PixelFormat::Bc2 => CompressionVariant::BC2,
        PixelFormat::Bc3 => CompressionVariant::BC3,
        PixelFormat::Bc4 => CompressionVariant::BC4,
        PixelFormat::Bc5 => CompressionVariant::BC5,
        PixelFormat::Bc6hU => CompressionVariant::BC6H(BC6HSettings::basic()),
        PixelFormat::Bc7 if has_alpha => CompressionVariant::BC7(BC7Settings::alpha_basic()),
        PixelFormat::Bc7 => CompressionVariant::BC7(BC7Settings::opaque_basic()),
        _ => return encode_plain(format, img),
    };
    // Блоки 4×4: картинку, не кратную четырём, дополняем повтором крайних пикселей.
    let (w, h) = (img.width.max(1).next_multiple_of(4), img.height.max(1).next_multiple_of(4));
    let padded;
    let src = if (w, h) == (img.width, img.height) {
        &img.pixels
    } else {
        let mut p = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                p.extend(img.pixel(x.min(img.width - 1), y.min(img.height - 1)));
            }
        }
        padded = p;
        &padded
    };
    // Полосами блоков в несколько потоков: BC7 на больших картинках медленный.
    let row = variant.bytes_per_row(w) as usize;
    let mut out = vec![0u8; variant.blocks_byte_size(w, h)];
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let rows = ((h / 4) as usize).div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for (chunk, pixels) in out.chunks_mut(rows * row).zip(src.chunks(rows * 4 * w as usize * 4)) {
            let lines = (pixels.len() / (w as usize * 4)) as u32;
            s.spawn(move || {
                if format == PixelFormat::Bc6hU {
                    // Без пересчёта гаммы: программа показывает и выгружает эти значения как есть.
                    let hdr: Vec<half::f16> = pixels.iter().map(|&v| half::f16::from_f32(v as f32 / 255.0)).collect();
                    compress_rgba16(variant, &hdr, chunk, w, lines, w * 4);
                } else {
                    compress_rgba8(variant, pixels, chunk, w, lines, w * 4);
                }
            });
        }
    });
    let block = |i: usize| -> [[u8; 4]; 16] {
        let (bx, by) = (i % (w as usize / 4) * 4, i / (w as usize / 4) * 4);
        std::array::from_fn(|k| {
            let o = ((by + k / 4) * w as usize + bx + k % 4) * 4;
            [src[o], src[o + 1], src[o + 2], src[o + 3]]
        })
    };
    match format {
        // Кодировщик отбрасывает дробную часть 4-битной альфы; округляем сами.
        PixelFormat::Bc2 => {
            for (i, b) in out.chunks_exact_mut(16).enumerate() {
                let a = block(i).iter().enumerate().fold(0u64, |acc, (k, p)| acc | ((p[3] as u64 * 15 + 127) / 255) << (k * 4));
                b[..8].copy_from_slice(&a.to_le_bytes());
            }
        }
        PixelFormat::Bc1 if punch_through => {
            for (i, b) in out.chunks_exact_mut(8).enumerate() {
                let px = block(i);
                if px.iter().any(|p| p[3] < 128) {
                    b.copy_from_slice(&bc1_transparent(&px));
                }
            }
        }
        _ => {}
    }
    Ok(out)
}

/// Блок BC1 с прозрачностью: два цвета, их среднее и «пусто» (номер 3).
fn bc1_transparent(px: &[[u8; 4]; 16]) -> [u8; 8] {
    let to565 = |p: [u8; 4]| ((p[0] as u32 * 31 + 127) / 255) << 11 | ((p[1] as u32 * 63 + 127) / 255) << 5 | (p[2] as u32 * 31 + 127) / 255;
    let from565 = |c: u32| [((c >> 11) * 255 / 31) as i32, ((c >> 5 & 63) * 255 / 63) as i32, ((c & 31) * 255 / 31) as i32];
    let dist = |a: [i32; 3], b: [i32; 3]| (0..3).map(|i| (a[i] - b[i]).pow(2)).sum::<i32>();
    let rgb = |p: [u8; 4]| [p[0] as i32, p[1] as i32, p[2] as i32];
    let solid: Vec<[u8; 4]> = px.iter().copied().filter(|p| p[3] >= 128).collect();
    // Крайние цвета — самая далёкая пара.
    let (mut far, mut best) = (([0u8; 4], [0u8; 4]), -1);
    for (i, &a) in solid.iter().enumerate() {
        for &b in &solid[i..] {
            if dist(rgb(a), rgb(b)) > best {
                (far, best) = ((a, b), dist(rgb(a), rgb(b)));
            }
        }
    }
    let (a, b) = (to565(far.0), to565(far.1));
    // Режим с прозрачностью включается порядком цветов: первый не больше второго.
    let (c0, c1) = (a.min(b), a.max(b));
    let (e0, e1) = (from565(c0), from565(c1));
    let mid: [i32; 3] = std::array::from_fn(|i| (e0[i] + e1[i]) / 2);
    let mut bits = 0u32;
    for (k, &p) in px.iter().enumerate() {
        let i = if p[3] < 128 { 3 } else { (0..3).min_by_key(|&i| dist(rgb(p), [e0, e1, mid][i])).unwrap_or(0) as u32 };
        bits |= i << (k * 2);
    }
    let mut out = [0u8; 8];
    out[..2].copy_from_slice(&(c0 as u16).to_le_bytes());
    out[2..4].copy_from_slice(&(c1 as u16).to_le_bytes());
    out[4..].copy_from_slice(&bits.to_le_bytes());
    out
}

fn encode_plain(format: PixelFormat, img: &RgbaImage) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    match format {
        PixelFormat::Masked { bpp, r, g, b, a } if bpp >= 8 && bpp <= 32 && bpp % 8 == 0 => {
            // Только альфа — картинка в оттенках серого, как её показывает и выгружает программа.
            let alpha_only = r == 0 && g == 0 && b == 0;
            for p in img.pixels.chunks_exact(4) {
                let mut v = 0u32;
                for (mask, c) in [(r, p[0]), (g, p[1]), (b, p[2]), (a, if alpha_only { p[0] } else { p[3] })] {
                    if mask != 0 {
                        let max = (mask >> mask.trailing_zeros()) as u64;
                        v |= ((c as u64 * max + 127) / 255) as u32 * (mask & mask.wrapping_neg());
                    }
                }
                out.extend(&v.to_le_bytes()[..bpp as usize / 8]);
            }
        }
        PixelFormat::Channels8 { order, count } => {
            for p in img.pixels.chunks_exact(4) {
                out.extend(order[..count as usize].iter().map(|c| match c {
                    b'g' => p[1],
                    b'b' => p[2],
                    b'a' if count > 1 => p[3],
                    _ => p[0],
                }));
            }
        }
        other => return Err(format!("кодировать в формат {} программа не умеет (умеет BC1–BC7 и несжатые 8 бит на канал)", other.name())),
    }
    Ok(out)
}

/// Привести к размеру (с фильтром Ланцоша).
pub fn resize(img: &RgbaImage, w: u32, h: u32) -> RgbaImage {
    if (img.width, img.height) == (w, h) {
        return img.clone();
    }
    let buf = image::RgbaImage::from_raw(img.width, img.height, img.pixels.clone()).expect("размер RGBA");
    let r = image::imageops::resize(&buf, w, h, image::imageops::FilterType::Lanczos3);
    RgbaImage { width: w, height: h, pixels: r.into_raw() }
}

pub struct Imported {
    pub data: Vec<u8>,
    pub notes: Vec<String>,
}

/// Вставить картинку в текстуру `original` (DDS или PVR без DVPL): тот же заголовок,
/// формат, размер и мипы, другое содержимое.
pub fn import(original: &[u8], img: &RgbaImage) -> Result<Imported, String> {
    let info = texture::parse(original).map_err(|e| e.to_string())?;
    if info.faces != 1 || info.depth > 1 {
        return Err(format!("в оригинале граней и слоёв: {} — одной картинкой такую текстуру не заменить", info.faces.max(info.depth)));
    }
    let mut surfaces = info.surfaces.clone();
    surfaces.sort_by_key(|s| s.mip);
    let first = surfaces.first().ok_or("в оригинале нет ни одной поверхности")?.clone();
    if img.width == 0 || img.height == 0 {
        return Err("пустая картинка".into());
    }
    let mut notes = Vec::new();
    if (img.width, img.height) != (first.width, first.height) {
        notes.push(format!("картинка {}×{} приведена к размеру оригинала {}×{}", img.width, img.height, first.width, first.height));
        if img.width as u64 * first.height as u64 != img.height as u64 * first.width as u64 {
            notes.push("у картинки другие пропорции — изображение растянуто".into());
        }
    }
    if info.format == PixelFormat::Bc6hU {
        notes.push("формат BC6H хранит яркость выше белого, а обычная картинка — нет: самые яркие места станут просто белыми".into());
    }
    let mut level = resize(img, first.width, first.height);
    let min_alpha = |i: &RgbaImage| i.pixels.iter().skip(3).step_by(4).copied().min().unwrap_or(255);
    let was = min_alpha(&picture::decode_surface(original, &info, &first).map_err(|e| e.to_string())?);
    let now = min_alpha(&level);
    // BC1 прозрачен только «да/нет», и нужно это лишь там, где так было в оригинале.
    let punch = info.format == PixelFormat::Bc1 && was < 128;
    if info.format == PixelFormat::Bc1 && was == 255 && now < 128 {
        notes.push("в оригинале нет прозрачности (BC1) — прозрачность картинки отброшена".into());
    } else if was < 255 && now == 255 {
        // В альфа-канале часто лежит не прозрачность, а блеск или маска: потерять его легко.
        notes.push("в оригинале есть альфа-канал (прозрачность, блеск или маска), а в картинке его нет — он станет сплошным".into());
    }
    let mut data = original.to_vec();
    for s in &surfaces {
        while level.width > s.width.max(1) || level.height > s.height.max(1) {
            level = level.half();
        }
        if (level.width, level.height) != (s.width, s.height) {
            level = resize(&level, s.width, s.height);
        }
        let bytes = encode_surface(info.format, &level, punch)?;
        let place = data.get_mut(s.offset..s.offset + s.len).filter(|p| p.len() == bytes.len());
        place.ok_or_else(|| format!("мип {}: {} байт вместо {}", s.mip, bytes.len(), s.len))?.copy_from_slice(&bytes);
    }
    Ok(Imported { data, notes })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdata::dds;

    fn psnr(a: &RgbaImage, b: &RgbaImage, channels: usize) -> f64 {
        let (mut e, mut n) = (0f64, 0f64);
        for (x, y) in a.pixels.chunks_exact(4).zip(b.pixels.chunks_exact(4)) {
            for c in 0..channels {
                e += (x[c] as f64 - y[c] as f64).powi(2);
                n += 1.0;
            }
        }
        if e == 0.0 { 99.0 } else { 10.0 * (255.0 * 255.0 / (e / n)).log10() }
    }

    fn gradient(w: u32, h: u32) -> RgbaImage {
        let mut img = RgbaImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                img.pixels[i..i + 4].copy_from_slice(&[(x * 255 / w) as u8, (y * 255 / h) as u8, 90, ((x + y) * 255 / (w + h)) as u8]);
            }
        }
        img
    }

    #[test]
    fn every_bc_format_keeps_shape_and_picture() {
        use PixelFormat::*;
        // (номер DXGI, формат, байт в блоке, каналов сравнивать, порог дБ); размер не кратен четырём.
        for (dxgi, format, block, channels, min) in [(71u32, Bc1, 8u32, 3, 35.0), (74, Bc2, 16, 4, 28.0), (77, Bc3, 16, 4, 35.0), (80, Bc4, 8, 1, 40.0), (83, Bc5, 16, 2, 40.0), (95, Bc6hU, 16, 3, 35.0), (98, Bc7, 16, 4, 35.0)] {
            let orig = dds(dxgi, 70, 50, block, 1);
            let mut src = gradient(70, 50);
            // У форматов без альфы её и не должно быть; у остальных пустой оригинал прозрачен.
            if channels < 4 {
                src.pixels.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
            }
            let r = import(&orig, &src).unwrap();
            assert_eq!(r.data.len(), orig.len(), "{format:?}");
            assert_eq!(r.data[..148], orig[..148], "{format:?}: заголовок");
            assert_eq!(r.notes.len(), (format == Bc6hU) as usize, "{:?}", r.notes);
            let (a, b) = (texture::parse(&orig).unwrap(), texture::parse(&r.data).unwrap());
            assert_eq!((b.format, b.width, b.height, b.mips), (format, 70, 50, 7));
            assert_eq!(a.surfaces.len(), b.surfaces.len());
            let mut level = src;
            for s in &b.surfaces {
                level = if s.mip == 0 { level } else { level.half() };
                let got = picture::decode_surface(&r.data, &b, s).unwrap();
                let db = psnr(&got, &level, channels);
                // У мелких мипов весь градиент попадает в один блок 4×4, и точным он быть не может:
                // там проверяется средний цвет — что картинка своя и на своём месте.
                if s.mip < 3 {
                    assert!(db > min - 4.0 * s.mip as f64, "{format:?} мип {}: {db:.1} дБ", s.mip);
                }
                for c in 0..channels {
                    let mean = |i: &RgbaImage| i.pixels.iter().skip(c).step_by(4).map(|&v| v as f64).sum::<f64>() / (i.width * i.height) as f64;
                    assert!((mean(&got) - mean(&level)).abs() < 16.0, "{format:?} мип {} канал {c}: {} и {}", s.mip, mean(&got), mean(&level));
                }
            }
        }
    }

    #[test]
    fn bc1_transparency_only_where_it_was() {
        let mut hole = gradient(64, 64);
        hole.pixels.chunks_exact_mut(4).enumerate().for_each(|(i, p)| p[3] = if i % 64 < 26 { 0 } else { 255 });
        // У оригинала из нулей: цвета равны, номера 0 — прозрачности нет.
        let solid = dds(71, 64, 64, 8, 1);
        let r = import(&solid, &hole).unwrap();
        assert_eq!(r.notes.len(), 1);
        let info = texture::parse(&r.data).unwrap();
        let got = picture::decode_surface(&r.data, &info, &info.surfaces[0]).unwrap();
        assert!(got.pixels.iter().skip(3).step_by(4).all(|&a| a == 255));
        // Оригинал с прозрачными пикселями: она сохраняется ровно там же.
        let mut clear = solid.clone();
        clear[148..156].copy_from_slice(&[0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF]);
        let r = import(&clear, &hole).unwrap();
        assert!(r.notes.is_empty());
        let got = picture::decode_surface(&r.data, &info, &info.surfaces[0]).unwrap();
        for (a, b) in got.pixels.chunks_exact(4).zip(hole.pixels.chunks_exact(4)) {
            assert_eq!(a[3], b[3]);
            assert!(b[3] == 0 || (0..3).all(|c| a[c].abs_diff(b[c]) < 24), "{a:?} {b:?}");
        }
    }

    #[test]
    fn solid_blocks_keep_their_colour() {
        use PixelFormat::*;
        // Одноцветные области — самый частый случай; точность зависит от формата.
        for (dxgi, format, block, tolerance) in [(71u32, Bc1, 8u32, 5), (74, Bc2, 16, 5), (77, Bc3, 16, 5), (95, Bc6hU, 16, 1), (98, Bc7, 16, 1)] {
            for c in [[0u8, 0, 0], [255, 255, 255], [116, 110, 90], [10, 200, 30], [1, 2, 3], [254, 3, 77]] {
                let mut img = RgbaImage::new(4, 4);
                img.pixels.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&[c[0], c[1], c[2], 255]));
                let data = encode_surface(format, &img, false).unwrap();
                let info = texture::parse(&dds(dxgi, 4, 4, block, 1)).unwrap();
                let s = texture::Surface { face: 0, mip: 0, width: 4, height: 4, offset: 0, len: data.len() };
                let got = picture::decode_surface(&data, &info, &s).unwrap();
                for p in got.pixels.chunks_exact(4) {
                    assert!((0..3).all(|i| p[i].abs_diff(c[i]) <= tolerance) && p[3] == 255, "{format:?}: {c:?} → {p:?}");
                }
            }
        }
    }

    #[test]
    fn random_bc6h_blocks_do_not_crash() {
        let mut seed = 1u32;
        let mut data: Vec<u8> = Vec::new();
        for _ in 0..64 * 16 * 16 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            data.push((seed >> 24) as u8);
        }
        let mut info = texture::parse(&dds(95, 128, 128, 16, 1)).unwrap();
        let s = texture::Surface { face: 0, mip: 0, width: 128, height: 128, offset: 0, len: data.len() };
        for f in [PixelFormat::Bc6hU, PixelFormat::Bc6hS] {
            info.format = f;
            assert!(picture::decode_surface(&data, &info, &s).is_ok());
        }
    }

    #[test]
    fn plain_formats_are_exact() {
        let img = gradient(5, 3);
        for (format, channels) in [
            (PixelFormat::Masked { bpp: 32, r: 0xFF0000, g: 0xFF00, b: 0xFF, a: 0xFF000000 }, 4),
            (PixelFormat::Masked { bpp: 24, r: 0xFF, g: 0xFF00, b: 0xFF0000, a: 0 }, 3),
            (PixelFormat::Channels8 { order: *b"bgra", count: 4 }, 4),
        ] {
            let data = encode_surface(format, &img, false).unwrap();
            let s = texture::Surface { face: 0, mip: 0, width: 5, height: 3, offset: 0, len: data.len() };
            let mut info = texture::parse(&dds(71, 5, 3, 8, 1)).unwrap();
            info.format = format;
            let got = picture::decode_surface(&data, &info, &s).unwrap();
            assert_eq!(psnr(&got, &img, channels), 99.0, "{format:?}");
        }
    }

    #[test]
    fn refuses_what_it_cannot_do() {
        let img = gradient(8, 8);
        assert!(import(&dds(71, 16, 16, 8, 6), &img).err().unwrap().contains("граней"));
        assert!(import(&dds(96, 16, 16, 16, 1), &img).err().unwrap().contains("не умеет"));
        assert!(import(b"DDS ", &img).is_err());
        let r = import(&dds(71, 16, 32, 8, 1), &img).unwrap();
        assert!(r.notes[0].contains("8×8") && r.notes[1].contains("растянуто"));
    }
}
