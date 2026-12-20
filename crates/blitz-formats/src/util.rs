//! Общие вспомогательные типы: курсор чтения little-endian и ошибки разбора.

use std::fmt::Write as _;

/// Ошибка разбора двоичного формата.
#[derive(Debug, Clone, thiserror::Error)]
pub enum FormatError {
    #[error("неожиданный конец данных: нужно {need} байт по смещению 0x{at:X}, осталось {left}")]
    Eof { at: usize, need: usize, left: usize },
    #[error("{0}")]
    Invalid(String),
}

impl FormatError {
    pub fn invalid(msg: impl Into<String>) -> Self {
        FormatError::Invalid(msg.into())
    }
}

pub type Result<T> = std::result::Result<T, FormatError>;

/// Курсор чтения little-endian поверх среза байт.
#[derive(Clone)]
pub struct Reader<'a> {
    pub data: &'a [u8],
    pub pos: usize,
}

macro_rules! read_le {
    ($name:ident, $t:ty, $n:expr) => {
        pub fn $name(&mut self) -> Result<$t> {
            let b = self.bytes($n)?;
            Ok(<$t>::from_le_bytes(b.try_into().unwrap()))
        }
    };
}

impl<'a> Reader<'a> {
    pub fn new(data: &'a [u8]) -> Self {
        Reader { data, pos: 0 }
    }

    pub fn at(data: &'a [u8], pos: usize) -> Self {
        Reader { data, pos }
    }

    pub fn len(&self) -> usize {
        self.data.len()
    }

    pub fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    pub fn eof(&self) -> bool {
        self.pos >= self.data.len()
    }

    pub fn rest(&self) -> &'a [u8] {
        &self.data[self.pos.min(self.data.len())..]
    }

    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        if self.remaining() < n {
            return Err(FormatError::Eof { at: self.pos, need: n, left: self.remaining() });
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    pub fn peek(&self, n: usize) -> Option<&'a [u8]> {
        if self.remaining() < n {
            None
        } else {
            Some(&self.data[self.pos..self.pos + n])
        }
    }

    pub fn skip(&mut self, n: usize) -> Result<()> {
        self.bytes(n).map(|_| ())
    }

    pub fn seek(&mut self, pos: usize) -> Result<()> {
        if pos > self.data.len() {
            return Err(FormatError::Eof { at: pos, need: 0, left: 0 });
        }
        self.pos = pos;
        Ok(())
    }

    pub fn u8(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    pub fn i8(&mut self) -> Result<i8> {
        Ok(self.bytes(1)?[0] as i8)
    }

    read_le!(u16, u16, 2);
    read_le!(i16, i16, 2);
    read_le!(u32, u32, 4);
    read_le!(i32, i32, 4);
    read_le!(u64, u64, 8);
    read_le!(i64, i64, 8);
    read_le!(f32, f32, 4);
    read_le!(f64, f64, 8);

    pub fn u32_be(&mut self) -> Result<u32> {
        let b = self.bytes(4)?;
        Ok(u32::from_be_bytes(b.try_into().unwrap()))
    }

    pub fn f32s<const N: usize>(&mut self) -> Result<[f32; N]> {
        let mut out = [0f32; N];
        for v in out.iter_mut() {
            *v = self.f32()?;
        }
        Ok(out)
    }

    /// Строка фиксированной длины (UTF-8 с заменой битых символов).
    pub fn string(&mut self, n: usize) -> Result<String> {
        let b = self.bytes(n)?;
        Ok(String::from_utf8_lossy(b).into_owned())
    }

    pub fn fourcc(&mut self) -> Result<[u8; 4]> {
        Ok(self.bytes(4)?.try_into().unwrap())
    }
}

/// Классический hex-дамп: смещение, 16 байт, ASCII.
pub fn hexdump(data: &[u8], base_offset: usize, max_bytes: usize) -> String {
    let mut out = String::new();
    let n = data.len().min(max_bytes);
    for (row, chunk) in data[..n].chunks(16).enumerate() {
        let off = base_offset + row * 16;
        let _ = write!(out, "{off:08X}  ");
        for i in 0..16 {
            if i < chunk.len() {
                let _ = write!(out, "{:02X} ", chunk[i]);
            } else {
                out.push_str("   ");
            }
            if i == 7 {
                out.push(' ');
            }
        }
        out.push(' ');
        for &b in chunk {
            out.push(if (0x20..0x7F).contains(&b) { b as char } else { '.' });
        }
        out.push('\n');
    }
    if data.len() > n {
        let _ = writeln!(out, "... ещё {} байт", data.len() - n);
    }
    out
}

/// Удобное отображение размера.
pub fn human_size(n: u64) -> String {
    const K: f64 = 1024.0;
    let f = n as f64;
    if f < K {
        format!("{n} Б")
    } else if f < K * K {
        format!("{:.1} КБ", f / K)
    } else if f < K * K * K {
        format!("{:.1} МБ", f / K / K)
    } else {
        format!("{:.2} ГБ", f / K / K / K)
    }
}

/// Похоже ли содержимое на текст (UTF-8/UTF-16 с BOM, без управляющих символов).
pub fn looks_like_text(data: &[u8]) -> bool {
    if data.starts_with(&[0xEF, 0xBB, 0xBF]) || data.starts_with(&[0xFF, 0xFE]) || data.starts_with(&[0xFE, 0xFF]) {
        return true;
    }
    let sample = &data[..data.len().min(8192)];
    if sample.is_empty() {
        return true;
    }
    let mut bad = 0usize;
    for &b in sample {
        if b == 0 {
            return false;
        }
        if b < 0x09 || (b > 0x0D && b < 0x20 && b != 0x1B) {
            bad += 1;
        }
    }
    bad * 100 < sample.len() && std::str::from_utf8(sample).map(|_| true).unwrap_or_else(|e| {
        // Допускаем обрезанный в конце выборки многобайтовый символ.
        e.valid_up_to() + 4 >= sample.len()
    })
}

/// Декодирование текста: UTF-8 (с BOM или без) или UTF-16 по BOM.
pub fn decode_text(data: &[u8]) -> String {
    if let Some(rest) = data.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if let Some(rest) = data.strip_prefix(&[0xFF, 0xFE]) {
        let u: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&u);
    }
    if let Some(rest) = data.strip_prefix(&[0xFE, 0xFF]) {
        let u: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
        return String::from_utf16_lossy(&u);
    }
    String::from_utf8_lossy(data).into_owned()
}
