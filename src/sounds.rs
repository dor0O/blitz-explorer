//! Список звуков Wwise (.bnk / .pck / .wem) с исходными именами из SoundbanksInfo.json,
//! полные версии «предзагруженных» звуков из соседнего .pck, декодирование и экспорт.
//! Общее для окна (вкладка «Звук») и консольной команды extract-sounds.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use blitz_formats::dump::Kind;
use blitz_formats::{export, vfs, wwise};

pub type Names = Arc<HashMap<u64, wwise::SoundName>>;

/// SoundbanksInfo.json разбирается один раз за запуск (5 МБ JSON).
static NAMES_CACHE: Mutex<Option<(String, Names)>> = Mutex::new(None);

#[derive(Clone, Debug)]
pub struct Row {
    pub id: u64,
    /// Смещение и размер: в самом файле или (если `full`) в соседнем пакете .pck.
    pub offset: usize,
    pub size: usize,
    /// «wem» или «bnk».
    pub kind: &'static str,
    /// Банк внутри пакета, которому принадлежит звук.
    pub bank: Option<u64>,
    pub language: Option<String>,
    pub name: Option<String>,
    /// В банке только начало звука (PrefetchSize).
    pub prefetch: bool,
    /// Полный звук взят из соседнего пакета .pck.
    pub full: bool,
    pub codec: String,
    pub channels: u16,
    pub rate: u32,
    pub duration: Option<f64>,
}

pub struct Listing {
    pub rows: Vec<Row>,
    pub summary: String,
    /// Файлы SoundbanksInfo.json, из которых взяты имена (первый — главный).
    pub names_from: Vec<String>,
    pub warnings: Vec<String>,
    /// Соседний пакет .pck (для банка): имя и данные — там лежат полные версии
    /// звуков, от которых в банке только начало.
    pub pck: Option<(String, Arc<Vec<u8>>)>,
}

impl Listing {
    /// Байты звука: из самого файла или из соседнего .pck.
    pub fn body<'a>(&'a self, data: &'a [u8], r: &Row) -> Option<&'a [u8]> {
        let src: &[u8] = if r.full { self.pck.as_ref().map(|p| p.1.as_slice())? } else { data };
        src.get(r.offset..r.offset.checked_add(r.size)?)
    }
}

/// Декодированный звук для прослушивания.
pub struct Decoded {
    pub wav: Arc<Vec<u8>>,
    pub duration: f64,
    pub channels: u16,
    pub rate: u32,
    /// Огибающая (минимум, максимум) по столбцам для рисования волны.
    pub env: Vec<(f32, f32)>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fmt {
    Wem,
    Ogg,
    Wav,
}

impl Fmt {
    pub fn label(self) -> &'static str {
        match self {
            Fmt::Wem => "WEM (как в игре)",
            Fmt::Ogg => "OGG (Vorbis)",
            Fmt::Wav => "WAV (PCM)",
        }
    }

    pub fn parse(s: &str) -> Option<Fmt> {
        match s.to_ascii_lowercase().as_str() {
            "wem" => Some(Fmt::Wem),
            "ogg" => Some(Fmt::Ogg),
            "wav" => Some(Fmt::Wav),
            _ => None,
        }
    }
}

pub fn human_time(s: f64) -> String {
    if s >= 60.0 {
        format!("{}:{:04.1}", (s / 60.0) as u32, s % 60.0)
    } else {
        format!("{s:.2} с")
    }
}

fn same_file(a: &Path, b: &Path) -> bool {
    a == b || (std::fs::canonicalize(a).ok().is_some_and(|x| std::fs::canonicalize(b).ok() == Some(x)))
}

/// Добавить пути без повторов.
pub fn push_unique(out: &mut Vec<PathBuf>, more: impl IntoIterator<Item = PathBuf>) {
    for p in more {
        if !out.iter().any(|q| same_file(q, &p)) {
            out.push(p);
        }
    }
}

/// SoundbanksInfo.json рядом с файлом (в его папке или до двух папок выше).
pub fn names_files_near(file: &Path) -> Vec<PathBuf> {
    let mut dir = file.parent();
    for _ in 0..3 {
        let Some(d) = dir else { break };
        for n in ["SoundbanksInfo.json.dvpl", "SoundbanksInfo.json"] {
            let p = d.join(n);
            if p.is_file() {
                return vec![p];
            }
        }
        dir = d.parent();
    }
    Vec::new()
}

