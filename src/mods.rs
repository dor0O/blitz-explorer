//! Менеджер модов. Единственное место программы, которое пишет в папку игры — и только в packs:
//! файлы из packs перекрывают файлы Data, поэтому сама Data не меняется никогда.
//!
//! Мод — папка с файлами в структуре игры и описанием `mod.json`. Порядок установки:
//! 1. всё проверяется (список, пути, DVPL, версия игры) — packs ещё не тронута;
//! 2. готовые файлы складываются в хранилище программы, туда же копируются заменяемые;
//! 3. записывается журнал `installed.json` с отметкой «ставится»;
//! 4. файлы переносятся в packs; любая ошибка — откат к тому, что было.
//!
//! Удаление идёт по журналу: файлы мода убираются, заменённые возвращаются из копии.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use blitz_formats::json::{self, Json};
use blitz_formats::{dvpl, export, official, vfs};

use crate::settings::Settings;

pub const MANIFEST: &str = "mod.json";
const JOURNAL: &str = "installed.json";
const UNFINISHED: &str = "Откат не закончен";

pub const SAMPLE: &str = "{
  \"name\": \"Название мода\",
  \"game_version\": \"11.22.0\",
  \"files\": [\"Gfx/UI/пример.packed.webp.dvpl\"]
}";

/// Версия игры: сравниваются первые два числа, третье — мелкие исправления.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    /// «11.22.0.1379_7407169 release/…» → 11.22.0; «11.21.x» → 11.21.0.
    pub fn parse(s: &str) -> Option<Version> {
        let mut it = s.trim().trim_start_matches(['v', 'V']).split(|c: char| !c.is_ascii_digit() && c != '.').next()?.split('.');
        let major = it.next()?.parse().ok()?;
        let minor = it.next()?.parse().ok()?;
        Some(Version { major, minor, patch: it.next().and_then(|p| p.parse().ok()).unwrap_or(0) })
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Где лежит игра и где программа хранит копии и журналы.
#[derive(Debug, Clone)]
pub struct Game {
    pub data: Option<PathBuf>,
    pub packs: PathBuf,
    pub store: PathBuf,
    pub version: Option<Version>,
}

/// Папка для копий и журналов: они бывают большими, поэтому не в «перемещаемом» профиле.
fn default_store() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        PathBuf::from(std::env::var_os("LOCALAPPDATA")?)
    } else {
        match std::env::var_os("XDG_DATA_HOME").filter(|x| !x.is_empty()) {
            Some(x) => PathBuf::from(x),
            None => PathBuf::from(std::env::var_os("HOME")?).join(".local/share"),
        }
    };
    Some(base.join("BlitzExplorer").join("mods"))
}

/// Версия игры из Data/version.txt.
pub fn game_version(data: &Path) -> Option<Version> {
    let l = ["version.txt.dvpl", "version.txt"].iter().find_map(|n| vfs::load(&data.join(n)).ok())?;
    Version::parse(&String::from_utf8_lossy(&l.data))
}

impl Game {
    pub fn new(data: Option<PathBuf>, packs: PathBuf, store: PathBuf) -> Result<Game, String> {
        if !packs.is_dir() {
            return Err(format!("папка packs не найдена: {}. Запустите игру хотя бы раз или укажите папку.", packs.display()));
        }
        if data.as_ref().is_some_and(|d| vfs::is_inside_any(&packs, [d.as_path()].into_iter())) {
            return Err("папка packs указана внутри Data — туда моды не ставятся".into());
        }
        // Путь попадает в журнал, поэтому он не должен зависеть от текущей папки.
        let packs = std::path::absolute(&packs).unwrap_or(packs);
        let named = packs.file_name().is_some_and(|n| n.eq_ignore_ascii_case("packs"));
        if !named && !packs.join("dvpl_file_info_cache.txt").is_file() {
            return Err(format!("это не похоже на папку packs игры: {}", packs.display()));
        }
        let version = data.as_deref().and_then(game_version);
        Ok(Game { data, packs, store, version })
    }

    pub fn from_settings(s: &Settings) -> Result<Game, String> {
        let packs = s.packs_dir.clone().ok_or("папка packs не найдена: запустите игру хотя бы раз или укажите её в настройках")?;
        Game::new(s.data_dir.clone(), packs, default_store().ok_or("не найдена папка профиля пользователя")?)
    }
}

/// Описание мода из mod.json.
#[derive(Debug, Clone, Default)]
pub struct Info {
    pub name: String,
    pub version: String,
    pub author: String,
    pub description: String,
    pub game_version: String,
}

/// Один файл мода.
#[derive(Debug, Clone)]
pub struct PlanFile {
    /// Путь в packs через «/», с «.dvpl».
    pub rel: String,
    pub src: PathBuf,
    /// В packs такой файл уже есть — он будет сохранён и заменён.
    pub replaces: bool,
}

/// Проверенный мод, готовый к установке.
#[derive(Debug, Clone)]
pub struct Plan {
    pub info: Info,
    pub files: Vec<PlanFile>,
    pub warnings: Vec<String>,
    /// Мод для другой большой версии игры: ставить только с явного согласия.
    pub needs_consent: bool,
    /// Прежняя установка этого же мода — сначала будет убрана.
    pub previous: Option<Installed>,
}

/// Файл в журнале установки.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub rel: String,
    pub size: u64,
    pub crc: u32,
    /// Что было на этом месте. Копия лежит в хранилище.
    pub old: Option<Old>,
}

/// Файл, который мод заменил.
#[derive(Debug, Clone, PartialEq)]
pub struct Old {
    pub size: u64,
    pub crc: u32,
    /// Время изменения: возвращается вместе с файлом.
    pub time: f64,
    /// Это был официальный файл игры: его CRC из таблицы packs на день установки.
    pub official: Option<u32>,
}

/// Итог возврата файлов.
#[derive(Debug, Default)]
struct Restored {
    /// После установки изменены кем-то другим (например, обновлением игры) — оставлены.
    kept: Vec<String>,
    /// Официальные файлы прежней версии игры: после обновления возвращать их нельзя.
    stale: Vec<String>,
}

type PackList = HashMap<String, official::PackFile>;

/// Официальный список packs; без него (другая сборка игры) — пустой.
fn pack_list(packs: &Path) -> PackList {
    official::read_pack_list(packs).map(|l| l.0).unwrap_or_default()
}

/// Установленный мод (журнал).
#[derive(Debug, Clone)]
pub struct Installed {
    pub info: Info,
    pub dir: PathBuf,
    pub packs: PathBuf,
    pub files: Vec<Entry>,
    /// Папки, созданные при установке.
    pub dirs: Vec<String>,
    pub installed_at: f64,
    /// Версия игры в момент установки.
    pub game_at_install: String,
    /// false — установка прервана (выключили компьютер, закрыли программу).
    pub complete: bool,
}

