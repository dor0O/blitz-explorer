//! Проверка модов: какие файлы в Data и packs не от разработчиков, к каким модам они относятся
//! и что с ними не так. Только чтение.
//!
//! С чем сверяется (см. `blitz_formats::official`): Data — со списком файлов Steam (размер, а у
//! файлов с необычной датой и SHA-1), packs — с таблицей игры. Без списка Steam остаются имена и даты.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use blitz_formats::dump::Kind;
use blitz_formats::vfs::RootKind;
use blitz_formats::{dump, dvpl, keydiff, official, picture, sc2, sprite, texture, util, vfs, wwise};

use crate::jobs::par_map;
use crate::mods::{self, Game, Version};

/// Файлы одного мода обычно записаны в одно время; перерыв в 6 часов — уже другой мод.
const GAP: f64 = 6.0 * 3600.0;
/// Столько файлов с одной датой — это установка или обновление игры, а не мод.
const BIG: usize = 1000;

struct OnDisk {
    rel: String,
    path: PathBuf,
    size: u64,
    time: f64,
}

fn walk(root: &Path) -> Vec<OnDisk> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel)) = stack.pop() {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let rel = format!("{rel}{}", e.file_name().to_string_lossy());
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() {
                stack.push((e.path(), rel + "/"));
            } else {
                out.push(OnDisk { rel, path: e.path(), size: m.len(), time: mods::seconds(m.modified()) });
            }
        }
    }
    out
}

/// Почему файл считается чужим.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// Такого файла у разработчиков нет.
    Extra,
    /// Другой размер (в скобках — официальный).
    Size(u64),
    /// Тот же размер, другое содержимое.
    Content,
    /// Лежит в packs и перекрывает файл из Data, хотя игра его туда не кладёт.
    Over,
    /// Официального списка нет, но дата не такая, как у остальных файлов игры.
    Date,
    /// Поставлен этой программой.
    Installed,
}