/// Копии SoundbanksInfo.json в папках игры: сначала packs (они перекрывают Data), затем Data.
pub fn game_names_files() -> Vec<PathBuf> {
    let (data, packs) = vfs::default_roots();
    let mut out = Vec::new();
    for root in packs.into_iter().chain(data) {
        for n in ["WwiseSound/SoundbanksInfo.json.dvpl", "WwiseSound/SoundbanksInfo.json"] {
            let p = root.join(n);
            if p.is_file() {
                out.push(p);
                break;
            }
        }
    }
    out
}

/// Соседний пакет банка на диске: X.bnk(.dvpl) → X.pck(.dvpl).
pub fn sibling_pck_on_disk(bnk: &Path) -> Option<PathBuf> {
    let s = bnk.to_string_lossy().to_string();
    let lower = s.to_lowercase();
    for (a, b) in [(".bnk.dvpl", ".pck.dvpl"), (".bnk", ".pck"), (".bnk", ".pck.dvpl")] {
        if lower.ends_with(a) {
            let q = PathBuf::from(format!("{}{b}", &s[..s.len() - a.len()]));
            if q.is_file() {
                return Some(q);
            }
        }
    }
    None
}

/// Имена из нескольких SoundbanksInfo.json: номера звуков от версии к версии не меняются,
/// поэтому следующие файлы только дополняют первый.
pub fn load_names(paths: &[PathBuf]) -> Result<Names, String> {
    if paths.is_empty() {
        return Err("файл имён SoundbanksInfo.json не найден".into());
    }
    let key = paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("|");
    if let Some((k, n)) = NAMES_CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        if *k == key {
            return Ok(n.clone());
        }
    }
    let mut all: HashMap<u64, wwise::SoundName> = HashMap::new();
    let mut last_err = None;
    for p in paths {
        let r = vfs::load(p).map_err(|e| e.to_string()).and_then(|l| wwise::soundbank_names(&l.data));
        match r {
            Ok(m) => {
                for (id, n) in m {
                    all.entry(id).or_insert(n);
                }
            }
            Err(e) => last_err = Some(format!("{}: {e}", p.display())),
        }
    }
    if all.is_empty() {
        return Err(last_err.unwrap_or_else(|| "в SoundbanksInfo.json нет имён".into()));
    }
    let names: Names = Arc::new(all);
    *NAMES_CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some((key, names.clone()));
    Ok(names)
}

fn wem_row(data: &[u8], id: u64, offset: usize, size: usize, bank: Option<u64>, language: Option<String>, names: Option<&Names>) -> Row {
    let body = data.get(offset..offset + size).unwrap_or(&[]);
    let info = wwise::parse_wem(body).ok();
    let nm = names.and_then(|n| n.get(&id));
    Row {
        id,
        offset,
        size,
        kind: "wem",
        bank,
        language,
        name: nm.map(|n| n.name.clone()),
        prefetch: info.as_ref().is_some_and(|i| i.truncated),
        full: false,
        codec: info.as_ref().map(|i| i.codec_name().to_string()).unwrap_or_else(|| "?".into()),
        channels: info.as_ref().map(|i| i.channels).unwrap_or(0),
        rate: info.as_ref().map(|i| i.sample_rate).unwrap_or(0),
        duration: info.as_ref().and_then(|i| i.duration()),
    }
}