/// Путь из описания → путь в packs. Ничего, что вывело бы за пределы packs.
fn clean_rel(path: &str) -> Result<String, String> {
    let p = path.trim().replace('\\', "/");
    let mut parts: Vec<&str> = p.split('/').filter(|s| *s != ".").collect();
    if parts.len() > 1 && parts[0].eq_ignore_ascii_case("data") {
        parts.remove(0);
    }
    let reserved = |s: &str| {
        let s = s.split('.').next().unwrap_or("").to_ascii_uppercase();
        let port = |p: &str| s.strip_prefix(p).is_some_and(|n| n.len() == 1 && n != "0" && n.as_bytes()[0].is_ascii_digit());
        matches!(s.as_str(), "CON" | "PRN" | "AUX" | "NUL") || port("COM") || port("LPT")
    };
    for s in &parts {
        if s.is_empty() || *s == ".." || s.ends_with([' ', '.']) || s.chars().any(|c| c.is_control() || "<>:\"|?*".contains(c)) || reserved(s) {
            return Err(format!("недопустимый путь «{path}»"));
        }
    }
    let rel = parts.join("/");
    let low = rel.to_ascii_lowercase();
    if parts.len() == 1 && (low.starts_with("local_copy_server") || low.starts_with("dvpl_file_info_cache") || low.starts_with("file_checker")) {
        return Err(format!("«{path}» — служебный файл игры, мод не может его заменять"));
    }
    Ok(dvpl::strip_dvpl_suffix(&rel).map(|s| s.to_string()).unwrap_or(rel) + ".dvpl")
}

/// Файлы папки, которые не относятся к игре: описания, картинки для сайта и мусор системы.
fn is_side_file(rel: &str) -> bool {
    let low = rel.to_ascii_lowercase();
    let name = vfs::file_name(&low);
    let doc = ["txt", "md", "url", "jpg", "jpeg", "png", "gif", "pdf", "html", "lnk", "ini", "zip", "7z", "rar"];
    name == MANIFEST || name == "desktop.ini" || name == "thumbs.db" || (!low.contains('/') && !low.ends_with(".dvpl") && doc.contains(&vfs::ext_of(name).as_str()))
}

fn read_info(dir: &Path) -> Result<(Info, Option<Vec<String>>), String> {
    let path = dir.join(MANIFEST);
    let raw = std::fs::read(&path).map_err(|_| format!("в папке {} нет файла {MANIFEST}. Создайте его, например:\n{SAMPLE}\nСписок files можно не писать — тогда ставятся все файлы папки.", dir.display()))?;
    let raw = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&raw);
    let j = json::parse(raw).map_err(|e| format!("{MANIFEST}: {e}"))?;
    let text = |k: &str| j.get(k).and_then(|v| v.str()).map(|s| s.trim().to_string()).unwrap_or_default();
    let info = Info { name: text("name"), version: text("version"), author: text("author"), description: text("description"), game_version: text("game_version") };
    if info.name.is_empty() || Version::parse(&info.game_version).is_none() {
        return Err(format!("{MANIFEST}: нужны name (название) и game_version (версия игры, например \"11.22.0\"). Пример:\n{SAMPLE}"));
    }
    let files = match j.get("files") {
        None | Some(Json::Null) => None,
        Some(Json::Arr(v)) => Some(v.iter().map(|x| x.str().map(|s| s.to_string()).ok_or(format!("{MANIFEST}: files — список строк"))).collect::<Result<Vec<_>, _>>()?),
        Some(_) => return Err(format!("{MANIFEST}: files — список строк")),
    };
    Ok((info, files))
}

