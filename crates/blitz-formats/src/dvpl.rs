//! DVPL: данные + 20-байтный футер в конце файла (little-endian):
//! u32 размер распакованного, u32 размер сжатого блока, u32 CRC32 сжатого блока,
//! u32 тип сжатия, 4 байта "DVPL".
//! Тип: 0 — без сжатия, 1 — LZ4, 2 — LZ4HC (оба — LZ4 block), 3 — deflate.

use std::io::Read;

pub const FOOTER_LEN: usize = 20;
pub const MAGIC: &[u8; 4] = b"DVPL";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    None,
    Lz4,
    Lz4Hc,
    Deflate,
    Unknown(u32),
}

impl Compression {
    pub fn from_u32(v: u32) -> Self {
        match v {
            0 => Compression::None,
            1 => Compression::Lz4,
            2 => Compression::Lz4Hc,
            3 => Compression::Deflate,
            x => Compression::Unknown(x),
        }
    }

    pub fn as_u32(self) -> u32 {
        match self {
            Compression::None => 0,
            Compression::Lz4 => 1,
            Compression::Lz4Hc => 2,
            Compression::Deflate => 3,
            Compression::Unknown(x) => x,
        }
    }

    pub fn name(self) -> String {
        match self {
            Compression::None => "0 — без сжатия".into(),
            Compression::Lz4 => "1 — LZ4".into(),
            Compression::Lz4Hc => "2 — LZ4HC".into(),
            Compression::Deflate => "3 — deflate".into(),
            Compression::Unknown(4) => "4 — LZ4 по блокам (неофициальный, из модов)".into(),
            Compression::Unknown(x) => format!("{x} — неизвестный"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Footer {
    pub original_size: u32,
    pub compressed_size: u32,
    pub crc32: u32,
    pub compression: Compression,
}

impl Footer {
    pub fn to_bytes(&self) -> [u8; FOOTER_LEN] {
        let mut b = [0u8; FOOTER_LEN];
        b[0..4].copy_from_slice(&self.original_size.to_le_bytes());
        b[4..8].copy_from_slice(&self.compressed_size.to_le_bytes());
        b[8..12].copy_from_slice(&self.crc32.to_le_bytes());
        b[12..16].copy_from_slice(&self.compression.as_u32().to_le_bytes());
        b[16..20].copy_from_slice(MAGIC);
        b
    }
}

/// Сведения о распаковке: что записано в футере и что получилось на деле.
#[derive(Debug, Clone)]
pub struct DvplInfo {
    pub footer: Footer,
    /// Размер файла .dvpl целиком.
    pub file_size: u64,
    /// Фактический размер блока данных перед футером.
    pub body_size: u64,
    /// CRC32 фактического блока данных.
    pub actual_crc32: u32,
    /// Фактический размер после распаковки.
    pub unpacked_size: u64,
    pub warnings: Vec<String>,
}

impl DvplInfo {
    pub fn crc_ok(&self) -> bool {
        self.actual_crc32 == self.footer.crc32
    }
    pub fn sizes_ok(&self) -> bool {
        self.body_size == self.footer.compressed_size as u64 && self.unpacked_size == self.footer.original_size as u64
    }
    /// Содержимое цело: контрольная сумма и размеры сходятся (упаковка может быть и необычной).
    pub fn intact(&self) -> bool {
        self.crc_ok() && self.sizes_ok()
    }
    pub fn all_ok(&self) -> bool {
        self.intact() && self.warnings.is_empty()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DvplError {
    #[error("файл короче футера DVPL ({0} байт)")]
    TooShort(usize),
    #[error("нет сигнатуры \"DVPL\" в конце файла")]
    BadMagic,
    #[error("неизвестный тип сжатия {0}")]
    UnknownCompression(u32),
    #[error("ошибка распаковки {kind}: {msg}")]
    Decompress { kind: &'static str, msg: String },
    #[error("ошибка сжатия: {0}")]
    Compress(String),
}

/// Есть ли у данных футер DVPL.
pub fn has_footer(data: &[u8]) -> bool {
    data.len() >= FOOTER_LEN && &data[data.len() - 4..] == MAGIC
}

pub fn parse_footer(data: &[u8]) -> Result<Footer, DvplError> {
    if data.len() < FOOTER_LEN {
        return Err(DvplError::TooShort(data.len()));
    }
    let f = &data[data.len() - FOOTER_LEN..];
    if &f[16..20] != MAGIC {
        return Err(DvplError::BadMagic);
    }
    let rd = |i: usize| u32::from_le_bytes(f[i..i + 4].try_into().unwrap());
    Ok(Footer {
        original_size: rd(0),
        compressed_size: rd(4),
        crc32: rd(8),
        compression: Compression::from_u32(rd(12)),
    })
}

/// Распаковать .dvpl целиком. Несовпадения размеров и CRC не прерывают
/// распаковку, а попадают в `warnings`.
pub fn decode(data: &[u8]) -> Result<(Vec<u8>, DvplInfo), DvplError> {
    let footer = parse_footer(data)?;
    let body_full = &data[..data.len() - FOOTER_LEN];
    let mut warnings = Vec::new();
    let mut body = body_full;
    if body_full.len() as u64 != footer.compressed_size as u64 {
        warnings.push(format!(
            "размер сжатого блока в футере {} байт, а фактически {} байт",
            footer.compressed_size,
            body_full.len()
        ));
        if (footer.compressed_size as usize) < body_full.len() {
            body = &body_full[..footer.compressed_size as usize];
        }
    }
    let actual_crc32 = crc32fast::hash(body_full);
    if actual_crc32 != footer.crc32 {
        warnings.push(format!(
            "CRC32 не совпадает: в футере {:08X}, фактически {:08X}",
            footer.crc32, actual_crc32
        ));
    }
    let out = match footer.compression {
        Compression::None => body.to_vec(),
        Compression::Lz4 | Compression::Lz4Hc => lz4_decompress(body, footer.original_size as usize, &mut warnings)?,
        Compression::Deflate => inflate(body)?,
        Compression::Unknown(4) => decode_chunked_lz4(body, &mut warnings)?,
        Compression::Unknown(x) => return Err(DvplError::UnknownCompression(x)),
    };
    if out.len() as u64 != footer.original_size as u64 {
        warnings.push(format!(
            "размер после распаковки {} байт, а в футере {} байт",
            out.len(),
            footer.original_size
        ));
    }
    let info = DvplInfo {
        footer,
        file_size: data.len() as u64,
        body_size: body_full.len() as u64,
        actual_crc32,
        unpacked_size: out.len() as u64,
        warnings,
    };
    Ok((out, info))
}

fn lz4_decompress(body: &[u8], expected: usize, warnings: &mut Vec<String>) -> Result<Vec<u8>, DvplError> {
    match lz4_flex::block::decompress(body, expected) {
        Ok(v) => Ok(v),
        Err(first) => {
            // Эталонная liblz4 (ею распаковывает игра) принимает ссылку с нулевым смещением
            // (даёт нули), а lz4_flex такой блок отвергает. Встречается в файлах 11.22.
            if expected > 0 && expected <= i32::MAX as usize {
                if let Ok(v) = lz4::block::decompress(body, Some(expected as i32)) {
                    if v.len() == expected {
                        return Ok(v);
                    }
                }
            }
            // Футер мог соврать о размере: пробуем с запасом.
            let mut cap = expected.max(body.len()).max(1024) * 2;
            for _ in 0..8 {
                if let Ok(v) = lz4_flex::block::decompress(body, cap) {
                    warnings.push(format!("LZ4: размер в футере ({expected}) оказался мал, распаковано {} байт", v.len()));
                    return Ok(v);
                }
                cap *= 4;
            }
            Err(DvplError::Decompress { kind: "LZ4", msg: first.to_string() })
        }
    }
}

/// Блок таблицы «блочного LZ4» (тип 4, найден в файлах сторонних модов):
/// u32 число блоков, затем на блок: u64 смещение данных от начала,
/// u32 хеш, u32 сжатый размер, u32 хеш, u32 исходный размер.
#[derive(Debug, Clone)]
pub struct Chunk {
    pub offset: u64,
    pub hash_a: u32,
    pub packed: u32,
    pub hash_b: u32,
    pub unpacked: u32,
}

pub fn parse_chunk_table(body: &[u8]) -> Option<Vec<Chunk>> {
    if body.len() < 4 {
        return None;
    }
    let n = u32::from_le_bytes(body[..4].try_into().ok()?) as usize;
    if n == 0 || n > 1 << 20 || 4 + n * 24 > body.len() {
        return None;
    }
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let b = &body[4 + i * 24..4 + (i + 1) * 24];
        let rd = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        out.push(Chunk {
            offset: u64::from_le_bytes(b[0..8].try_into().unwrap()),
            hash_a: rd(8),
            packed: rd(12),
            hash_b: rd(16),
            unpacked: rd(20),
        });
    }
    Some(out)
}

fn decode_chunked_lz4(body: &[u8], warnings: &mut Vec<String>) -> Result<Vec<u8>, DvplError> {
    let err = |m: String| DvplError::Decompress { kind: "блочный LZ4", msg: m };
    let chunks = parse_chunk_table(body).ok_or_else(|| err("не удалось прочитать таблицу блоков".into()))?;
    warnings.push(format!(
        "тип сжатия 4 нет в официальном формате DVPL (встречается в файлах модов); распакован как LZ4 по блокам ({} шт.)",
        chunks.len()
    ));
    let mut out = Vec::new();
    for (i, c) in chunks.iter().enumerate() {
        let s = c.offset as usize;
        let e = s.checked_add(c.packed as usize).filter(|&e| e <= body.len()).ok_or_else(|| err(format!("блок {i} выходит за данные")))?;
        let part = &body[s..e];
        if crc32fast::hash(part) != c.hash_a {
            warnings.push(format!("блок {i}: CRC32 сжатых данных не совпадает"));
        }
        let d = if c.packed == c.unpacked {
            part.to_vec()
        } else {
            lz4_flex::block::decompress(part, c.unpacked as usize).map_err(|x| err(format!("блок {i}: {x}")))?
        };
        if d.len() != c.unpacked as usize {
            warnings.push(format!("блок {i}: распаковано {} байт вместо {}", d.len(), c.unpacked));
        }
        if crc32fast::hash(&d) != c.hash_b {
            warnings.push(format!("блок {i}: CRC32 распакованных данных не совпадает"));
        }
        out.extend_from_slice(&d);
    }
    Ok(out)
}

fn inflate(body: &[u8]) -> Result<Vec<u8>, DvplError> {
    let mut out = Vec::new();
    // Сначала «сырой» deflate (RFC 1951), затем zlib-обёртка.
    if flate2::read::DeflateDecoder::new(body).read_to_end(&mut out).is_ok() {
        return Ok(out);
    }
    out.clear();
    flate2::read::ZlibDecoder::new(body)
        .read_to_end(&mut out)
        .map_err(|e| DvplError::Decompress { kind: "deflate", msg: e.to_string() })?;
    Ok(out)
}

/// Упаковать данные в DVPL указанным способом.
pub fn encode(data: &[u8], compression: Compression) -> Result<Vec<u8>, DvplError> {
    encode_with_level(data, compression, crate::lz4hc::DEFAULT_LEVEL)
}

pub fn encode_with_level(data: &[u8], compression: Compression, hc_level: i32) -> Result<Vec<u8>, DvplError> {
    let mut body = match compression {
        Compression::None => data.to_vec(),
        Compression::Lz4 => lz4_flex::block::compress(data),
        Compression::Lz4Hc => crate::lz4hc::compress_hc(data, hc_level).map_err(DvplError::Compress)?,
        Compression::Deflate => {
            use std::io::Write;
            let mut enc = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::best());
            enc.write_all(data).map_err(|e| DvplError::Compress(e.to_string()))?;
            enc.finish().map_err(|e| DvplError::Compress(e.to_string()))?
        }
        Compression::Unknown(x) => return Err(DvplError::UnknownCompression(x)),
    };
    // Как и в движке: если сжатие не дало выигрыша, кладём данные как есть.
    let mut kind = compression;
    if kind != Compression::None && body.len() >= data.len() {
        body = data.to_vec();
        kind = Compression::None;
    }
    let footer = Footer {
        original_size: data.len() as u32,
        compressed_size: body.len() as u32,
        crc32: crc32fast::hash(&body),
        compression: kind,
    };
    body.extend_from_slice(&footer.to_bytes());
    Ok(body)
}

/// Распаковать только начало LZ4-блока (до `limit` байт) — для быстрого
/// определения типа файла без полной распаковки.
pub fn lz4_decompress_prefix(src: &[u8], limit: usize) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(limit.min(1 << 20));
    let mut i = 0usize;
    let read_len = |i: &mut usize, mut n: usize| -> Option<usize> {
        if n == 15 {
            loop {
                let b = *src.get(*i)?;
                *i += 1;
                n += b as usize;
                if b != 255 {
                    break;
                }
            }
        }
        Some(n)
    };
    while i < src.len() && out.len() < limit {
        let token = src[i];
        i += 1;
        let Some(lit) = read_len(&mut i, (token >> 4) as usize) else { break };
        let end = (i + lit).min(src.len());
        out.extend_from_slice(&src[i..end]);
        i = end;
        if i + 2 > src.len() || out.len() >= limit {
            break;
        }
        let off = u16::from_le_bytes([src[i], src[i + 1]]) as usize;
        i += 2;
        let Some(ml) = read_len(&mut i, (token & 15) as usize) else { break };
        let ml = ml + 4;
        if off == 0 {
            // Как в liblz4: нулевое смещение даёт нули.
            out.resize((out.len() + ml).min(limit), 0);
            continue;
        }
        if off > out.len() {
            break;
        }
        let start = out.len() - off;
        for k in 0..ml {
            let b = out[start + k];
            out.push(b);
            if out.len() >= limit {
                break;
            }
        }
    }
    out.truncate(limit);
    out
}

/// Начало распакованных данных .dvpl по первым байтам файла и футеру.
pub fn decode_prefix(head: &[u8], footer: &Footer, limit: usize) -> Vec<u8> {
    match footer.compression {
        Compression::None => head[..head.len().min(limit)].to_vec(),
        Compression::Lz4 | Compression::Lz4Hc => lz4_decompress_prefix(head, limit),
        Compression::Deflate => {
            let mut out = Vec::new();
            let _ = flate2::read::DeflateDecoder::new(head).take(limit as u64).read_to_end(&mut out);
            out
        }
        Compression::Unknown(4) => match parse_chunk_table(head).and_then(|c| c.into_iter().next()) {
            Some(c) if (c.offset as usize) < head.len() => {
                let s = c.offset as usize;
                let e = (s + c.packed as usize).min(head.len());
                lz4_decompress_prefix(&head[s..e], limit)
            }
            _ => Vec::new(),
        },
        Compression::Unknown(_) => Vec::new(),
    }
}

/// Прочитать с диска только начало файла (распакованное) — без чтения всего файла.
pub fn read_prefix(path: &std::path::Path, limit: usize) -> std::io::Result<(Vec<u8>, Option<Footer>)> {
    use std::io::{Seek, SeekFrom};
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    if len >= FOOTER_LEN as u64 {
        let mut foot = [0u8; FOOTER_LEN];
        f.seek(SeekFrom::End(-(FOOTER_LEN as i64)))?;
        f.read_exact(&mut foot)?;
        if &foot[16..20] == MAGIC {
            let footer = parse_footer(&foot).map_err(|e| std::io::Error::other(e.to_string()))?;
            // Для LZ4 на `limit` байт результата нужно не больше ~limit+limit/255+16 байт входа.
            let want = (limit as u64 * 2 + 4096).min(len - FOOTER_LEN as u64);
            let mut head = vec![0u8; want as usize];
            f.seek(SeekFrom::Start(0))?;
            f.read_exact(&mut head)?;
            return Ok((decode_prefix(&head, &footer, limit), Some(footer)));
        }
    }
    let want = (limit as u64).min(len);
    let mut head = vec![0u8; want as usize];
    f.seek(SeekFrom::Start(0))?;
    f.read_exact(&mut head)?;
    Ok((head, None))
}

/// Имя без суффикса ".dvpl" (регистр не важен).
pub fn strip_dvpl_suffix(name: &str) -> Option<&str> {
    // Через get: в русском имени пятый байт с конца может прийтись на середину буквы.
    let at = name.len().checked_sub(5).filter(|&at| at > 0)?;
    name.get(at..).filter(|s| s.eq_ignore_ascii_case(".dvpl")).map(|_| &name[..at])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suffix_of_any_name() {
        assert_eq!(strip_dvpl_suffix("UI/a.yaml.DVPL"), Some("UI/a.yaml"));
        assert_eq!(strip_dvpl_suffix("танк.dvpl"), Some("танк"));
        for name in ["пустой.txt", "й", "", ".dvpl", "мод.жы"] {
            assert_eq!(strip_dvpl_suffix(name), None, "{name}");
        }
    }

    #[test]
    fn roundtrip_all_kinds() {
        let mut data = Vec::new();
        for i in 0..50_000u32 {
            data.extend_from_slice(format!("line {} value {}\n", i % 97, i % 13).as_bytes());
        }
        for c in [Compression::None, Compression::Lz4, Compression::Lz4Hc, Compression::Deflate] {
            let packed = encode(&data, c).unwrap();
            let f = parse_footer(&packed).unwrap();
            assert_eq!(f.compression, c);
            let (out, info) = decode(&packed).unwrap();
            assert!(info.all_ok(), "{:?}", info.warnings);
            assert_eq!(out, data);
        }
    }

    #[test]
    fn block_lz4_from_mods_is_whole_but_unusual() {
        let data = "строка мода\n".repeat(300).into_bytes();
        let mut file = crate::testdata::block_dvpl(&data, 1000);
        let (out, info) = decode(&file).unwrap();
        assert_eq!(out, data);
        assert!(info.intact() && !info.all_ok() && info.warnings.len() == 1, "{:?}", info.warnings);
        let at = file.len() - 30;
        file[at] ^= 1;
        assert!(!decode(&file).is_ok_and(|r| r.1.intact()), "порча видна");
    }

    #[test]
    fn zero_offset_match_gives_zeros_like_liblz4() {
        // 4 литерала «ABCD», ссылка со смещением 0 длиной 4, затем 8 литералов до конца блока.
        let mut block = vec![0x40];
        block.extend_from_slice(b"ABCD");
        block.extend_from_slice(&[0, 0]);
        block.push(0x80);
        block.extend_from_slice(b"EFGHIJKL");
        let expected: &[u8] = b"ABCD\0\0\0\0EFGHIJKL";
        let footer = Footer { original_size: 16, compressed_size: block.len() as u32, crc32: crc32fast::hash(&block), compression: Compression::Lz4Hc };
        let mut file = block.clone();
        file.extend_from_slice(&footer.to_bytes());
        let (out, info) = decode(&file).unwrap();
        assert_eq!(out, expected);
        assert!(info.all_ok(), "{:?}", info.warnings);
        assert_eq!(lz4_decompress_prefix(&block, 100), expected);
    }

    #[test]
    fn crc_mismatch_is_warning() {
        let packed = encode(b"hello hello hello hello hello hello", Compression::Lz4Hc).unwrap();
        let mut bad = packed.clone();
        bad[0] ^= 0x55;
        let r = decode(&bad);
        if let Ok((_, info)) = r {
            assert!(!info.crc_ok());
            assert!(!info.warnings.is_empty());
        }
    }
}