impl Why {
    pub fn text(self) -> String {
        match self {
            Why::Extra => "нет у разработчиков".into(),
            Why::Size(n) => format!("размер другой, официальный {n}"),
            Why::Content => "содержимое другое".into(),
            Why::Over => "перекрывает файл из Data".into(),
            Why::Date => "необычная дата".into(),
            Why::Installed => "поставлен менеджером модов".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Alien {
    /// Путь внутри Data или packs, как на диске.
    pub rel: String,
    pub path: PathBuf,
    pub size: u64,
    pub time: f64,
    pub why: Why,
    /// Что в файле сломано или подозрительно.
    pub problems: Vec<String>,
    /// Конфиг или сцена старше установленной версии игры.
    pub outdated: bool,
}

#[derive(Debug, Clone)]
pub struct Group {
    pub title: String,
    pub root: RootKind,
    pub files: Vec<Alien>,
    /// Строка о моде из файла «прочти меня».
    pub about: Option<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Default)]
pub struct Report {
    pub game: Option<Version>,
    pub data_files: usize,
    pub pack_files: usize,
    pub groups: Vec<Group>,
    /// Официальные файлы, которых нет на диске.
    pub missing: Vec<String>,
    /// С чем удалось и не удалось сверить.
    pub notes: Vec<String>,
}

/// Номера групп по времени: новая начинается после перерыва в `GAP`.
fn by_time(times: &[f64]) -> Vec<Vec<usize>> {
    let mut order: Vec<usize> = (0..times.len()).collect();
    order.sort_by(|&a, &b| times[a].total_cmp(&times[b]));
    let mut out: Vec<Vec<usize>> = Vec::new();
    for i in order {
        match out.last_mut() {
            Some(g) if times[i] - times[*g.last().unwrap()] <= GAP => g.push(i),
            _ => out.push(vec![i]),
        }
    }
    out
}

fn alien(f: OnDisk, why: Why) -> Alien {
    Alien { rel: f.rel, path: f.path, size: f.size, time: f.time, why, problems: Vec::new(), outdated: false }
}

/// Чужие файлы в Data.
fn check_data(dir: &Path, files: Vec<OnDisk>, names: Option<&HashSet<String>>, deep: bool, r: &mut Report, progress: &(dyn Fn(&str) + Sync)) -> Vec<Alien> {
    let mut out = Vec::new();
    let mut same = Vec::new();
    match official::read_steam_list(dir) {
        Ok(mut list) => {
            for f in files {
                match list.remove(&f.rel.to_lowercase()) {
                    None => out.push(alien(f, Why::Extra)),
                    Some(o) if o.size != f.size => out.push(alien(f, Why::Size(o.size))),
                    Some(o) => same.push((f, o.sha1)),
                }
            }
            r.missing = list.into_keys().collect();
            r.missing.sort();
            // Размер совпал. Большие группы по дате — сама игра; остальное сверяется по SHA-1.
            let times: Vec<f64> = same.iter().map(|s| s.0.time).collect();
            let trusted: HashSet<usize> = if deep { HashSet::new() } else { by_time(&times).into_iter().filter(|g| g.len() >= BIG).flatten().collect() };
            let hash: Vec<_> = same.into_iter().enumerate().filter(|(i, _)| !trusted.contains(i)).map(|(_, s)| s).collect();
            r.notes.push(format!("Data: сверено со списком файлов Steam — размеры всех файлов, содержимое у {}", if deep { "всех".to_string() } else { format!("{} с необычной датой", hash.len()) }));
            if !hash.is_empty() {
                progress(&format!("Сверяю содержимое файлов: {}…", hash.len()));
            }
            out.extend(par_map(hash, |(f, sha)| (official::sha1_file(&f.path).is_ok_and(|s| s != sha)).then(|| alien(f, Why::Content))).into_iter().flatten());
        }
        Err(e) => {
            r.notes.push(format!("Data: официального списка Steam нет ({e}). Чужие файлы определены по {}датам — возможны ошибки", if names.is_some() { "именам и " } else { "" }));
            for f in files {
                match names {
                    Some(n) if !n.contains(&official::key(&f.rel)) => out.push(alien(f, Why::Extra)),
                    _ => same.push((f, [0; 20])),
                }
            }
            let times: Vec<f64> = same.iter().map(|s| s.0.time).collect();
            let groups = by_time(&times);
            // Если больших групп нет вовсе, даты ни о чём не говорят (например, папку скопировали).
            if groups.iter().any(|g| g.len() >= BIG) {
                let odd: HashSet<usize> = groups.into_iter().filter(|g| g.len() < BIG).flatten().collect();
                out.extend(same.into_iter().enumerate().filter(|(i, _)| odd.contains(i)).map(|(_, s)| alien(s.0, Why::Date)));
            }
        }
    }
    out
}

/// Размер тела и CRC из подвала DVPL (последние 20 байт).
fn footer_of(p: &Path) -> Option<dvpl::Footer> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = std::fs::File::open(p).ok()?;
    f.seek(SeekFrom::End(-20)).ok()?;
    let mut b = [0u8; 20];
    f.read_exact(&mut b).ok()?;
    dvpl::parse_footer(&b).ok()
}

/// Чужие файлы в packs.
fn check_packs(files: Vec<OnDisk>, list: &HashMap<String, official::PackFile>, deep: bool) -> Vec<Alien> {
    // Служебные файлы игры лежат в корне и не упакованы.
    let files: Vec<OnDisk> = files.into_iter().filter(|f| f.rel.contains('/') || f.rel.to_lowercase().ends_with(".dvpl")).collect();
    par_map(files, |f| {
        let why = match list.get(&official::key(&f.rel)) {
            None => Why::Extra,
            Some(o) if o.size == 0 => Why::Over,
            Some(o) if o.size as u64 + 20 != f.size => Why::Size(o.size as u64 + 20),
            Some(o) => {
                let crc = if deep { std::fs::read(&f.path).ok().map(|b| crc32fast::hash(&b[..b.len().saturating_sub(20)])) } else { footer_of(&f.path).map(|x| x.crc32) };
                if crc == Some(o.crc) {
                    return None;
                }
                Why::Content
            }
        };
        Some(alien(f, why))
    })
    .into_iter()
    .flatten()
    .collect()
}

/// Все имена, на которые может сослаться файл: то, что лежит на диске, и официальный список.
pub struct Names {
    files: HashSet<String>,
    stems: HashSet<String>,
    dirs: HashSet<String>,
}

/// «Gfx/UI/Icon@2x.packed.webp» → «gfx/ui/icon»: у картинки много вариантов под разные экраны.
fn stem(key: &str) -> String {
    let (dir, name) = key.rsplit_once('/').unwrap_or(("", key));
    let name = name.split('.').next().unwrap_or(name);
    format!("{dir}/{}", name.split('@').next().unwrap_or(name))
}

impl Names {
    pub fn new(keys: impl Iterator<Item = String>) -> Names {
        let mut n = Names { files: HashSet::new(), stems: HashSet::new(), dirs: HashSet::new() };
        for k in keys {
            let mut d = vfs::parent_dir(&k);
            while !d.is_empty() && n.dirs.insert(d.to_string()) {
                d = vfs::parent_dir(d);
            }
            n.stems.insert(stem(&k));
            n.files.insert(k);
        }
        n
    }