/// Проверить мод и составить план. В папку игры ничего не пишет.
pub fn plan(game: &Game, dir: &Path) -> Result<Plan, String> {
    if !dir.is_dir() {
        return Err(format!("папка мода не найдена: {}", dir.display()));
    }
    if vfs::is_inside_any(dir, [game.packs.as_path()].into_iter()) || vfs::is_inside_any(&game.packs, [dir].into_iter()) {
        return Err("папка мода и папка packs не должны лежать одна в другой".into());
    }
    let (info, listed) = read_info(dir)?;
    // Моды часто раздают с папкой Data внутри.
    let base = match vfs::find_ci(dir, "Data") {
        Some(d) if d.is_dir() => d,
        _ => dir.to_path_buf(),
    };
    let mut found = Vec::new();
    crate::cli::collect_files(&base, "", &mut found);
    let mut on_disk: HashMap<String, PathBuf> = HashMap::new();
    let mut side = Vec::new();
    for p in found {
        let rel = p.strip_prefix(&base).unwrap_or(&p).to_string_lossy().replace('\\', "/");
        if is_side_file(&rel) {
            side.push(rel);
            continue;
        }
        let key = match clean_rel(&rel) {
            Ok(k) => k.to_lowercase(),
            // Файл со странным именем мешает, только если его и правда надо ставить.
            Err(_) if listed.is_some() => continue,
            Err(e) => return Err(e),
        };
        if let Some(other) = on_disk.insert(key, p) {
            return Err(format!("в моде два варианта одного файла: {} и {rel}", other.display()));
        }
    }
    let mut warnings = Vec::new();
    let mut rels: Vec<(String, PathBuf)> = Vec::new();
    match listed {
        Some(list) => {
            let mut missing = Vec::new();
            for l in &list {
                let rel = clean_rel(l)?;
                match on_disk.remove(&rel.to_lowercase()) {
                    Some(p) => rels.push((rel, p)),
                    None if rels.iter().any(|r| r.0.eq_ignore_ascii_case(&rel)) => {}
                    None => missing.push(l.as_str()),
                }
            }
            if !missing.is_empty() {
                return Err(format!("в папке мода нет файлов из списка ({}): {}", missing.len(), missing.iter().take(5).copied().collect::<Vec<_>>().join(", ")));
            }
            if !on_disk.is_empty() {
                let mut some: Vec<String> = on_disk.values().map(|p| p.strip_prefix(&base).unwrap_or(p).to_string_lossy().replace('\\', "/")).collect();
                some.sort();
                some.truncate(3);
                warnings.push(format!("в папке есть файлы, которых нет в списке {MANIFEST} ({}), они не ставятся: {}", on_disk.len(), some.join(", ")));
            }
        }
        None => {
            for p in on_disk.into_values() {
                let rel = clean_rel(&p.strip_prefix(&base).unwrap_or(&p).to_string_lossy())?;
                rels.push((rel, p));
            }
            if !side.is_empty() {
                side.retain(|s| s != MANIFEST);
            }
            if !side.is_empty() {
                warnings.push(format!("не относится к игре и не ставится: {}", side.iter().take(5).cloned().collect::<Vec<_>>().join(", ")));
            }
        }
    }
    if rels.is_empty() {
        return Err("в моде нет ни одного файла игры".into());
    }
    rels.sort();
    // Целы ли файлы.
    let checks = crate::jobs::par_map(rels.iter().map(|r| r.1.clone()).collect(), |p| {
        let l = vfs::load(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        match (l.error, l.dvpl) {
            (Some(e), _) => Err(format!("{}: {e}", p.display())),
            (_, Some(i)) if !i.intact() => Err(format!("{}: битый DVPL ({})", p.display(), i.warnings.join("; "))),
            (_, Some(i)) => Ok(matches!(i.footer.compression, dvpl::Compression::Unknown(_))),
            _ => Ok(false),
        }
    });
    let mut odd = 0;
    for c in checks {
        odd += c? as usize;
    }
    if odd > 0 {
        warnings.push(format!("файлов с необычной упаковкой DVPL: {odd} — у самой игры такой нет, при установке они будут перепакованы в обычную"));
    }
    let mut files: Vec<PlanFile> = rels.into_iter().map(|(rel, src)| PlanFile { replaces: vfs::find_ci(&game.packs, &rel).is_some_and(|p| p.is_file()), rel, src }).collect();
    // Есть ли у файлов мода соответствие в игре: иначе, скорее всего, лишняя папка сверху.
    let known = |rel: &str| {
        let plain = dvpl::strip_dvpl_suffix(rel).unwrap_or(rel);
        [Some(&game.packs), game.data.as_ref()].into_iter().flatten().any(|r| vfs::find_ci(r, rel).or_else(|| vfs::find_ci(r, plain)).is_some())
    };
    if !files.iter().any(|f| known(&f.rel)) {
        warnings.push("ни одного из этих файлов в игре нет — проверьте, что в папке мода сразу лежат 3d, Gfx, UI и другие папки игры".into());
    }
    if let Ok((list, _)) = official::read_pack_list(&game.packs) {
        let own = files.iter().filter(|f| list.get(&official::key(&f.rel)).is_some_and(|e| e.size > 0)).count();
        if own > 0 {
            warnings.push(format!("файлов, которые игра докачивает сама: {own} — она может вернуть на их место свои"));
        }
    }
    let (needs_consent, note) = version_note(&info.game_version, game.version);
    warnings.splice(0..0, note);
    let previous = previous_of(game, &info, &files)?;
    // Прежняя версия мода будет убрана, и на её местах останется то, что было до неё.
    for e in previous.iter().flat_map(|m| &m.files) {
        for f in files.iter_mut().filter(|f| f.rel.eq_ignore_ascii_case(&e.rel)) {
            f.replaces = e.old.is_some();
        }
    }
    Ok(Plan { info, files, warnings, needs_consent, previous })
}

/// Прежняя установка этого же мода. Ошибка — если его файлы уже заняты другим модом.
fn previous_of(game: &Game, info: &Info, files: &[PlanFile]) -> Result<Option<Installed>, String> {
    let mine: HashSet<String> = files.iter().map(|f| f.rel.to_lowercase()).collect();
    let mut previous = None;
    for m in list(game) {
        if m.info.name.to_lowercase() == info.name.to_lowercase() {
            previous = Some(m);
        } else if let Some(f) = m.files.iter().find(|f| mine.contains(&f.rel.to_lowercase())) {
            return Err(format!("файл {} уже занят модом «{}». Сначала удалите его.", f.rel, m.info.name));
        }
    }
    Ok(previous)
}

/// Подходит ли мод к версии игры: (нужно ли согласие, предупреждение).
pub fn version_note(made_for: &str, game: Option<Version>) -> (bool, Option<String>) {
    let Some(m) = Version::parse(made_for) else { return (false, None) };
    match game {
        None => (false, Some(format!("версия игры неизвестна, мод сделан под {m}"))),
        Some(g) if m.major != g.major => (true, Some(format!("мод сделан под игру {m}, а у вас {g}. Это большое обновление: такой мод почти наверняка не подойдёт, игра может не запуститься"))),
        Some(g) if m.minor != g.minor => (false, Some(format!("мод сделан под игру {m}, а у вас {g} — часть файлов могла устареть"))),
        _ => (false, None),
    }
}

fn io<T>(p: &Path, r: std::io::Result<T>) -> Result<T, String> {
    r.map_err(|e| format!("{}: {e}", p.display()))
}

fn mkdirs(p: &Path) -> Result<(), String> {
    io(p, std::fs::create_dir_all(p))
}

/// Размер и CRC файла; `None` — файла нет.
fn stamp(p: &Path) -> Result<Option<(u64, u32)>, String> {
    match std::fs::read(p) {
        Ok(b) => Ok(Some((b.len() as u64, crc32fast::hash(&b)))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("{}: {e}", p.display())),
    }
}

/// Записать и дождаться, пока данные окажутся на диске.
fn write_synced(p: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let mut f = io(p, std::fs::File::create(p))?;
    io(p, f.write_all(bytes).and_then(|_| f.sync_all()))
}

pub fn seconds(t: std::io::Result<std::time::SystemTime>) -> f64 {
    t.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs_f64()).unwrap_or(0.0)
}

/// Поправка на часовой пояс (летнее время — нынешнее). Без Windows время показывается по Гринвичу.
fn local_offset() -> i64 {
    #[cfg(windows)]
    {
        extern "system" {
            fn GetTimeZoneInformation(info: *mut u32) -> u32;
        }
        // TIME_ZONE_INFORMATION, 172 байта: в минутах — смещение (0), поправки зимнего (84) и летнего (168) времени.
        let mut b = [0u32; 172 / 4];
        let r = unsafe { GetTimeZoneInformation(b.as_mut_ptr()) };
        let at = |i: usize| b[i / 4] as i32 as i64;
        let extra = match r {
            1 => at(84),
            2 => at(168),
            _ => 0,
        };
        if r <= 2 {
            return -(at(0) + extra) * 60;
        }
    }
    0
}

/// Дата по секундам от 1970 года: «22.12.2026».
pub fn date_text(t: f64) -> String {
    let days = (t as i64 + local_offset()).div_euclid(86400);
    // Перевод номера дня в дату по григорианскому календарю (счёт лет — с марта).
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    format!("{d:02}.{m:02}.{}", yoe + era * 400 + (m <= 2) as i64)
}

fn now() -> f64 {
    seconds(Ok(std::time::SystemTime::now())).floor()
}

/// Место файла в packs; за её пределы не выходит, даже если внутри есть ссылка наружу.
fn target_of(packs: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel = clean_rel(rel)?;
    // Папки могли быть созданы с другим регистром букв (важно для Linux).
    let mut at = packs.to_path_buf();
    for part in rel.split('/') {
        at = vfs::find_ci(&at, part).unwrap_or_else(|| at.join(part));
    }
    if !vfs::is_inside_any(&at, [packs].into_iter()) {
        return Err(format!("{} — за пределами packs", at.display()));
    }
    Ok(at)
}

