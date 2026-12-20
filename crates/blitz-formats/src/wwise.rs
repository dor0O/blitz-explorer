//! Звук Wwise: банки .bnk (BKHD/DIDX/DATA), пакеты .pck (AKPK) и сами .wem.
//!
//! Проверено на Data/WwiseSound 11.22: BKHD версии 0x87, встроенные WEM — RIFF
//! с кодеком 0xFFFF (Wwise Vorbis). В AKPK есть таблица внешних файлов
//! (размер заголовка = 20 + размеры всех таблиц), смещение файла = start_block × block_size.

use crate::util::{FormatError, Reader, Result};

/// Вложенный звук или банк.
#[derive(Debug, Clone)]
pub struct Entry {
    pub id: u64,
    pub offset: usize,
    pub size: usize,
    /// «wem» или «bnk».
    pub kind: &'static str,
    pub language: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Section {
    pub tag: String,
    pub offset: usize,
    pub size: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Bank {
    pub version: u32,
    pub bank_id: u32,
    pub sections: Vec<Section>,
    pub wems: Vec<Entry>,
    /// Имена банков из STID (если есть).
    pub names: Vec<(u32, String)>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Package {
    pub version: u32,
    pub languages: Vec<(u32, String)>,
    pub entries: Vec<Entry>,
    pub warnings: Vec<String>,
}

pub fn is_bnk(data: &[u8]) -> bool {
    data.starts_with(b"BKHD")
}

pub fn is_pck(data: &[u8]) -> bool {
    data.starts_with(b"AKPK")
}

pub fn is_wem(data: &[u8]) -> bool {
    data.len() >= 12 && (data.starts_with(b"RIFF") || data.starts_with(b"RIFX")) && &data[8..12] == b"WAVE"
}

pub fn parse_bnk(data: &[u8]) -> Result<Bank> {
    if !is_bnk(data) {
        return Err(FormatError::invalid("нет сигнатуры BKHD"));
    }
    let mut bank = Bank::default();
    let mut r = Reader::new(data);
    let mut didx: Vec<(u32, u32, u32)> = Vec::new();
    let mut data_off = None;
    while r.remaining() >= 8 {
        let tag = r.fourcc()?;
        let size = r.u32()? as usize;
        let start = r.pos;
        let tag_s = String::from_utf8_lossy(&tag).to_string();
        if size > r.remaining() {
            bank.warnings.push(format!("секция {tag_s} обрезана: {size} байт, осталось {}", r.remaining()));
            bank.sections.push(Section { tag: tag_s, offset: start, size: r.remaining() });
            break;
        }
        bank.sections.push(Section { tag: tag_s.clone(), offset: start, size });
        match &tag {
            b"BKHD" => {
                let mut s = Reader::new(&data[start..start + size]);
                bank.version = s.u32().unwrap_or(0);
                bank.bank_id = s.u32().unwrap_or(0);
            }
            b"DIDX" => {
                let mut s = Reader::new(&data[start..start + size]);
                while s.remaining() >= 12 {
                    didx.push((s.u32()?, s.u32()?, s.u32()?));
                }
            }
            b"DATA" => data_off = Some((start, size)),
            b"STID" => {
                let mut s = Reader::new(&data[start..start + size]);
                let _ty = s.u32().unwrap_or(0);
                let n = s.u32().unwrap_or(0);
                for _ in 0..n.min(10_000) {
                    let (Ok(id), Ok(len)) = (s.u32(), s.u8()) else { break };
                    let Ok(name) = s.string(len as usize) else { break };
                    bank.names.push((id, name));
                }
            }
            _ => {}
        }
        r.seek(start + size)?;
    }
    if !didx.is_empty() {
        match data_off {
            Some((doff, dsize)) => {
                for (id, off, size) in didx {
                    if off as usize + size as usize > dsize {
                        bank.warnings.push(format!("звук {id}: выходит за секцию DATA"));
                        continue;
                    }
                    bank.wems.push(Entry { id: id as u64, offset: doff + off as usize, size: size as usize, kind: "wem", language: None });
                }
            }
            None => bank.warnings.push("есть DIDX, но нет секции DATA".into()),
        }
    }
    Ok(bank)
}

fn read_lang_name(data: &[u8], off: usize) -> String {
    if off + 1 < data.len() && data[off + 1] == 0 {
        // UTF-16LE с нулём в конце.
        let mut u = Vec::new();
        let mut i = off;
        while i + 1 < data.len() {
            let c = u16::from_le_bytes([data[i], data[i + 1]]);
            if c == 0 {
                break;
            }
            u.push(c);
            i += 2;
        }
        String::from_utf16_lossy(&u)
    } else {
        let end = data[off.min(data.len())..].iter().position(|&b| b == 0).map(|p| off + p).unwrap_or(data.len());
        String::from_utf8_lossy(&data[off.min(end)..end]).to_string()
    }
}

pub fn parse_pck(data: &[u8]) -> Result<Package> {
    if !is_pck(data) {
        return Err(FormatError::invalid("нет сигнатуры AKPK"));
    }
    let mut p = Package::default();
    let mut r = Reader::at(data, 4);
    let header_size = r.u32()? as usize;
    p.version = r.u32()?;
    let lang_size = r.u32()? as usize;
    let banks_size = r.u32()? as usize;
    let streams_size = r.u32()? as usize;
    let fixed_without_ext = 16 + lang_size + banks_size + streams_size;
    let ext_size = if fixed_without_ext == header_size {
        0
    } else {
        let e = r.u32()? as usize;
        if 20 + lang_size + banks_size + streams_size + e != header_size {
            p.warnings.push(format!("размер заголовка AKPK {header_size} не сходится с размерами таблиц"));
        }
        e
    };
    // Языки.
    let lang_start = r.pos;
    {
        let mut s = Reader::new(r.bytes(lang_size)?);
        let n = s.u32().unwrap_or(0);
        for _ in 0..n.min(1000) {
            let (Ok(off), Ok(id)) = (s.u32(), s.u32()) else { break };
            p.languages.push((id, read_lang_name(data, lang_start + off as usize)));
        }
    }
    let lang_of = |p: &Package, id: u32| p.languages.iter().find(|l| l.0 == id).map(|l| l.1.clone());
    // Таблицы файлов: банки, потоковые звуки, внешние (с 64-битными id).
    let tables: [(usize, &'static str, bool); 3] = [(banks_size, "bnk", false), (streams_size, "wem", false), (ext_size, "wem", true)];
    for (size, kind, wide) in tables {
        if size == 0 {
            continue;
        }
        let mut s = Reader::new(r.bytes(size)?);
        let n = s.u32().unwrap_or(0) as usize;
        let entry_len = if wide { 24 } else { 20 };
        if n * entry_len + 4 > size {
            p.warnings.push(format!("таблица {kind}: {n} записей не помещается в {size} байт"));
        }
        for _ in 0..n {
            let id = if wide { s.u64() } else { s.u32().map(|v| v as u64) };
            let (Ok(id), Ok(block), Ok(fsize), Ok(start), Ok(lang)) = (id, s.u32(), s.u32(), s.u32(), s.u32()) else { break };
            let offset = start as usize * block.max(1) as usize;
            if offset + fsize as usize > data.len() {
                p.warnings.push(format!("файл {id}: выходит за конец пакета"));
                continue;
            }
            let language = lang_of(&p, lang);
            p.entries.push(Entry { id, offset, size: fsize as usize, kind, language });
        }
    }
    Ok(p)
}

/// Имя звука или банка из SoundbanksInfo.json (лежит рядом с банками).
#[derive(Debug, Clone)]
pub struct SoundName {
    /// Исходное имя, например «Engines/usa/st/m4a1_stop_01.wav» или имя банка.
    pub name: String,
    /// В банке хранится только начало звука (PrefetchSize), целиком он — в пакете .pck.
    pub prefetch: bool,
}

/// Номера звуков и банков → исходные имена (проверено на 11.22: SchemaVersion 12,
/// ключи Id (строкой), ShortName, PrefetchSize в IncludedMemoryFiles).
pub fn soundbank_names(json: &[u8]) -> std::result::Result<std::collections::HashMap<u64, SoundName>, String> {
    use crate::json::Json;
    fn walk(j: &Json, out: &mut std::collections::HashMap<u64, SoundName>) {
        match j {
            Json::Obj(kv) => {
                let id = j.get("Id").and_then(|x| x.str()).and_then(|s| s.parse::<u64>().ok());
                if let (Some(id), Some(short)) = (id, j.get("ShortName").and_then(|x| x.str())) {
                    let prefetch = j.get("PrefetchSize").is_some();
                    let e = out.entry(id).or_insert_with(|| SoundName { name: short.replace('\\', "/"), prefetch: false });
                    e.prefetch |= prefetch;
                }
                for (_, v) in kv {
                    walk(v, out);
                }
            }
            Json::Arr(a) => {
                for v in a {
                    walk(v, out);
                }
            }
            _ => {}
        }
    }
    let j = crate::json::parse(json)?;
    let mut out = std::collections::HashMap::new();
    walk(&j, &mut out);
    Ok(out)
}

/// Сведения о .wem.
#[derive(Debug, Clone, Default)]
pub struct WemInfo {
    pub codec: u16,
    pub channels: u16,
    pub sample_rate: u32,
    pub avg_bytes_per_sec: u32,
    pub block_align: u16,
    pub bits: u16,
    pub samples: Option<u32>,
    pub data_size: usize,
    pub chunks: Vec<String>,
    /// Размер в заголовке RIFF больше самого файла: это «предзагрузка» (PrefetchSize) —
    /// в банке лежит только начало звука, а целиком он хранится в пакете .pck.
    pub truncated: bool,
}

impl WemInfo {
    pub fn codec_name(&self) -> &'static str {
        match self.codec {
            0x0001 => "PCM",
            0xFFFE => "PCM (extensible)",
            0x0002 => "ADPCM",
            0x0011 => "IMA ADPCM",
            0x0165 | 0x0166 => "XMA2",
            0x3039 | 0x3040 | 0x3041 => "Opus",
            0x8311 => "PTADPCM",
            0xFFFF => "Wwise Vorbis",
            _ => "неизвестный",
        }
    }

    pub fn duration(&self) -> Option<f64> {
        let s = self.samples?;
        (self.sample_rate > 0).then(|| s as f64 / self.sample_rate as f64)
    }

    pub fn is_pcm(&self) -> bool {
        matches!(self.codec, 0x0001 | 0xFFFE) && self.bits == 16
    }
}

pub fn parse_wem(data: &[u8]) -> Result<WemInfo> {
    if !is_wem(data) {
        return Err(FormatError::invalid("нет сигнатуры RIFF/WAVE"));
    }
    if data.starts_with(b"RIFX") {
        return Err(FormatError::invalid("RIFX (big-endian) пока не поддерживается"));
    }
    let mut info = WemInfo::default();
    let riff_size = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
    info.truncated = riff_size.saturating_add(8) > data.len();
    let mut r = Reader::at(data, 12);
    let mut fmt_off = None;
    let mut fmt_size = 0;
    let mut vorb_off = None;
    while r.remaining() >= 8 {
        let tag = r.fourcc()?;
        let size = r.u32()? as usize;
        let start = r.pos;
        info.chunks.push(format!("{} ({size})", String::from_utf8_lossy(&tag)));
        match &tag {
            b"fmt " => {
                fmt_off = Some(start);
                fmt_size = size;
            }
            b"vorb" => vorb_off = Some(start),
            b"data" => info.data_size = size.min(data.len().saturating_sub(start)),
            _ => {}
        }
        if start + size > data.len() {
            break;
        }
        r.seek(start + size + (size & 1).min(data.len() - start - size))?;
    }
    let fo = fmt_off.ok_or_else(|| FormatError::invalid("нет чанка fmt"))?;
    let mut f = Reader::at(data, fo);
    info.codec = f.u16()?;
    info.channels = f.u16()?;
    info.sample_rate = f.u32()?;
    info.avg_bytes_per_sec = f.u32()?;
    info.block_align = f.u16()?;
    info.bits = f.u16()?;
    if info.codec == 0xFFFF {
        let vo = vorb_off.or(if fmt_size >= 0x42 { Some(fo + 0x18) } else { None });
        if let Some(vo) = vo {
            info.samples = Reader::at(data, vo).u32().ok();
        }
    } else if info.block_align > 0 && info.data_size > 0 {
        info.samples = Some((info.data_size / info.block_align as usize) as u32);
    }
    Ok(info)
}

/// Перевести Wwise Vorbis в обычный Ogg Vorbis.
pub fn wem_to_ogg(wem: &[u8]) -> Result<Vec<u8>> {
    let mut last_err = String::new();
    for aotuv in [false, true] {
        let books = if aotuv { ww2ogg::CodebookLibrary::aotuv_codebooks() } else { ww2ogg::CodebookLibrary::default_codebooks() };
        let books = books.map_err(|e| FormatError::invalid(format!("кодбуки: {e}")))?;
        let attempt = (|| -> std::result::Result<Vec<u8>, ww2ogg::WemError> {
            let mut conv = ww2ogg::WwiseRiffVorbis::new(std::io::Cursor::new(wem), books)?;
            let mut out = Vec::new();
            conv.generate_ogg(&mut out)?;
            ww2ogg::validate(&out)?;
            Ok(out)
        })();
        match attempt {
            Ok(v) => return Ok(v),
            Err(e) => last_err = e.to_string(),
        }
    }
    Err(FormatError::invalid(format!("не удалось перевести в Ogg: {last_err}")))
}

/// Декодированный звук (16 бит, каналы чередуются).
pub struct Pcm {
    pub channels: u16,
    pub sample_rate: u32,
    pub samples: Vec<i16>,
}

impl Pcm {
    pub fn duration(&self) -> f64 {
        self.samples.len() as f64 / self.channels.max(1) as f64 / self.sample_rate.max(1) as f64
    }

    pub fn to_wav(&self) -> Vec<u8> {
        let data_len = self.samples.len() * 2;
        let mut w = Vec::with_capacity(44 + data_len);
        let block = self.channels as u32 * 2;
        w.extend_from_slice(b"RIFF");
        w.extend_from_slice(&(36 + data_len as u32).to_le_bytes());
        w.extend_from_slice(b"WAVEfmt ");
        w.extend_from_slice(&16u32.to_le_bytes());
        w.extend_from_slice(&1u16.to_le_bytes());
        w.extend_from_slice(&self.channels.to_le_bytes());
        w.extend_from_slice(&self.sample_rate.to_le_bytes());
        w.extend_from_slice(&(self.sample_rate * block).to_le_bytes());
        w.extend_from_slice(&(block as u16).to_le_bytes());
        w.extend_from_slice(&16u16.to_le_bytes());
        w.extend_from_slice(b"data");
        w.extend_from_slice(&(data_len as u32).to_le_bytes());
        for s in &self.samples {
            w.extend_from_slice(&s.to_le_bytes());
        }
        w
    }
}

pub fn decode_ogg(ogg: &[u8]) -> Result<Pcm> {
    let mut rd = lewton::inside_ogg::OggStreamReader::new(std::io::Cursor::new(ogg)).map_err(|e| FormatError::invalid(format!("Ogg: {e}")))?;
    let channels = rd.ident_hdr.audio_channels as u16;
    let sample_rate = rd.ident_hdr.audio_sample_rate;
    let mut samples = Vec::new();
    loop {
        match rd.read_dec_packet_itl() {
            Ok(Some(p)) => samples.extend_from_slice(&p),
            Ok(None) => break,
            Err(e) => {
                if samples.is_empty() {
                    return Err(FormatError::invalid(format!("Vorbis: {e}")));
                }
                break;
            }
        }
    }
    Ok(Pcm { channels, sample_rate, samples })
}

/// Декодировать .wem в PCM (Wwise Vorbis через Ogg или обычный PCM).
pub fn decode_wem(wem: &[u8]) -> Result<Pcm> {
    let info = parse_wem(wem)?;
    if info.codec == 0xFFFF {
        return decode_ogg(&wem_to_ogg(wem)?);
    }
    if info.is_pcm() {
        // Найти чанк data.
        let mut r = Reader::at(wem, 12);
        while r.remaining() >= 8 {
            let tag = r.fourcc()?;
            let size = r.u32()? as usize;
            if &tag == b"data" {
                let d = &wem[r.pos..(r.pos + size).min(wem.len())];
                let samples = d.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
                return Ok(Pcm { channels: info.channels, sample_rate: info.sample_rate, samples });
            }
            let next = r.pos + size + (size & 1);
            if next > wem.len() {
                break;
            }
            r.seek(next)?;
        }
        return Err(FormatError::invalid("нет чанка data"));
    }
    Err(FormatError::invalid(format!("кодек {} (0x{:04X}) не поддерживается для прослушивания", info.codec_name(), info.codec)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_prefetch_from_soundbanks_info() {
        let j = br#"{"SoundBanksInfo": {
            "StreamedFiles": [{"Id": "10", "Language": "SFX", "ShortName": "Amb\\b.wav", "Path": "SFX\\b.wem"}],
            "SoundBanks": [{"Id": "7", "ShortName": "bank", "Path": "bank.bnk",
                "IncludedMemoryFiles": [{"Id": "10", "ShortName": "Amb\\b.wav", "PrefetchSize": "100"},
                                        {"Id": "11", "ShortName": "c.wav"}]}]}}"#;
        let n = soundbank_names(j).unwrap();
        assert_eq!(n[&10].name, "Amb/b.wav");
        assert!(n[&10].prefetch);
        assert!(!n[&11].prefetch);
        assert_eq!(n[&7].name, "bank");
        assert!(soundbank_names(b"{\"a\": [1,}").is_err());
    }

    #[test]
    fn pcm_wem_roundtrip_and_truncation_flag() {
        let pcm = Pcm { channels: 2, sample_rate: 8000, samples: (0..400).map(|i| (i * 37 % 2000) as i16 - 1000).collect() };
        let wav = pcm.to_wav();
        let info = parse_wem(&wav).unwrap();
        assert_eq!((info.codec_name(), info.channels, info.sample_rate), ("PCM", 2, 8000));
        assert!(!info.truncated);
        assert_eq!(info.duration(), Some(200.0 / 8000.0));
        let back = decode_wem(&wav).unwrap();
        assert_eq!(back.samples, pcm.samples);
        // Обрезанный файл (как «предзагрузка» в банке) распознаётся.
        assert!(parse_wem(&wav[..wav.len() - 100]).unwrap().truncated);
        assert!(parse_wem(b"RIFF\x04\0\0\0WAVE").is_err());
    }
}