    /// Есть ли в игре то, на что ссылается `~res:/…`. Картинки игра ищет по имени без расширения.
    fn has(&self, reference: &str) -> bool {
        let k = vfs::normalize(reference).to_lowercase();
        k.is_empty() || self.files.contains(&k) || (matches!(vfs::ext_of(&k).as_str(), "" | "psd" | "png" | "tex" | "txt" | "webp" | "dds" | "pvr" | "jpg") && (self.stems.contains(&stem(&k)) || self.dirs.contains(&k)))
    }
}

/// Ссылки «~res:/…» в значении. Собираемые на ходу («~res:/Gfx/» + имя, «icon_» + номер, «{0}», «%s»)
/// пропускаются.
fn references(value: &str) -> Vec<&str> {
    let mut out = Vec::new();
    // Значение целиком — путь: в нём могут быть пробелы. Иначе это выражение, пробел — граница.
    let whole = value.trim_start().starts_with("~res:") && !value.contains(['"', '\'', '(', '+', ';', ',']);
    for (i, _) in value.match_indices("~res:/") {
        let rest = &value[i..];
        let end = rest.find(|c: char| "\"';,()[]<>|\\\r\n\t".contains(c) || (!whole && c == ' ')).unwrap_or(rest.len());
        let (r, after) = (rest[..end].trim_end(), rest[end..].trim_start_matches(['"', '\'', '\\', ' ']));
        if r.len() > 6 && !r.ends_with(['/', '_', '-']) && !r.contains(['{', '}', '%', '$', '*']) && !after.starts_with('+') {
            out.push(r);
        }
    }
    out
}

/// Что не так с содержимым файла.
pub fn problems_of(rel: &str, l: &vfs::Loaded, names: &Names, bank_version: Option<u32>) -> Vec<String> {
    if let Some(e) = &l.error {
        return vec![format!("битый файл: {e}")];
    }
    let mut out = Vec::new();
    if let Some(i) = &l.dvpl {
        if !i.intact() {
            out.push(format!("битый DVPL: {}", i.warnings.join("; ")));
        }
        if matches!(i.footer.compression, dvpl::Compression::Unknown(_)) {
            out.push(format!("необычная упаковка DVPL: тип {}, у файлов самой игры такого не бывает", i.footer.compression.as_u32()));
        }
    } else if rel.to_lowercase().ends_with(".dvpl") {
        out.push("битый DVPL: нет подвала".into());
    }
    let kind = dump::detect(rel, &l.data);
    let ext = vfs::ext_of(rel);
    let bad = |e: String| format!("не читается: {e}");
    match kind {
        Kind::Text | Kind::Sprite | Kind::KeyedArchive => {
            let tree = match keydiff::parse(rel, &l.data, kind) {
                Some(Ok(t)) => t,
                Some(Err(e)) => {
                    out.push(bad(e));
                    keydiff::from_lines(&util::decode_text(&l.data))
                }
                None => return out,
            };
            let mut lost: BTreeSet<&str> = BTreeSet::new();
            tree.leaves(&mut |v| lost.extend(references(v).into_iter().filter(|r| !names.has(r))));
            out.extend(lost.into_iter().map(|r| format!("ссылка на несуществующий файл {r}")));
        }
        Kind::Sc2 => out.extend(sc2::parse(&l.data).err().map(|e| bad(e.to_string()))),
        Kind::Texture => {
            let r = texture::parse(&l.data).and_then(|i| picture::decode_surface(&l.data, &i, i.surfaces.last().ok_or_else(|| util::FormatError::invalid("нет поверхностей"))?));
            out.extend(r.err().map(|e| bad(e.to_string())));
        }
        Kind::Image => out.extend(picture::decode_image(&l.data, &ext).err().map(|e| bad(e.to_string()))),
        Kind::Bnk => match (wwise::parse_bnk(&l.data), bank_version) {
            (Err(e), _) => out.push(bad(e.to_string())),
            (Ok(b), Some(v)) if b.version != v => out.push(format!("звуковой банк версии {}, а у игры {v} — звуки не заработают", b.version)),
            _ => {}
        },
        Kind::Binary if matches!(ext.as_str(), "yaml" | "xml" | "json" | "ka" | "sc2" | "dds" | "pvr" | "webp" | "png" | "bnk") => {
            out.push(format!("не читается: содержимое не похоже на .{ext}"));
        }
        _ => {}
    }
    if kind == Kind::Sprite {
        if let Ok(s) = sprite::parse(&util::decode_text(&l.data)) {
            let dir = vfs::parent_dir(rel);
            for t in s.textures.iter().filter(|t| !names.has(&vfs::join(dir, t))) {
                out.push(format!("рядом нет картинки {t}"));
            }
        }
    }
    out
}

/// О чём файл — по папке, в которой он лежит.
fn topic(rel: &str) -> &'static str {
    const TOPICS: [(&str, &str); 24] = [
        ("3d/maps/hangar", "ангар"),
        ("3d/maps/forblitz_hangar", "ангар"),
        ("3d/maps/", "карты"),
        ("3d/tanks/", "танки"),
        ("3d/fx", "эффекты"),
        ("3d/", "3D-объекты"),
        ("wwisesound/", "звуки"),
        ("crew_voices", "звуки"),
        ("sounds.yaml", "звуки"),
        ("gfx/ui/battleloadingscreen", "экран загрузки боя"),
        ("gfx/ui/screens/battle", "боевой интерфейс"),
        ("gfx/battle", "боевой интерфейс"),
        ("ui/screens/battle", "боевой интерфейс"),
        ("ui/screens/common/battle", "боевой интерфейс"),
        ("ui/styles/battle", "боевой интерфейс"),
        ("gfx/", "интерфейс"),
        ("ui/", "интерфейс"),
        ("configs/techtree", "дерево развития"),
        ("configs/", "настройки игры"),
        ("xml/", "параметры техники"),
        ("strings/", "тексты"),
        ("fonts/", "шрифты"),
        ("materials", "материалы"),
        ("camouflages", "камуфляжи"),
    ];
    let low = rel.to_lowercase();
    TOPICS.iter().find(|t| low.starts_with(t.0)).map(|t| t.1).unwrap_or("прочее")
}