impl Installed {
    fn backup(&self, rel: &str) -> PathBuf {
        self.dir.join("backup").join(rel)
    }

    fn staged(&self, rel: &str) -> PathBuf {
        self.dir.join("new").join(rel)
    }

    fn save(&self) -> Result<(), String> {
        let s = |v: &str| Json::Str(v.to_string());
        let files = self.files.iter().map(|f| {
            let mut o = vec![("path".to_string(), s(&f.rel)), ("size".to_string(), Json::Num(f.size as f64)), ("crc32".to_string(), s(&format!("{:08X}", f.crc)))];
            if let Some(old) = &f.old {
                let mut v = vec![("size".into(), Json::Num(old.size as f64)), ("crc32".into(), s(&format!("{:08X}", old.crc))), ("modified".into(), Json::Num(old.time))];
                v.extend(old.official.map(|c| ("official_crc32".to_string(), s(&format!("{c:08X}")))));
                o.push(("old".into(), Json::Obj(v)));
            }
            Json::Obj(o)
        });
        let j = Json::Obj(vec![
            ("name".into(), s(&self.info.name)),
            ("version".into(), s(&self.info.version)),
            ("author".into(), s(&self.info.author)),
            ("description".into(), s(&self.info.description)),
            ("game_version".into(), s(&self.info.game_version)),
            ("installed_on".into(), s(&self.game_at_install)),
            ("installed_at".into(), Json::Num(self.installed_at)),
            ("complete".into(), Json::Bool(self.complete)),
            ("packs".into(), s(&self.packs.to_string_lossy())),
            ("created_dirs".into(), Json::Arr(self.dirs.iter().map(|d| s(d)).collect())),
            ("files".into(), Json::Arr(files.collect())),
        ]);
        // Сначала во временный файл: журнал не должен оказаться записанным наполовину.
        let (tmp, path) = (self.dir.join("installed.tmp"), self.dir.join(JOURNAL));
        write_synced(&tmp, j.to_text().as_bytes())?;
        io(&path, std::fs::rename(&tmp, &path))
    }

    fn load(dir: &Path) -> Option<Installed> {
        let j = json::parse(&std::fs::read(dir.join(JOURNAL)).ok()?).ok()?;
        let text = |k: &str| j.get(k).and_then(|v| v.str()).unwrap_or_default().to_string();
        let hex = |v: &Json, k: &str| u32::from_str_radix(v.get(k)?.str()?, 16).ok();
        let mut files = Vec::new();
        for f in j.get("files")?.arr() {
            let old = match f.get("old") {
                Some(o) => Some(Old { size: o.get("size")?.num()? as u64, crc: hex(o, "crc32")?, time: o.get("modified")?.num()?, official: hex(o, "official_crc32") }),
                None => None,
            };
            files.push(Entry { rel: f.get("path")?.str()?.to_string(), size: f.get("size")?.num()? as u64, crc: hex(f, "crc32")?, old });
        }
        Some(Installed {
            info: Info { name: text("name"), version: text("version"), author: text("author"), description: text("description"), game_version: text("game_version") },
            dir: dir.to_path_buf(),
            packs: PathBuf::from(text("packs")),
            files,
            dirs: j.get("created_dirs")?.arr().iter().filter_map(|d| d.str().map(|s| s.to_string())).collect(),
            installed_at: j.get("installed_at").and_then(|v| v.num()).unwrap_or(0.0),
            game_at_install: text("installed_on"),
            complete: matches!(j.get("complete"), Some(Json::Bool(true))),
        })
    }

    /// Что не так с установленным модом сейчас.
    pub fn problems(&self, game: Option<Version>) -> Vec<String> {
        let mut v = Vec::new();
        if !self.complete {
            v.push("установка прервана — удалите мод, и всё вернётся как было".to_string());
        }
        let size = |f: &Entry| target_of(&self.packs, &f.rel).ok().and_then(|p| std::fs::metadata(p).ok()).map(|m| m.len());
        let changed = self.files.iter().filter(|f| size(f) != Some(f.size)).count();
        if self.complete && changed > 0 {
            v.push(format!("изменено или пропало файлов: {changed} из {} (возможно, их обновила игра)", self.files.len()));
        }
        v.extend(version_note(&self.info.game_version, game).1);
        v
    }

    /// Вернуть один файл. `force` — откат только что начатой установки: на месте может лежать
    /// лишь то, что записали мы сами, пусть даже с ошибкой.
    fn restore_file(&self, f: &Entry, list: &PackList, force: bool, out: &mut Restored) -> Result<(), String> {
        let target = target_of(&self.packs, &f.rel)?;
        let current = stamp(&target)?;
        let ours = current == Some((f.size, f.crc));
        match &f.old {
            Some(o) if current == Some((o.size, o.crc)) => {}
            Some(o) if ours || force || current.is_none() => {
                let now = list.get(&official::key(&f.rel)).map(|e| (e.size as u64 + 20, e.crc));
                if o.official.is_some() && !list.is_empty() && now != o.official.map(|c| (o.size, c)) {
                    // Игра обновилась, и официальный файл теперь другой.
                    if ours {
                        io(&target, std::fs::remove_file(&target))?;
                    }
                    out.stale.push(f.rel.clone());
                    return Ok(());
                }
                let copy = self.backup(&f.rel);
                if stamp(&copy)? != Some((o.size, o.crc)) {
                    return Err(format!("копия {} повреждена или пропала", copy.display()));
                }
                let tmp = self.dir.join("restore.tmp");
                io(&tmp, std::fs::copy(&copy, &tmp))?;
                let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs_f64(o.time.max(0.0));
                let _ = std::fs::File::options().write(true).open(&tmp).and_then(|h| h.set_modified(t).and(h.sync_all()));
                place(&tmp, &target)?;
            }
            None if ours || (force && current.is_some()) => io(&target, std::fs::remove_file(&target))?,
            None if current.is_none() => {}
            _ => out.kept.push(f.rel.clone()),
        }
        Ok(())
    }