/// Для звуков, от которых в банке только начало, взять полную версию из пакета.
fn attach_full_versions(rows: &mut [Row], pck_path: &Path, names: Option<&Names>, warnings: &mut Vec<String>) -> Option<(String, Arc<Vec<u8>>)> {
    let need = rows.iter().filter(|r| r.prefetch).count();
    if need == 0 {
        return None;
    }
    let data = match vfs::load(pck_path) {
        Ok(l) => Arc::new(l.data),
        Err(e) => {
            warnings.push(format!("соседний пакет {}: {e}", pck_path.display()));
            return None;
        }
    };
    let pk = match wwise::parse_pck(&data) {
        Ok(p) => p,
        Err(e) => {
            warnings.push(format!("соседний пакет {}: {e}", pck_path.display()));
            return None;
        }
    };
    let by_id: HashMap<u64, &wwise::Entry> = pk.entries.iter().filter(|e| e.kind == "wem").map(|e| (e.id, e)).collect();
    let mut found = 0;
    for r in rows.iter_mut().filter(|r| r.prefetch) {
        if let Some(e) = by_id.get(&r.id) {
            let full = wem_row(&data, e.id, e.offset, e.size, None, e.language.clone(), names);
            r.offset = e.offset;
            r.size = e.size;
            r.full = true;
            r.codec = full.codec;
            r.channels = full.channels;
            r.rate = full.rate;
            r.duration = full.duration;
            if r.name.is_none() {
                r.name = full.name;
            }
            found += 1;
        }
    }
    if found < need {
        warnings.push(format!("в банке только начало у {need} звуков, полная версия в пакете найдена для {found}"));
    }
    let name = pck_path.file_name().map(|s| s.to_string_lossy().trim_end_matches(".dvpl").to_string()).unwrap_or_default();
    Some((name, data))
}

/// Разобрать банк, пакет или отдельный .wem в список звуков.
pub fn build_listing(name: &str, data: &[u8], kind: Kind, names: Option<Names>, names_from: Vec<String>, sibling: Option<PathBuf>) -> Result<Listing, String> {
    let mut rows = Vec::new();
    let mut warnings = Vec::new();
    let summary;
    let nref = names.as_ref();
    let mut pck = None;
    match kind {
        Kind::Bnk => {
            let b = wwise::parse_bnk(data).map_err(|e| e.to_string())?;
            let bank_name = nref.and_then(|n| n.get(&(b.bank_id as u64))).map(|n| format!(" «{}»", n.name)).unwrap_or_default();
            summary = format!(
                "Банк Wwise{bank_name}: версия 0x{:X}, id {}, секции {}",
                b.version,
                b.bank_id,
                b.sections.iter().map(|s| s.tag.clone()).collect::<Vec<_>>().join(" ")
            );
            for e in &b.wems {
                rows.push(wem_row(data, e.id, e.offset, e.size, None, None, nref));
            }
            warnings.extend(b.warnings);
            if let Some(p) = &sibling {
                pck = attach_full_versions(&mut rows, p, nref, &mut warnings);
            } else if rows.iter().any(|r| r.prefetch) {
                warnings.push("в банке только начало некоторых звуков, а соседнего пакета .pck нет".into());
            }
        }
        Kind::Pck => {
            let p = wwise::parse_pck(data).map_err(|e| e.to_string())?;
            let banks = p.entries.iter().filter(|e| e.kind == "bnk").count();
            summary = format!(
                "Пакет Wwise (AKPK) версии {}: банков {banks}, звуков {}, языки: {}",
                p.version,
                p.entries.len() - banks,
                if p.languages.is_empty() { "—".to_string() } else { p.languages.iter().map(|l| l.1.clone()).collect::<Vec<_>>().join(", ") }
            );
            for e in &p.entries {
                if e.kind == "bnk" {
                    let body = &data[e.offset..e.offset + e.size];
                    rows.push(Row {
                        id: e.id,
                        offset: e.offset,
                        size: e.size,
                        kind: "bnk",
                        bank: None,
                        language: e.language.clone(),
                        name: nref.and_then(|n| n.get(&e.id)).map(|n| n.name.clone()),
                        prefetch: false,
                        full: false,
                        codec: "банк".into(),
                        channels: 0,
                        rate: 0,
                        duration: None,
                    });
                    match wwise::parse_bnk(body) {
                        Ok(b) => {
                            for w in &b.wems {
                                rows.push(wem_row(data, w.id, e.offset + w.offset, w.size, Some(e.id), e.language.clone(), nref));
                            }
                        }
                        Err(err) => warnings.push(format!("банк {}: {err}", e.id)),
                    }
                } else {
                    rows.push(wem_row(data, e.id, e.offset, e.size, None, e.language.clone(), nref));
                }
            }
            warnings.extend(p.warnings);
        }
        _ => {
            // Отдельный .wem: номер звука — из имени файла.
            let base = crate::scene3d::bare_name(name);
            let id = base.split('.').next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
            summary = "Отдельный звук Wwise (.wem)".to_string();
            rows.push(wem_row(data, id, 0, data.len(), None, None, nref));
        }
    }
    Ok(Listing { rows, summary, names_from, warnings, pck })
}