/// Описания модов кладут рядом: имя файла, строка о моде и версия игры, если она названа.
fn readme(files: &[Alien]) -> (Option<String>, Option<(String, Version)>) {
    let (mut about, mut version) = (None, None);
    for f in files.iter().filter(|f| !f.rel.contains('/') && matches!(vfs::ext_of(&f.rel).as_str(), "txt" | "md") && f.size < 1 << 20) {
        let Ok(l) = vfs::load(&f.path) else { continue };
        let text = util::decode_text(&l.data);
        let line = |test: &dyn Fn(&str) -> bool| text.lines().map(|s| s.trim_matches(|c: char| !c.is_alphanumeric() && !"@.!()".contains(c))).find(|s| !s.contains("://") && test(&s.to_lowercase())).map(|s| s.to_string());
        let named = |s: &str| s.contains("created by") || s.contains("author") || s.contains("автор");
        let any = |s: &str| ["modpack", "модпак", "mod ", "мод "].iter().any(|w| s.contains(w));
        if let Some(s) = line(&named).or_else(|| line(&any)) {
            let short: String = s.chars().take(140).collect();
            about.get_or_insert(format!("{}: «{short}{}»", f.rel, if s.chars().count() > 140 { "…" } else { "" }));
        }
        // «For WoTB version: 11.21.x» — число сразу после слова «version» или «версия».
        let low = text.to_lowercase();
        for word in ["version", "верси", "патч", "update"] {
            for (i, _) in low.match_indices(word) {
                let tail: String = low[i + word.len()..].chars().take(24).skip_while(|c| !c.is_ascii_digit()).collect();
                if let Some(v) = Version::parse(&tail).filter(|v| v.major >= 2 && v.minor < 100) {
                    version.get_or_insert((f.rel.clone(), v));
                }
            }
        }
    }
    (about, version)
}