    /// Вернуть packs как было — первые `count` файлов журнала.
    fn restore(&self, count: usize, force: bool, progress: &dyn Fn(usize)) -> Result<Restored, String> {
        let list = if force { PackList::new() } else { pack_list(&self.packs) };
        let (mut out, mut errors) = (Restored::default(), Vec::new());
        // Ошибка с одним файлом (его держит запущенная игра) не мешает вернуть остальные;
        // повторный запуск доделает оставшееся.
        for (i, f) in self.files[..count].iter().enumerate().rev() {
            progress(count - i);
            errors.extend(self.restore_file(f, &list, force, &mut out).err());
            // Недописанная копия от прерванной установки (см. place).
            if let Ok(t) = target_of(&self.packs, &f.rel) {
                let _ = std::fs::remove_file(t.with_extension(HALF));
            }
        }
        if let Some(e) = errors.first() {
            return Err(format!("не удалось вернуть файлов: {} ({e}). Закройте игру и повторите — копии целы", errors.len()));
        }
        // Созданные папки — только пустые, самые глубокие первыми.
        let mut dirs = self.dirs.clone();
        dirs.sort_by_key(|d| std::cmp::Reverse(d.matches('/').count()));
        for d in dirs {
            let p = self.packs.join(&d);
            if clean_rel(&d).is_ok() && std::fs::read_dir(&p).is_ok_and(|mut r| r.next().is_none()) {
                let _ = std::fs::remove_dir(&p);
            }
        }
        Ok(out)
    }
}

/// Расширение недописанной копии рядом с файлом игры.
const HALF: &str = "blitz-tmp";

/// Перенести готовый файл на место одним действием: игра не увидит его записанным наполовину.
fn place(from: &Path, to: &Path) -> Result<(), String> {
    if let Some(d) = to.parent() {
        mkdirs(d)?;
    }
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    // Хранилище и packs на разных дисках: сначала копия рядом, потом замена.
    let near = to.with_extension(HALF);
    let r = std::fs::copy(from, &near).and_then(|_| std::fs::rename(&near, to));
    if r.is_err() {
        let _ = std::fs::remove_file(&near);
    }
    io(to, r)?;
    let _ = std::fs::remove_file(from);
    Ok(())
}

/// Установить мод. При любой ошибке packs возвращается к прежнему виду.
pub fn install(game: &Game, plan: &Plan, consent: bool, progress: &dyn Fn(usize)) -> Result<String, String> {
    if plan.needs_consent && !consent {
        return Err(plan.warnings.first().cloned().unwrap_or_default());
    }
    let previous = previous_of(game, &plan.info, &plan.files)?;
    let slug: String = export::safe_name(&plan.info.name).replace(' ', "-").chars().take(60).collect();
    let mut dir = game.store.join(format!("{slug}-{}", now()));
    for n in 2.. {
        if !dir.exists() {
            break;
        }
        dir = game.store.join(format!("{slug}-{}-{n}", now()));
    }
    let mut rec = Installed {
        info: plan.info.clone(),
        dir: dir.clone(),
        packs: game.packs.clone(),
        files: Vec::new(),
        dirs: Vec::new(),
        installed_at: now(),
        game_at_install: game.version.map(|v| v.to_string()).unwrap_or_default(),
        complete: false,
    };
    // Подготовка в хранилище: packs пока не меняется.
    let prepared = (|| -> Result<(), String> {
        for f in &plan.files {
            let mut bytes = io(&f.src, std::fs::read(&f.src))?;
            let fail = |e: dvpl::DvplError| format!("{}: {e}", f.src.display());
            let odd = dvpl::has_footer(&bytes) && matches!(dvpl::parse_footer(&bytes).map_err(fail)?.compression, dvpl::Compression::Unknown(_));
            if odd {
                bytes = dvpl::decode(&bytes).map_err(fail)?.0;
            }
            if odd || !dvpl::has_footer(&bytes) {
                bytes = dvpl::encode(&bytes, dvpl::Compression::Lz4Hc).map_err(fail)?;
            }
            let staged = rec.staged(&f.rel);
            mkdirs(staged.parent().unwrap_or(&dir))?;
            write_synced(&staged, &bytes)?;
            rec.files.push(Entry { rel: f.rel.clone(), size: bytes.len() as u64, crc: crc32fast::hash(&bytes), old: None });
        }
        Ok(())
    })();
    let result = prepared.and_then(|_| {
        // Прежняя версия этого же мода убирается, иначе её файлы попали бы в копию «как было».
        if let Some(p) = &previous {
            remove(p, &|_| {})?;
        }
        let list = pack_list(&game.packs);
        let mut dirs = BTreeSet::new();
        for f in &mut rec.files {
            let target = target_of(&game.packs, &f.rel)?;
            if stamp(&target)?.is_some() {
                let bytes = io(&target, std::fs::read(&target))?;
                let (size, crc) = (bytes.len() as u64, crc32fast::hash(&bytes));
                let copy = dir.join("backup").join(&f.rel);
                mkdirs(copy.parent().unwrap_or(&dir))?;
                write_synced(&copy, &bytes)?;
                if stamp(&copy)? != Some((size, crc)) {
                    return Err(format!("не удалось сохранить копию {}", f.rel));
                }
                let body = crc32fast::hash(&bytes[..bytes.len().saturating_sub(20)]);
                let official = list.get(&official::key(&f.rel)).filter(|e| e.size as u64 + 20 == size && e.crc == body).map(|e| e.crc);
                f.old = Some(Old { size, crc, time: seconds(std::fs::metadata(&target).and_then(|m| m.modified())), official });
            }
            for d in target.ancestors().skip(1).take_while(|d| *d != game.packs && !d.exists()) {
                dirs.insert(d.strip_prefix(&game.packs).unwrap_or(d).to_string_lossy().replace('\\', "/"));
            }
        }
        rec.dirs = dirs.into_iter().collect();
        rec.save()?;
        // С этого места packs меняется, и любая ошибка ведёт к откату.
        let mut tried = 0;
        let placed = (|| {
            for (i, f) in rec.files.iter().enumerate() {
                progress(i + 1);
                tried = i + 1;
                let target = target_of(&game.packs, &f.rel)?;
                place(&rec.staged(&f.rel), &target)?;
                if stamp(&target)? != Some((f.size, f.crc)) {
                    return Err(format!("{}: записано не то, что нужно", target.display()));
                }
            }
            Ok(())
        })();
        if let Err(e) = placed.and_then(|_| {
            rec.complete = true;
            rec.save()
        }) {
            // Если откат не удался, журнал и копии остаются: его доделает удаление мода.
            return Err(match rec.restore(tried, true, &|_| {}) {
                Ok(_) => format!("{e}. Файлы игры возвращены как были."),
                Err(r) => format!("{e}. {UNFINISHED}: {r}. Потом удалите мод «{}» в менеджере.", rec.info.name),
            });
        }
        Ok(())
    });
    match result {
        Ok(()) => {
            let _ = std::fs::remove_dir_all(dir.join("new"));
            let replaced = rec.files.iter().filter(|f| f.old.is_some()).count();
            let updated = if previous.is_some() { " Прежняя версия мода убрана." } else { "" };
            let copies = if replaced > 0 { " (копии сохранены)" } else { "" };
            Ok(format!("Мод «{}» установлен: файлов {}, из них заменено {replaced}{copies}.{updated}", rec.info.name, rec.files.len()))
        }
        Err(e) => {
            if !e.contains(UNFINISHED) {
                let _ = std::fs::remove_dir_all(&dir);
            }
            Err(match &previous {
                Some(p) if !p.dir.exists() => format!("{e} Прежняя версия мода уже убрана."),
                _ => e,
            })
        }
    }
}

