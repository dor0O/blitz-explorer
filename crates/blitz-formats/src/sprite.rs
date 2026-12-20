//! Описание спрайта/атласа DAVA (.txt рядом с картинкой в Data/Gfx).
//!
//! Проверено на реальных файлах 11.22:
//! ```text
//! 1                         — число текстур
//! texture0.packed.webp      — имена текстур (относительно папки .txt)
//! 102 102                   — размер спрайта
//! 32                        — число кадров
//! 160 0 102 102 0 0 0 frame0  — x y w h смещение_x смещение_y индекс_текстуры имя
//! ```

use crate::util::{FormatError, Result};

#[derive(Debug, Clone)]
pub struct Frame {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub off_x: f32,
    pub off_y: f32,
    pub texture: usize,
    pub name: String,
}

#[derive(Debug, Clone)]
pub struct SpriteSheet {
    pub textures: Vec<String>,
    pub width: f32,
    pub height: f32,
    pub frames: Vec<Frame>,
    pub warnings: Vec<String>,
}

fn is_texture_name(s: &str) -> bool {
    let l = s.to_ascii_lowercase();
    [".webp", ".png", ".tex", ".dds", ".pvr", ".jpg", ".tga"].iter().any(|e| l.ends_with(e)) || l.contains(".packed")
}

/// Быстрая проверка: похож ли текст на описание спрайта.
pub fn looks_like_sprite(text: &str) -> bool {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(n) = lines.next().and_then(|l| l.parse::<usize>().ok()) else { return false };
    if n == 0 || n > 64 {
        return false;
    }
    match lines.next() {
        Some(name) => is_texture_name(name),
        None => false,
    }
}

pub fn parse(text: &str) -> Result<SpriteSheet> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    let bad = |m: &str| FormatError::invalid(format!("описание спрайта: {m}"));
    let tex_count: usize = lines.next().and_then(|l| l.parse().ok()).ok_or_else(|| bad("нет числа текстур"))?;
    if tex_count > 1024 {
        return Err(bad("слишком много текстур"));
    }
    let mut textures = Vec::with_capacity(tex_count);
    for _ in 0..tex_count {
        textures.push(lines.next().ok_or_else(|| bad("не хватает имён текстур"))?.to_string());
    }
    let size = lines.next().ok_or_else(|| bad("нет размера"))?;
    let mut it = size.split_whitespace().map(|t| t.parse::<f32>());
    let width = it.next().and_then(|v| v.ok()).ok_or_else(|| bad("неверная ширина"))?;
    let height = it.next().and_then(|v| v.ok()).ok_or_else(|| bad("неверная высота"))?;
    let frame_count: usize = lines.next().and_then(|l| l.parse().ok()).ok_or_else(|| bad("нет числа кадров"))?;
    let mut frames = Vec::with_capacity(frame_count.min(100_000));
    let mut warnings = Vec::new();
    for i in 0..frame_count {
        let Some(line) = lines.next() else {
            warnings.push(format!("ожидалось кадров: {frame_count}, найдено: {i}"));
            break;
        };
        let t: Vec<&str> = line.split_whitespace().collect();
        if t.len() < 4 {
            warnings.push(format!("кадр {i}: мало полей: «{line}»"));
            continue;
        }
        let num = |k: usize| t.get(k).and_then(|v| v.parse::<f32>().ok());
        let texture = t.get(6).and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
        if texture >= textures.len().max(1) {
            warnings.push(format!("кадр {i}: индекс текстуры {texture} вне списка"));
        }
        frames.push(Frame {
            x: num(0).unwrap_or(0.0) as i32,
            y: num(1).unwrap_or(0.0) as i32,
            w: num(2).unwrap_or(0.0) as i32,
            h: num(3).unwrap_or(0.0) as i32,
            off_x: num(4).unwrap_or(0.0),
            off_y: num(5).unwrap_or(0.0),
            texture,
            name: if t.len() > 7 { t[7..].join(" ") } else { format!("frame{i}") },
        });
    }
    if lines.next().is_some() {
        warnings.push("после кадров есть лишние строки".into());
    }
    Ok(SpriteSheet { textures, width, height, frames, warnings })
}

#[cfg(test)]
mod tests {
    #[test]
    fn parse_sample() {
        let s = super::parse("1\r\nribbons_sheet.packed.webp\r\n400 38\r\n1\r\n0 76 400 38 -45 16 0 frame0\r\n").unwrap();
        assert_eq!(s.textures, vec!["ribbons_sheet.packed.webp"]);
        assert_eq!(s.frames.len(), 1);
        assert_eq!((s.frames[0].x, s.frames[0].y, s.frames[0].w, s.frames[0].h), (0, 76, 400, 38));
        assert_eq!(s.frames[0].off_x, -45.0);
        assert!(s.warnings.is_empty());
        assert!(super::looks_like_sprite("1\ntexture0.packed.webp\n102 102\n0\n"));
        assert!(!super::looks_like_sprite("version: 1\n"));
    }
}