pub fn check(game: &Game, deep: bool, progress: &(dyn Fn(&str) + Sync)) -> Result<Report, String> {
    let mut r = Report { game: game.version, ..Default::default() };
    progress("Читаю список файлов…");
    let data = game.data.as_deref().map(walk).unwrap_or_default();
    let packs = walk(&game.packs);
    (r.data_files, r.pack_files) = (data.len(), packs.len());
    let pack_list = official::read_pack_list(&game.packs);
    // Время установки версии: всё, что старше, делалось под прежнюю.
    let game_time = data.iter().find(|f| f.rel.eq_ignore_ascii_case("version.txt.dvpl") || f.rel.eq_ignore_ascii_case("version.txt")).map(|f| f.time);
    // Версия звуковых банков самой игры.
    let mut banks: BTreeMap<u32, usize> = BTreeMap::new();
    for f in data.iter().filter(|f| vfs::ext_of(&f.rel) == "bnk").take(400).step_by(8) {
        if let Some(b) = dvpl::read_prefix(&f.path, 64).ok().filter(|b| wwise::is_bnk(&b.0) && b.0.len() >= 12) {
            *banks.entry(u32::from_le_bytes(b.0[8..12].try_into().unwrap())).or_default() += 1;
        }
    }
    let bank_version = banks.into_iter().max_by_key(|b| b.1).map(|b| b.0);

    let disk = data.iter().chain(&packs).map(|f| official::key(&f.rel));
    let listed = pack_list.iter().flat_map(|l| l.0.keys().cloned());
    let names = Names::new(disk.chain(listed));
    let official_names: Option<HashSet<String>> = pack_list.as_ref().ok().map(|l| l.0.keys().cloned().collect());

    // Моды, поставленные этой программой, известны по журналам.
    let installed = mods::list(game);
    let owner: HashMap<String, usize> = installed.iter().enumerate().flat_map(|(i, m)| m.files.iter().map(move |f| (f.rel.to_lowercase(), i))).collect();

    let mut found: Vec<(RootKind, Vec<Alien>)> = Vec::new();
    match &game.data {
        Some(d) => found.push((RootKind::Data, check_data(d, data, official_names.as_ref(), deep, &mut r, progress))),
        None => r.notes.push("Папка Data не найдена — проверена только packs".into()),
    }
    match &pack_list {
        Ok((list, source)) => {
            r.notes.push(format!("packs: сверено с официальным списком ({source}) — {}", if deep { "содержимое всех файлов" } else { "размеры и контрольные суммы" }));
            found.push((RootKind::Packs, check_packs(packs, list, deep)));
        }
        Err(e) => {
            r.notes.push(format!("packs: официального списка нет ({e}) — видны только моды, поставленные этой программой"));
            found.push((RootKind::Packs, packs.into_iter().filter(|f| owner.contains_key(&f.rel.to_lowercase())).map(|f| alien(f, Why::Installed)).collect()));
        }
    }

    let total: usize = found.iter().map(|f| f.1.len()).sum();
    progress(&format!("Проверяю чужие файлы: {total}…"));
    let mut own: BTreeMap<usize, Vec<Alien>> = BTreeMap::new();
    let mut groups: Vec<(RootKind, Vec<Alien>)> = Vec::new();
    for (root, files) in found {
        let files = par_map(files, |mut f| {
            let ext = vfs::ext_of(&f.rel);
            f.outdated = matches!(ext.as_str(), "yaml" | "xml" | "json" | "ka" | "sc2" | "actions") && game_time.is_some_and(|t| f.time < t);
            // Описания и прочее, что игра не читает, не разбирается.
            if f.rel.contains('/') || f.rel.to_lowercase().ends_with(".dvpl") {
                f.problems = match crate::jobs::guarded(|| vfs::load(&f.path).map_err(|e| e.to_string())) {
                    Ok(l) => crate::jobs::guarded(|| Ok(problems_of(&f.rel, &l, &names, bank_version))).unwrap_or_else(|e| vec![e]),
                    Err(e) => vec![format!("не открывается: {e}")],
                };
            }
            f
        });
        let mut rest = Vec::new();
        for f in files {
            match owner.get(&f.rel.to_lowercase()).filter(|_| root == RootKind::Packs) {
                Some(&i) => own.entry(i).or_default().push(Alien { why: Why::Installed, ..f }),
                None => rest.push(f),
            }
        }
        let times: Vec<f64> = rest.iter().map(|f| f.time).collect();
        let mut slots: Vec<Option<Alien>> = rest.into_iter().map(Some).collect();
        for g in by_time(&times) {
            groups.push((root, g.into_iter().filter_map(|i| slots[i].take()).collect()));
        }
    }
    for (i, files) in own {
        let m = &installed[i];
        r.groups.push(Group { title: format!("Мод «{}», установлен менеджером {}", m.info.name, mods::date_text(m.installed_at)), root: RootKind::Packs, files, about: None, warnings: m.problems(game.version) });
    }
    for (root, mut files) in groups {
        files.sort_by(|a, b| a.rel.to_lowercase().cmp(&b.rel.to_lowercase()));
        let mut topics: BTreeMap<&str, usize> = BTreeMap::new();
        for f in files.iter().filter(|f| f.rel.contains('/') || f.rel.to_lowercase().ends_with(".dvpl")) {
            *topics.entry(topic(&f.rel)).or_default() += 1;
        }
        let mut topics: Vec<_> = topics.into_iter().collect();
        topics.sort_by_key(|t| std::cmp::Reverse(t.1));
        let what = topics.iter().take(3).map(|t| t.0).collect::<Vec<_>>().join(", ");
        let last = files.iter().map(|f| f.time).fold(0.0, f64::max);
        let (about, made_for) = readme(&files);
        let mut warnings = Vec::new();
        if let (Some((file, v)), Some(g)) = (made_for, game.version) {
            if (v.major, v.minor) != (g.major, g.minor) {
                warnings.push(format!("устарел: по {file} мод сделан под {}.{}, а игра {}.{}", v.major, v.minor, g.major, g.minor));
            }
        }
        let old = files.iter().filter(|f| f.outdated).count();
        if old > 0 {
            warnings.push(format!("настроек и сцен старше установленной версии игры: {old} — поищите обновление мода"));
        }
        r.groups.push(Group { title: format!("{} · {what}", mods::date_text(last)), root, files, about, warnings });
    }
    Ok(r)
}