/// Убрать мод: вернуть заменённое, удалить добавленное, стереть журнал и копии.
fn remove(m: &Installed, progress: &dyn Fn(usize)) -> Result<Restored, String> {
    let r = m.restore(m.files.len(), false, progress)?;
    let kept = &r.kept;
    if !m.files.iter().any(|f| kept.contains(&f.rel) && f.old.is_some()) {
        io(&m.dir, std::fs::remove_dir_all(&m.dir))?;
    } else {
        // Файл поменял кто-то другой: копию прежнего не выбрасываем, она может пригодиться.
        for f in m.files.iter().filter(|f| f.old.is_some() && !kept.contains(&f.rel)) {
            let _ = std::fs::remove_file(m.backup(&f.rel));
        }
        let _ = std::fs::remove_dir_all(m.dir.join("new"));
        io(&m.dir, std::fs::remove_file(m.dir.join(JOURNAL)))?;
    }
    Ok(r)
}

/// Удалить мод и рассказать, что получилось.
pub fn uninstall(m: &Installed, progress: &dyn Fn(usize)) -> Result<String, String> {
    let Restored { kept, stale } = remove(m, progress)?;
    let back = m.files.iter().filter(|f| f.old.is_some() && !kept.contains(&f.rel) && !stale.contains(&f.rel)).count();
    let mut s = format!("Мод «{}» удалён: убрано файлов {}, возвращено прежних {back}.", m.info.name, m.files.len() - kept.len() - back);
    if !stale.is_empty() {
        s += &format!(" Игра с тех пор обновилась, поэтому старые официальные файлы не возвращены ({}), новые она должна докачать сама.", stale.len());
    }
    if !kept.is_empty() {
        s += &format!(" Файлы, которые после установки изменил кто-то другой (например, обновление игры), оставлены: {}.", kept.join(", "));
        if m.dir.exists() {
            s += &format!(" Копии прежних файлов: {}", m.dir.join("backup").display());
        }
    }
    Ok(s)
}

/// Установленные моды этой папки packs, старые первыми.
pub fn list(game: &Game) -> Vec<Installed> {
    let Ok(rd) = std::fs::read_dir(&game.store) else { return Vec::new() };
    let mut v: Vec<Installed> = rd.flatten().filter_map(|e| Installed::load(&e.path())).filter(|m| vfs::relative_to(&m.packs, &game.packs).is_some_and(|r| r.as_os_str().is_empty())).collect();
    v.sort_by(|a, b| a.installed_at.total_cmp(&b.installed_at).then(a.info.name.cmp(&b.info.name)));
    v
}