/// Декодировать звук для прослушивания: WAV + огибающая для рисования волны.
pub fn decode(body: &[u8]) -> Result<Decoded, String> {
    let pcm = wwise::decode_wem(body).map_err(|e| e.to_string())?;
    if pcm.samples.is_empty() || pcm.channels == 0 {
        return Err("звук пустой".into());
    }
    let ch = pcm.channels as usize;
    let frames = pcm.samples.len() / ch;
    // Огибающая по смеси каналов.
    let cols = 1200usize.min(frames.max(1));
    let mut env = vec![(0f32, 0f32); cols];
    for (f, frame) in pcm.samples.chunks_exact(ch).enumerate() {
        let v = frame.iter().map(|&s| s as f32).sum::<f32>() / (ch as f32 * 32768.0);
        let c = f * cols / frames.max(1);
        let e = &mut env[c.min(cols - 1)];
        e.0 = e.0.min(v);
        e.1 = e.1.max(v);
    }
    // Windows проигрывает надёжно только моно и стерео: больше каналов сводим в стерео.
    let play = if ch > 2 {
        let mut st = Vec::with_capacity(frames * 2);
        for frame in pcm.samples.chunks_exact(ch) {
            let (mut l, mut r) = (0i32, 0i32);
            for (i, &s) in frame.iter().enumerate() {
                if i % 2 == 0 {
                    l += s as i32;
                } else {
                    r += s as i32;
                }
            }
            let (nl, nr) = (ch.div_ceil(2) as i32, (ch / 2) as i32);
            st.push((l / nl.max(1)) as i16);
            st.push((r / nr.max(1)) as i16);
        }
        wwise::Pcm { channels: 2, sample_rate: pcm.sample_rate, samples: st }
    } else {
        pcm
    };
    Ok(Decoded { duration: play.duration(), channels: play.channels, rate: play.sample_rate, wav: Arc::new(play.to_wav()), env })
}

/// Имя файла при экспорте: «номер_исходное-имя.расширение» или «номер.расширение».
pub fn out_name(r: &Row, ext: &str) -> String {
    let stem = r.name.as_deref().map(|n| {
        let f = n.rsplit('/').next().unwrap_or(n);
        f.rsplit_once('.').map(|x| x.0).unwrap_or(f).to_string()
    });
    match stem {
        Some(s) if !s.is_empty() => format!("{}_{}.{ext}", r.id, export::safe_name(&s)),
        _ => format!("{}.{ext}", r.id),
    }
}