impl Report {
    /// Отчёт текстом. `all` — перечислить каждый файл.
    pub fn text(&self, all: bool) -> String {
        use std::fmt::Write;
        let mut o = String::new();
        let game = self.game.map(|v| v.to_string()).unwrap_or_else(|| "неизвестна".into());
        let _ = writeln!(o, "Версия игры: {game}. Файлов: Data — {}, packs — {}.", self.data_files, self.pack_files);
        for n in &self.notes {
            let _ = writeln!(o, "{n}.");
        }
        let count = |f: &dyn Fn(&Alien) -> bool| self.groups.iter().flat_map(|g| &g.files).filter(|a| f(a)).count();
        let _ = writeln!(o, "\nЧужих файлов: {} (групп — {}). Подозрительных: {}. Устаревших: {}.", count(&|_| true), self.groups.len(), count(&|a| !a.problems.is_empty()), count(&|a| a.outdated));
        if !self.missing.is_empty() {
            let some = self.missing.iter().take(if all { usize::MAX } else { 5 }).cloned().collect::<Vec<_>>();
            let _ = writeln!(o, "⚠ Не хватает официальных файлов: {} ({}{})", self.missing.len(), some.join(", "), if some.len() < self.missing.len() { ", …" } else { "" });
        }
        for (i, g) in self.groups.iter().enumerate() {
            let size: u64 = g.files.iter().map(|f| f.size).sum();
            let _ = writeln!(o, "\n{}. {} — {}, файлов: {}, {}", i + 1, g.title, g.root.label(), g.files.len(), util::human_size(size));
            if let Some(a) = &g.about {
                let _ = writeln!(o, "   {a}");
            }
            for w in &g.warnings {
                let _ = writeln!(o, "   ⚠ {w}");
            }
            if all {
                for f in &g.files {
                    let _ = writeln!(o, "   {} ({}{})", f.rel, f.why.text(), if f.outdated { ", старше версии игры" } else { "" });
                    for p in &f.problems {
                        let _ = writeln!(o, "      ⚠ {p}");
                    }
                }
                continue;
            }
            // Кратко: папки с числом файлов, затем только файлы с проблемами.
            let mut dirs: BTreeMap<String, Vec<&str>> = BTreeMap::new();
            for f in &g.files {
                let dir: Vec<&str> = vfs::parent_dir(&f.rel).split('/').take(3).collect();
                dirs.entry(dir.join("/")).or_default().push(&f.rel);
            }
            let mut dirs: Vec<_> = dirs.into_iter().collect();
            dirs.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
            for (d, files) in dirs.iter().take(6) {
                match files.as_slice() {
                    [one] => o += &format!("   {one}\n"),
                    // В самой папке Data лежат описания и общие настройки — показываем по именам.
                    many if d.is_empty() => many.iter().take(5).for_each(|f| o += &format!("   {f}\n")),
                    many => o += &format!("   {d}/… ×{}\n", many.len()),
                }
            }
            if dirs.len() > 6 {
                let _ = writeln!(o, "   … и ещё {}", dirs[6..].iter().map(|d| d.1.len()).sum::<usize>());
            }
            for f in g.files.iter().filter(|f| !f.problems.is_empty()).take(20) {
                let _ = writeln!(o, "   ⚠ {}", f.rel);
                for p in f.problems.iter().take(5) {
                    let _ = writeln!(o, "      {p}");
                }
                if f.problems.len() > 5 {
                    let _ = writeln!(o, "      … и ещё {}", f.problems.len() - 5);
                }
            }
            let bad = g.files.iter().filter(|f| !f.problems.is_empty()).count();
            if bad > 20 {
                let _ = writeln!(o, "   … и ещё подозрительных файлов: {}", bad - 20);
            }
        }
        if !all && !self.groups.is_empty() {
            let _ = writeln!(o, "\nВсе файлы по именам: check-mods --files");
        }
        o
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitz_formats::testdata::{pack_table, steam_manifest};

    struct Tmp(PathBuf);

    impl Tmp {
        /// Записать файл с датой: столько-то дней от 1 января 2026 года.
        fn put(&self, rel: &str, bytes: &[u8], day: u64) {
            let p = self.0.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, bytes).unwrap();
            let t = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1767268800 + day * 86400);
            std::fs::File::options().write(true).open(&p).unwrap().set_modified(t).unwrap();
        }
    }

    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn pack(b: &[u8]) -> Vec<u8> {
        dvpl::encode(b, dvpl::Compression::Lz4Hc).unwrap()
    }

    fn sha(b: &[u8]) -> [u8; 20] {
        let p = std::env::temp_dir().join(format!("blitz-sha-{}-{:?}", std::process::id(), std::thread::current().id()));
        std::fs::write(&p, b).unwrap();
        let s = official::sha1_file(&p).unwrap();
        let _ = std::fs::remove_file(p);
        s
    }

    #[test]
    fn finds_and_groups_foreign_files() {
        let t = Tmp(std::env::temp_dir().join(format!("blitz-check-{}", std::process::id())));
        let _ = std::fs::remove_dir_all(&t.0);
        let data = "steamapps/common/World of Tanks Blitz/Data";
        let own = [("UI/A.yaml.dvpl", pack(b"a: 1")), ("UI/B.yaml.dvpl", pack(b"b: 1")), ("UI/C.yaml.dvpl", pack(b"c: 1")), ("Gfx/icon.packed.webp.dvpl", pack(b"x")), ("version.txt.dvpl", pack(b"11.22.0.1_1 release"))];
        let mut listed: Vec<(String, u64, [u8; 20])> = own.iter().map(|(n, b)| (format!("Data\\{}", n.replace('/', "\\")), b.len() as u64, sha(b))).collect();
        listed.push(("Data\\UI\\Gone.yaml.dvpl".into(), 5, [0; 20]));
        let refs: Vec<(&str, u64, [u8; 20])> = listed.iter().map(|l| (l.0.as_str(), l.1, l.2)).collect();
        t.put("depotcache/444202_703.manifest", &steam_manifest(&refs), 300);
        t.put("steamapps/appmanifest_444200.acf", b"\"AppState\"\n{\n\"InstalledDepots\"\n{\n\"444202\"\n{\n\"manifest\" \"703\"\n}\n}\n}\n", 300);
        for (n, b) in &own {
            t.put(&format!("{data}/{n}"), b, 300);
        }
        // Мод 1 (июнь): другой размер, лишний файл с битой ссылкой, описание с версией игры.
        t.put(&format!("{data}/UI/A.yaml.dvpl"), &pack(b"a: 1\nicon: ~res:/Gfx/Icon.psd\nnext: 2"), 150);
        t.put(&format!("{data}/UI/New.yaml.dvpl"), &pack(b"styles: \"~res:/_ModpackModsSettings.yaml;~res:/UI/B.yaml\"\nsum: \"'~res:/Gfx/' + name\""), 150);
        t.put(&format!("{data}/README.txt"), b"This mod was created by Somebody\nFor WoTB version: 11.21.x", 150);
        // Мод 2 (сентябрь): тот же размер, другое содержимое; и испорченный файл.
        t.put(&format!("{data}/UI/B.yaml.dvpl"), &pack(b"b: 2"), 250);
        let mut broken = pack(b"c: 1");
        broken[0] ^= 0x55;
        t.put(&format!("{data}/UI/C.yaml.dvpl"), &broken, 250);
        // packs: официальный файл, испорченный официальный, перекрывающий Data и посторонний.
        let (good, bad) = (pack(b"good: 1"), pack(b"bad: 1"));
        let entry = |b: &[u8]| (b.len() as u32 - 20, crc32fast::hash(&b[..b.len() - 20]));
        let ((gs, gc), (bs, bc)) = (entry(&good), entry(&bad));
        let (footer, table) = pack_table(&[("UI/Good.yaml", gs, gc), ("UI/Bad.yaml", bs, bc), ("UI/A.yaml", 0, 0)]);
        t.put("packs/local_copy_server_footer.footer", &footer, 300);
        t.put("packs/local_copy_server_file_table.block", &table, 300);
        t.put("packs/UI/Good.yaml.dvpl", &good, 300);
        t.put("packs/UI/Bad.yaml.dvpl", &pack(b"bad: 2"), 320);
        t.put("packs/UI/A.yaml.dvpl", &pack(b"a: 9"), 320);
        t.put("packs/3d/X.yaml.dvpl", &pack(b"x: 9"), 320);

        let game = Game::new(Some(t.0.join(data)), t.0.join("packs"), t.0.join("store")).unwrap();
        let r = check(&game, false, &|_| {}).unwrap();
        let seen: Vec<Vec<(&str, Why)>> = r.groups.iter().map(|g| g.files.iter().map(|f| (f.rel.as_str(), f.why)).collect()).collect();
        assert_eq!(
            seen,
            [
                vec![("README.txt", Why::Extra), ("UI/A.yaml.dvpl", Why::Size(own[0].1.len() as u64)), ("UI/New.yaml.dvpl", Why::Extra)],
                vec![("UI/B.yaml.dvpl", Why::Content), ("UI/C.yaml.dvpl", Why::Content)],
                vec![("3d/X.yaml.dvpl", Why::Extra), ("UI/A.yaml.dvpl", Why::Over), ("UI/Bad.yaml.dvpl", Why::Content)],
            ]
        );
        assert_eq!(r.missing, ["ui/gone.yaml.dvpl"]);
        let g = &r.groups[0];
        assert!(g.title.contains(".2026") && g.about.as_ref().unwrap().contains("created by Somebody"), "{g:?}");
        assert!(g.warnings[0].contains("11.21, а игра 11.22") && g.warnings[1].contains("старше установленной версии игры: 2"), "{:?}", g.warnings);
        assert_eq!(g.files[1].problems, Vec::<String>::new(), "Icon.psd — это icon.packed.webp");
        assert_eq!(g.files[2].problems, ["ссылка на несуществующий файл ~res:/_ModpackModsSettings.yaml"]);
        assert!(r.groups[1].files[1].problems[0].contains("битый"));
        assert!(r.groups[2].files.iter().all(|f| f.problems.is_empty() && !f.outdated));
        let text = r.text(false);
        assert!(text.contains("Чужих файлов: 8 (групп — 3). Подозрительных: 2. Устаревших: 4.") && text.contains("_ModpackModsSettings.yaml"), "{text}");
        assert!(r.text(true).contains("UI/B.yaml.dvpl (содержимое другое, старше версии игры)"));
    }

    #[test]
    fn references_in_values() {
        assert_eq!(references("~res:/Gfx/My Icons/a b.psd"), ["~res:/Gfx/My Icons/a b.psd"]);
        assert_eq!(references("~res:/UI/a.yaml;~res:/UI/b.yaml"), ["~res:/UI/a.yaml", "~res:/UI/b.yaml"]);
        assert_eq!(references("isA ? \"~res:/Gfx/x\" : '~res:/Gfx/y_' + n"), ["~res:/Gfx/x"]);
        assert_eq!(references("when a -> \"~res:/Gfx/\" + b, ~res:/Gfx/{0}.psd ~res:/Gfx/%s"), Vec::<&str>::new());
    }
}