/// Найти установленный мод по имени или номеру из списка.
pub fn find(game: &Game, what: &str) -> Result<Installed, String> {
    let all = list(game);
    let low = what.trim().to_lowercase();
    let by_name = all.iter().position(|m| m.info.name.to_lowercase() == low);
    let by_number = low.parse::<usize>().ok().and_then(|n| n.checked_sub(1)).filter(|n| *n < all.len());
    match by_name.or(by_number) {
        Some(i) => Ok(all[i].clone()),
        None if all.is_empty() => Err("установленных модов нет".into()),
        None => Err(format!("мод «{what}» не найден. Установлены: {}", all.iter().map(|m| m.info.name.as_str()).collect::<Vec<_>>().join(", "))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Игрушечная игра во временной папке. Настоящую игру тесты не трогают.
    struct Toy(PathBuf);

    impl Toy {
        fn new(name: &str) -> Toy {
            let dir = std::env::temp_dir().join(format!("blitz-mods-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            for d in ["Data/UI", "packs/UI", "mod"] {
                std::fs::create_dir_all(dir.join(d)).unwrap();
            }
            let t = Toy(dir);
            t.put("Data/version.txt.dvpl", &pack(b"11.22.0.1379_7407169 release/11.22.0 WOTB_Win7"));
            t.put("Data/UI/A.yaml.dvpl", &pack(b"a: 1"));
            t.put("packs/UI/B.yaml.dvpl", &pack(b"b: old"));
            t
        }
        fn put(&self, rel: &str, bytes: &[u8]) {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, bytes).unwrap();
        }
        fn manifest(&self, version: &str, files: &str) {
            self.put("mod/mod.json", format!("\u{feff}{{\"name\": \"Мой мод\", \"game_version\": \"{version}\"{files}}}").as_bytes());
        }
        fn game(&self) -> Game {
            Game::new(Some(self.0.join("Data")), self.0.join("packs"), self.0.join("store")).unwrap()
        }
        fn plan(&self) -> Result<Plan, String> {
            plan(&self.game(), &self.0.join("mod"))
        }
        fn install(&self) -> Result<String, String> {
            install(&self.game(), &self.plan()?, false, &|_| {})
        }
        /// Всё содержимое папки: имя, байты, время изменения.
        fn snapshot(&self, dir: &str) -> Vec<(String, Vec<u8>, f64)> {
            let (root, mut v) = (self.0.join(dir), Vec::new());
            crate::cli::collect_files(&root, "", &mut v);
            let mut v: Vec<_> = v.into_iter().map(|p| (p.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/"), std::fs::read(&p).unwrap(), seconds(std::fs::metadata(&p).unwrap().modified()))).collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        }
        /// Папка единственной установки в хранилище.
        fn store_dir(&self) -> PathBuf {
            std::fs::read_dir(self.0.join("store")).unwrap().next().unwrap().unwrap().path()
        }
        fn read(&self, rel: &str) -> Option<Vec<u8>> {
            vfs::load(&self.0.join(rel)).ok().map(|l| l.data)
        }
    }

    impl Drop for Toy {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn pack(b: &[u8]) -> Vec<u8> {
        dvpl::encode(b, dvpl::Compression::Lz4Hc).unwrap()
    }

    #[test]
    fn install_then_uninstall_returns_everything() {
        let t = Toy::new("roundtrip");
        // Папка Data внутри мода, один файл упакован, другой — нет, третий — в новой папке.
        t.put("mod/Data/UI/B.yaml.dvpl", &pack(b"b: new"));
        t.put("mod/Data/UI/A.yaml", b"a: 2");
        t.put("mod/Data/Gfx/New/x.txt", b"hello");
        t.put("mod/README.txt", b"by me");
        t.manifest("11.22", "");
        let (data, packs) = (t.snapshot("Data"), t.snapshot("packs"));
        let p = t.plan().unwrap();
        assert_eq!(p.files.iter().map(|f| (f.rel.as_str(), f.replaces)).collect::<Vec<_>>(), [("Gfx/New/x.txt.dvpl", false), ("UI/A.yaml.dvpl", false), ("UI/B.yaml.dvpl", true)]);
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
        assert_eq!(crate::modding::plan_text(&p), "Мод «Мой мод», для игры 11.22\nФайлов: 3, из них заменят имеющиеся в packs: 1\n");
        assert_eq!(t.snapshot("packs"), packs, "проверка ничего не пишет");
        assert!(crate::modding::list_text(&t.game()).starts_with("Установленных модов нет"));

        let msg = t.install().unwrap();
        assert!(msg.contains("файлов 3, из них заменено 1"), "{msg}");
        assert_eq!(t.read("packs/UI/B.yaml.dvpl").unwrap(), b"b: new");
        assert_eq!(t.read("packs/UI/A.yaml.dvpl").unwrap(), b"a: 2");
        assert_eq!(t.read("packs/Gfx/New/x.txt.dvpl").unwrap(), b"hello");
        assert_eq!(t.snapshot("Data"), data, "Data не меняется никогда");
        let l = list(&t.game());
        assert_eq!((l.len(), l[0].complete, l[0].problems(Version::parse("11.22.0")).len()), (1, true, 0));
        assert!(crate::modding::list_text(&t.game()).starts_with("1. Мой мод — для игры 11.22, файлов 3, установлен "));

        let msg = uninstall(&find(&t.game(), "мой МОД").unwrap(), &|_| {}).unwrap();
        assert!(msg.contains("убрано файлов 2, возвращено прежних 1"), "{msg}");
        assert_eq!(t.snapshot("packs"), packs, "те же байты и то же время");
        assert!(!t.0.join("packs/Gfx").exists(), "созданные папки убраны");
        assert_eq!((t.snapshot("store").len(), list(&t.game()).len()), (0, 0));
    }

    #[test]
    fn failed_install_rolls_back() {
        let t = Toy::new("rollback");
        t.put("mod/UI/A.yaml", b"a: 2");
        t.put("mod/UI/B.yaml", b"b: new");
        t.put("mod/ZZZ/c.yaml", b"c: new");
        t.manifest("11.22.0", "");
        let plan = t.plan().unwrap();
        // На месте папки последнего файла лежит файл: перенос не удастся, а первые два уже записаны.
        t.put("packs/ZZZ", b"");
        let before = t.snapshot("packs");
        let placed = std::cell::Cell::new(0);
        let e = install(&t.game(), &plan, false, &|n| placed.set(n)).unwrap_err();
        assert_eq!(t.snapshot("packs"), before, "{e}");
        if cfg!(windows) {
            assert!(placed.get() == 3 && e.contains("возвращены как были"), "{e}");
        }
        assert_eq!((t.snapshot("store").len(), list(&t.game()).len()), (0, 0));
    }

    #[test]
    fn late_failures_roll_back_too() {
        // Что ломается прямо во время установки, когда файлы уже переносятся: (название, порча).
        let spoil_payload = |t: &Toy| std::fs::write(t.store_dir().join("new/UI/B.yaml.dvpl"), b"trash").unwrap();
        let block_journal = |t: &Toy| std::fs::create_dir_all(t.store_dir().join("installed.tmp")).unwrap();
        for (name, spoil) in [("payload", &spoil_payload as &dyn Fn(&Toy)), ("journal", &block_journal)] {
            let t = Toy::new(name);
            t.put("mod/UI/A.yaml", b"a: 2");
            t.put("mod/UI/B.yaml", b"b: new");
            t.manifest("11.22.0", "");
            let before = t.snapshot("packs");
            let e = install(&t.game(), &t.plan().unwrap(), false, &|n| {
                if n == 2 {
                    spoil(&t);
                }
            })
            .unwrap_err();
            assert!(e.contains("возвращены как были"), "{name}: {e}");
            assert_eq!(t.snapshot("packs"), before, "{name}");
            assert!(list(&t.game()).is_empty());
        }
    }

    #[test]
    fn old_official_files_do_not_return_after_game_update() {
        let t = Toy::new("stale");
        let table = |t: &Toy, b: &[u8]| {
            let (f, tab) = blitz_formats::testdata::pack_table(&[("UI/B.yaml", b.len() as u32 - 20, crc32fast::hash(&b[..b.len() - 20]))]);
            t.put("packs/local_copy_server_footer.footer", &f);
            t.put("packs/local_copy_server_file_table.block", &tab);
        };
        t.put("mod/UI/B.yaml", b"b: new");
        t.manifest("11.22.0", "");
        // Пока игра та же — официальный файл возвращается.
        table(&t, &pack(b"b: old"));
        assert!(t.plan().unwrap().warnings[0].contains("докачивает сама: 1"));
        t.install().unwrap();
        uninstall(&find(&t.game(), "1").unwrap(), &|_| {}).unwrap();
        assert_eq!(t.read("packs/UI/B.yaml.dvpl").unwrap(), b"b: old");
        // После обновления в таблице другой файл: старый только сломал бы игру.
        t.install().unwrap();
        table(&t, &pack(b"b: version 2.0"));
        let msg = uninstall(&find(&t.game(), "1").unwrap(), &|_| {}).unwrap();
        assert!(msg.contains("старые официальные файлы не возвращены (1)"), "{msg}");
        assert!(!t.0.join("packs/UI/B.yaml.dvpl").exists());
        assert!(list(&t.game()).is_empty());
    }

    #[test]
    fn interrupted_install_can_be_undone() {
        let t = Toy::new("interrupted");
        t.put("mod/UI/A.yaml", b"a: 2");
        t.put("mod/UI/B.yaml", b"b: new");
        t.manifest("11.22.0", "");
        let before = t.snapshot("packs");
        t.install().unwrap();
        // Как будто программу закрыли после первого файла.
        let mut m = list(&t.game()).remove(0);
        std::fs::remove_file(t.0.join("packs/UI/A.yaml.dvpl")).unwrap();
        m.complete = false;
        m.save().unwrap();
        let m = find(&t.game(), "1").unwrap();
        assert!(m.problems(None)[0].contains("прервана"));
        uninstall(&m, &|_| {}).unwrap();
        assert_eq!(t.snapshot("packs"), before);
    }

    #[test]
    fn files_changed_by_the_game_stay() {
        let t = Toy::new("updated");
        t.put("mod/UI/A.yaml", b"a: 2");
        t.put("mod/UI/B.yaml", b"b: new");
        t.manifest("11.22.0", "");
        t.install().unwrap();
        t.put("packs/UI/B.yaml.dvpl", &pack(b"b: from game 2.0"));
        let m = find(&t.game(), "Мой мод").unwrap();
        assert!(m.problems(Version::parse("2.0"))[0].contains("изменено или пропало файлов: 1"));
        let msg = uninstall(&m, &|_| {}).unwrap();
        assert!(msg.contains("оставлены: UI/B.yaml.dvpl"), "{msg}");
        assert_eq!(t.read("packs/UI/B.yaml.dvpl").unwrap(), b"b: from game 2.0");
        assert!(!t.0.join("packs/UI/A.yaml.dvpl").exists());
        // Прежний файл не потерян, хотя мода в списке уже нет.
        assert_eq!(vfs::load(&m.backup("UI/B.yaml.dvpl")).unwrap().data, b"b: old");
        assert!(list(&t.game()).is_empty());
    }

    #[test]
    fn update_and_conflicts() {
        let t = Toy::new("update");
        t.put("mod/UI/B.yaml", b"b: v1");
        t.put("mod/UI/Old.yaml", b"x: 1");
        t.manifest("11.22.0", "");
        let before = t.snapshot("packs");
        t.install().unwrap();
        // Новая версия того же мода: старые файлы уходят, копия игры остаётся первоначальной.
        std::fs::remove_file(t.0.join("mod/UI/Old.yaml")).unwrap();
        t.put("mod/UI/B.yaml", b"b: v2");
        assert!(t.install().unwrap().contains("Прежняя версия мода убрана"));
        assert_eq!(t.read("packs/UI/B.yaml.dvpl").unwrap(), b"b: v2");
        assert!(!t.0.join("packs/UI/Old.yaml.dvpl").exists());
        // Другой мод с тем же файлом не ставится.
        t.put("mod/mod.json", b"{\"name\": \"Other\", \"game_version\": \"11.22.0\"}");
        assert!(t.plan().unwrap_err().contains("занят модом «Мой мод»"));
        uninstall(&find(&t.game(), "Мой мод").unwrap(), &|_| {}).unwrap();
        assert_eq!(t.snapshot("packs"), before);
    }

    #[test]
    fn dates() {
        // Полдень по Гринвичу: в поясах от −11 до +11 это тот же день.
        assert_eq!(date_text(951782400.0 + 43200.0), "29.02.2000");
        assert_eq!(date_text(1797984000.0 + 43200.0), "23.12.2026");
        assert_eq!(date_text(43200.0), "01.01.1970");
    }

    #[test]
    fn versions() {
        assert_eq!(Version::parse("11.22.0.1379_7407169 release/11.22.0 WOTB_Win7").unwrap().to_string(), "11.22.0");
        assert_eq!(Version::parse("11.21.x").unwrap().to_string(), "11.21.0");
        assert_eq!(Version::parse("скоро"), None);
        let g = |s| Version::parse(s);
        assert_eq!(version_note("11.22", g("11.22.3")), (false, None));
        assert!(matches!(version_note("11.21", g("11.22.0")), (false, Some(_))));
        assert!(matches!(version_note("11.22.0", g("2.0.0")), (true, Some(_))));
        let t = Toy::new("versions");
        t.put("mod/UI/A.yaml", b"a: 2");
        t.manifest("11.22.0", "");
        t.put("Data/version.txt.dvpl", &pack(b"2.0.0.1_1 release/2.0.0 WOTB_Win7"));
        let before = t.snapshot("packs");
        assert!(t.install().unwrap_err().contains("большое обновление"));
        assert_eq!(t.snapshot("packs"), before);
        install(&t.game(), &t.plan().unwrap(), true, &|_| {}).unwrap();
        assert_eq!(t.read("packs/UI/A.yaml.dvpl").unwrap(), b"a: 2");
        assert!(find(&t.game(), "1").unwrap().problems(t.game().version)[0].contains("большое обновление"));
    }

    #[test]
    fn unusual_packing_becomes_usual() {
        let t = Toy::new("blocks");
        let text = "a: 2\n".repeat(500);
        t.put("mod/UI/A.yaml.dvpl", &blitz_formats::testdata::block_dvpl(text.as_bytes(), 700));
        t.manifest("11.22.0", "");
        assert!(t.plan().unwrap().warnings[0].contains("необычной упаковкой DVPL: 1"));
        t.install().unwrap();
        let l = vfs::load(&t.0.join("packs/UI/A.yaml.dvpl")).unwrap();
        assert_eq!((l.data, l.dvpl.unwrap().footer.compression), (text.into_bytes(), dvpl::Compression::Lz4Hc));
    }

    #[test]
    fn only_a_packs_folder_is_accepted() {
        let t = Toy::new("folders");
        let new = |packs: &str| Game::new(Some(t.0.join("Data")), t.0.join(packs), t.0.join("store")).map(|_| ());
        assert!(new("нет").unwrap_err().contains("не найдена"));
        assert!(new("Data/UI").unwrap_err().contains("внутри Data"));
        assert!(new("mod").unwrap_err().contains("не похоже на папку packs"));
        // Папку можно назвать и иначе, если внутри то, что кладёт туда игра.
        t.put("mod/dvpl_file_info_cache.txt", b"");
        assert_eq!((new("mod"), new("packs")), (Ok(()), Ok(())));
    }

    #[test]
    fn bad_mods_are_refused() {
        let t = Toy::new("bad");
        assert!(t.plan().unwrap_err().contains("нет файла mod.json"));
        t.manifest("11.22.0", "");
        assert!(t.plan().unwrap_err().contains("ни одного файла"));
        assert!(plan(&t.game(), &t.0.join("packs/UI")).unwrap_err().contains("packs"));
        assert!(plan(&t.game(), &t.0).unwrap_err().contains("packs"));
        t.put("mod/UI/A.yaml", b"a: 2");
        for path in ["../x.yaml", "UI/../../x", "C:/Windows/x", "/etc/x", "UI//x", "UI/NUL.txt", "UI/a.", "dvpl_file_info_cache.txt"] {
            t.manifest("11.22.0", &format!(", \"files\": [\"{path}\"]"));
            assert!(t.plan().is_err(), "{path}");
        }
        t.manifest("11.22.0", ", \"files\": [\"UI/нет.yaml\"]");
        assert!(t.plan().unwrap_err().contains("нет файлов из списка"));
        // Список короче папки — ставится только он.
        t.put("mod/UI/C.yaml", b"c: 1");
        t.manifest("11.22.0", ", \"files\": [\"Data\\\\UI\\\\A.yaml.dvpl\"]");
        let p = t.plan().unwrap();
        assert_eq!((p.files.len(), p.warnings.len()), (1, 1));
        // Битый DVPL.
        let mut b = pack(b"c: 1 c: 1 c: 1 c: 1");
        b[0] ^= 0xFF;
        std::fs::remove_file(t.0.join("mod/UI/C.yaml")).unwrap();
        t.put("mod/UI/C.yaml.dvpl", &b);
        t.manifest("11.22.0", "");
        assert!(t.plan().unwrap_err().contains("C.yaml.dvpl"));
        t.put("mod/mod.json", b"{\"name\": \"x\"}");
        assert!(t.plan().unwrap_err().contains("game_version"));
    }
}