/// Сохранить звуки в папку (не в папку игры). Что не удалось перекодировать,
/// сохраняется как исходный .wem.
pub fn export_rows(rows: Vec<Row>, listing: Arc<Listing>, data: Arc<Vec<u8>>, dir: PathBuf, fmt: Fmt, prot: Vec<PathBuf>) -> Result<String, String> {
    if vfs::is_inside_any(&dir, prot.iter().map(|p| p.as_path())) {
        return Err(format!("нельзя писать в папку игры: {}", dir.display()));
    }
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let total = rows.len();
    let results = crate::jobs::par_map(rows, |r| -> Result<Option<String>, String> {
        let body = listing.body(&data, &r).ok_or("выход за границы файла")?;
        let (bytes, ext, note) = if r.kind == "bnk" {
            (body.to_vec(), "bnk", None)
        } else {
            match fmt {
                Fmt::Wem => (body.to_vec(), "wem", None),
                Fmt::Ogg => match wwise::wem_to_ogg(body) {
                    Ok(o) => (o, "ogg", None),
                    Err(e) => (body.to_vec(), "wem", Some(format!("{}: {e} — сохранён как .wem", r.id))),
                },
                Fmt::Wav => match wwise::decode_wem(body) {
                    Ok(p) => (p.to_wav(), "wav", None),
                    Err(e) => (body.to_vec(), "wem", Some(format!("{}: {e} — сохранён как .wem", r.id))),
                },
            }
        };
        let path = dir.join(out_name(&r, ext));
        if vfs::is_inside_any(&path, prot.iter().map(|p| p.as_path())) {
            return Err(format!("нельзя писать в папку игры: {}", path.display()));
        }
        std::fs::write(&path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(note)
    });
    let mut errors: Vec<String> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    for r in results {
        match r {
            Ok(Some(n)) => notes.push(n),
            Ok(None) => {}
            Err(e) => errors.push(e),
        }
    }
    let ok = total - errors.len();
    let mut msg = format!("Сохранено {ok} из {total} в {}", dir.display());
    if !notes.is_empty() {
        msg.push_str(&format!("; не перекодировано {}: {}", notes.len(), notes[0]));
    }
    if !errors.is_empty() {
        return Err(format!("{msg}; ошибок {}: {}", errors.len(), errors[0]));
    }
    Ok(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Файл игры с диска (только чтение); без игры тест пропускается.
    fn game_file(rel: &str) -> Option<PathBuf> {
        let p = vfs::default_roots().0?.join(rel);
        p.is_file().then_some(p)
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("blitz-explorer-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn export_writes_files_and_refuses_protected_folders() {
        let pcm = wwise::Pcm { channels: 1, sample_rate: 8000, samples: (0..800).map(|i| ((i as f32 * 0.1).sin() * 8000.0) as i16).collect() };
        let wav = pcm.to_wav();
        let data = Arc::new(wav.clone());
        let listing = Arc::new(build_listing("123.wem", &data, Kind::Wem, None, vec![], None).unwrap());
        assert_eq!((listing.rows[0].id, listing.rows[0].codec.as_str()), (123, "PCM"));
        let base = temp_dir("sounds");
        let prot = base.join("game");
        std::fs::create_dir_all(&prot).unwrap();
        // В «папку игры» — отказ, и ничего не создаётся.
        let r = export_rows(listing.rows.clone(), listing.clone(), data.clone(), prot.join("out"), Fmt::Wav, vec![prot.clone()]);
        assert!(r.is_err());
        assert!(!prot.join("out").exists());
        // В свою папку — WAV совпадает с исходным PCM.
        let out = base.join("export");
        let msg = export_rows(listing.rows.clone(), listing.clone(), data.clone(), out.clone(), Fmt::Wav, vec![prot.clone()]).unwrap();
        assert!(msg.contains("1 из 1"), "{msg}");
        assert_eq!(std::fs::read(out.join("123.wav")).unwrap(), wav);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn out_names_are_safe() {
        let mut r = wem_row(&[], 42, 0, 0, None, None, None);
        assert_eq!(out_name(&r, "wav"), "42.wav");
        r.name = Some("Engines/usa/st/m4a1: stop?.wav".into());
        let n = out_name(&r, "ogg");
        assert!(n.starts_with("42_") && n.ends_with(".ogg"), "{n}");
        assert!(!n.contains(':') && !n.contains('?') && !n.contains('/'), "{n}");
    }

    #[test]
    fn real_bank_prefetch_sounds_come_whole_from_pck() {
        let Some(bnk) = game_file("WwiseSound/ambient_combat.bnk.dvpl") else {
            eprintln!("нет файлов игры — пропуск");
            return;
        };
        let l = vfs::load(&bnk).unwrap();
        let sibling = sibling_pck_on_disk(&bnk);
        assert!(sibling.is_some());
        let listing = build_listing("ambient_combat.bnk", &l.data, Kind::Bnk, None, vec![], sibling).unwrap();
        let pref = listing.rows.iter().filter(|r| r.prefetch).count();
        assert!(pref > 0);
        assert_eq!(listing.rows.iter().filter(|r| r.full).count(), pref);
        let r = listing.rows.iter().find(|r| r.full).unwrap();
        let body = listing.body(&l.data, r).unwrap();
        assert!(!wwise::parse_wem(body).unwrap().truncated);
        let d = decode(body).unwrap();
        assert!(d.duration > 1.0 && &d.wav[..4] == b"RIFF");
    }

    #[test]
    fn real_names_cover_banks_and_streams() {
        let files = game_names_files();
        if files.is_empty() {
            eprintln!("нет файлов игры — пропуск");
            return;
        }
        let names = load_names(&files).unwrap();
        assert!(names.len() > 1000, "{}", names.len());
        assert_eq!(names.get(&3431212842).map(|n| n.name.as_str()), Some("ambient_combat"));
    }
}