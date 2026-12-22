//! Единое дерево файлов игры: Data + packs. Файл из packs перекрывает файл из Data
//! с тем же путём, как в игре. Имена «x.ext.dvpl» показываются как «x.ext».
//! Здесь только чтение каталогов; файлы открываются только на чтение.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::dvpl;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RootKind {
    Data,
    Packs,
}

impl RootKind {
    pub fn label(self) -> &'static str {
        match self {
            RootKind::Data => "Data",
            RootKind::Packs => "packs",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Root {
    pub kind: RootKind,
    pub path: PathBuf,
}

#[derive(Debug, Clone)]
pub struct Source {
    pub root: usize,
    pub path: PathBuf,
    pub dvpl: bool,
    pub disk_size: u64,
}

#[derive(Debug, Clone)]
pub struct VEntry {
    /// Путь внутри Data с «/», без «.dvpl».
    pub logical: String,
    /// Источники; первый — тот, что использует игра.
    pub sources: Vec<Source>,
    pub dir: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Dir {
    pub name: String,
    pub path: String,
    pub parent: Option<usize>,
    pub dirs: Vec<usize>,
    pub files: Vec<usize>,
    pub total_files: usize,
}

#[derive(Default)]
pub struct Vfs {
    pub roots: Vec<Root>,
    pub entries: Vec<VEntry>,
    pub index: HashMap<String, usize>,
    pub dirs: Vec<Dir>,
    pub dir_index: HashMap<String, usize>,
    pub overridden: usize,
    pub only_packs: usize,
    pub scan_errors: Vec<String>,
}

/// Тип файла по имени: последнее расширение без «.dvpl», в нижнем регистре.
pub fn ext_of(name: &str) -> String {
    let n = dvpl::strip_dvpl_suffix(name).unwrap_or(name);
    let file = n.rsplit(['/', '\\']).next().unwrap_or(n);
    match file.rfind('.') {
        Some(i) => file[i + 1..].to_ascii_lowercase(),
        None => String::new(),
    }
}

pub fn file_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

pub fn parent_dir(path: &str) -> &str {
    match path.rfind('/') {
        Some(i) => &path[..i],
        None => "",
    }
}

/// Нормализовать путь: «\» → «/», убрать «~res:/», «./», разрешить «..».
pub fn normalize(path: &str) -> String {
    let mut p = path.trim().replace('\\', "/");
    for pre in ["~res:/", "~res:", "~doc:/"] {
        if p.get(..pre.len()).is_some_and(|s| s.eq_ignore_ascii_case(pre)) {
            p = p[pre.len()..].to_string();
        }
    }
    let mut parts: Vec<&str> = Vec::new();
    for s in p.split('/') {
        match s {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            _ => parts.push(s),
        }
    }
    parts.join("/")
}

pub fn join(base_dir: &str, reference: &str) -> String {
    let r = reference.trim();
    if r.starts_with("~res:") || r.starts_with('/') {
        normalize(r)
    } else if base_dir.is_empty() {
        normalize(r)
    } else {
        normalize(&format!("{base_dir}/{r}"))
    }
}

/// Варианты реальных имён для ссылки на текстуру из материала («images/x.tex»).
pub fn texture_candidates(path: &str) -> Vec<String> {
    let lower = path.to_ascii_lowercase();
    let stem = if lower.ends_with(".tex") { &path[..path.len() - 4] } else { path };
    let mut v = Vec::new();
    if !lower.ends_with(".tex") {
        v.push(path.to_string());
    }
    for suf in [".dx11.dds", ".dds", ".dx11.pvr", ".pvr", ".webp", ".packed.webp", ".png", ".jpg", ".tga", ".tex"] {
        v.push(format!("{stem}{suf}"));
    }
    v
}

impl Vfs {
    /// Просканировать корни. `progress` вызывается с числом найденных файлов.
    pub fn scan(roots: Vec<Root>, progress: &dyn Fn(usize)) -> Vfs {
        let mut v = Vfs { roots, ..Default::default() };
        let mut found: Vec<(String, Source)> = Vec::new();
        for (ri, root) in v.roots.iter().enumerate() {
            let mut stack = vec![(root.path.clone(), String::new())];
            while let Some((dir, rel)) = stack.pop() {
                let rd = match std::fs::read_dir(&dir) {
                    Ok(rd) => rd,
                    Err(e) => {
                        v.scan_errors.push(format!("{}: {e}", dir.display()));
                        continue;
                    }
                };
                for e in rd.flatten() {
                    let name = e.file_name().to_string_lossy().to_string();
                    let ft = match e.file_type() {
                        Ok(t) => t,
                        Err(_) => continue,
                    };
                    let rel_name = if rel.is_empty() { name.clone() } else { format!("{rel}/{name}") };
                    if ft.is_dir() {
                        stack.push((e.path(), rel_name));
                    } else {
                        let size = e.metadata().map(|m| m.len()).unwrap_or(0);
                        let is_dvpl = dvpl::strip_dvpl_suffix(&name).is_some();
                        let logical = if is_dvpl { rel_name[..rel_name.len() - 5].to_string() } else { rel_name };
                        found.push((logical, Source { root: ri, path: e.path(), dvpl: is_dvpl, disk_size: size }));
                        if found.len() % 2048 == 0 {
                            progress(found.len());
                        }
                    }
                }
            }
        }
        progress(found.len());
        // Свести по пути без учёта регистра.
        let mut map: HashMap<String, (String, Vec<Source>)> = HashMap::with_capacity(found.len());
        for (logical, src) in found {
            let key = logical.to_lowercase();
            let e = map.entry(key).or_insert_with(|| (logical.clone(), Vec::new()));
            e.1.push(src);
        }
        let roots = v.roots.clone();
        let mut list: Vec<(String, String, Vec<Source>)> = map
            .into_iter()
            .map(|(k, (logical, mut sources))| {
                // packs раньше Data; внутри корня .dvpl раньше обычного файла.
                sources.sort_by_key(|s| (roots[s.root].kind != RootKind::Packs, !s.dvpl));
                (k, logical, sources)
            })
            .collect();
        list.sort_by(|a, b| a.0.cmp(&b.0));
        v.dirs.push(Dir { name: "Data".into(), ..Default::default() });
        v.dir_index.insert(String::new(), 0);
        for (key, mut logical, sources) in list {
            // Регистр имени — по активному источнику.
            let active = &sources[0];
            let disk_name = active.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let disk_name = if active.dvpl { disk_name[..disk_name.len().saturating_sub(5)].to_string() } else { disk_name };
            if let Some(i) = logical.rfind('/') {
                logical = format!("{}/{}", &logical[..i], disk_name);
            } else {
                logical = disk_name;
            }
            let has_data = sources.iter().any(|s| roots[s.root].kind == RootKind::Data);
            let from_packs = roots[sources[0].root].kind == RootKind::Packs;
            if from_packs && has_data {
                v.overridden += 1;
            } else if from_packs {
                v.only_packs += 1;
            }
            let dir = v.ensure_dir(parent_dir(&logical));
            let idx = v.entries.len();
            v.dirs[dir].files.push(idx);
            v.index.insert(key, idx);
            v.entries.push(VEntry { logical, sources, dir });
        }
        // Счётчики файлов по папкам.
        for i in 0..v.entries.len() {
            let mut d = Some(v.entries[i].dir);
            while let Some(di) = d {
                v.dirs[di].total_files += 1;
                d = v.dirs[di].parent;
            }
        }
        // Папки по имени.
        let names: Vec<String> = v.dirs.iter().map(|d| d.name.to_lowercase()).collect();
        for d in &mut v.dirs {
            d.dirs.sort_by(|a, b| names[*a].cmp(&names[*b]));
        }
        v
    }

    fn ensure_dir(&mut self, path: &str) -> usize {
        let key = path.to_lowercase();
        if let Some(&i) = self.dir_index.get(&key) {
            return i;
        }
        let parent = self.ensure_dir(parent_dir(path));
        let idx = self.dirs.len();
        self.dirs.push(Dir { name: file_name(path).to_string(), path: path.to_string(), parent: Some(parent), ..Default::default() });
        self.dirs[parent].dirs.push(idx);
        self.dir_index.insert(key, idx);
        idx
    }

    pub fn find(&self, logical: &str) -> Option<usize> {
        self.index.get(&normalize(logical).to_lowercase()).copied()
    }

    pub fn is_overridden(&self, i: usize) -> bool {
        let e = &self.entries[i];
        self.roots[e.sources[0].root].kind == RootKind::Packs && e.sources.iter().any(|s| self.roots[s.root].kind == RootKind::Data)
    }

    pub fn is_only_packs(&self, i: usize) -> bool {
        let e = &self.entries[i];
        e.sources.iter().all(|s| self.roots[s.root].kind == RootKind::Packs)
    }

    pub fn root_kind(&self, s: &Source) -> RootKind {
        self.roots[s.root].kind
    }

    /// Найти файл по ссылке относительно папки (или «~res:/» от корня).
    pub fn resolve(&self, base_dir: &str, reference: &str) -> Option<usize> {
        let p = join(base_dir, reference);
        self.find(&p).or_else(|| {
            // Ссылка от корня без «~res:/».
            if !reference.starts_with("~res:") {
                self.find(&normalize(reference))
            } else {
                None
            }
        })
    }

    pub fn resolve_texture(&self, base_dir: &str, reference: &str) -> Option<usize> {
        for c in texture_candidates(reference) {
            if let Some(i) = self.resolve(base_dir, &c) {
                return Some(i);
            }
        }
        None
    }

    /// Логический путь для файла на диске, если он лежит внутри одного из корней.
    pub fn logical_for_disk_path(&self, p: &Path) -> Option<usize> {
        let full = std::fs::canonicalize(p).ok()?;
        for root in &self.roots {
            let Ok(r) = std::fs::canonicalize(&root.path) else { continue };
            if let Ok(rel) = full.strip_prefix(&r) {
                let s = rel.to_string_lossy().replace('\\', "/");
                return self.find(dvpl::strip_dvpl_suffix(&s).unwrap_or(&s));
            }
        }
        None
    }

    /// Путь внутри папок игры? (туда ничего писать нельзя)
    pub fn is_inside_roots(&self, p: &Path) -> bool {
        is_inside_any(p, self.roots.iter().map(|r| r.path.as_path()))
    }
}

/// Лежит ли `p` внутри одной из папок `roots` (с учётом регистра и «..»).
pub fn is_inside_any<'a>(p: &Path, roots: impl Iterator<Item = &'a Path>) -> bool {
    let canon = |x: &Path| -> String {
        let c = std::fs::canonicalize(x).unwrap_or_else(|_| x.to_path_buf());
        let s = c.to_string_lossy().replace('/', "\\").to_lowercase();
        let s = s.trim_start_matches(r"\\?\").trim_end_matches('\\').to_string();
        s + "\\"
    };
    // Относительный путь отсчитывается от текущей папки, а она сама может быть внутри игры.
    let full = std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf());
    // Путь может ещё не существовать — проверяем ближайшего существующего предка.
    let mut probe = lexical_clean(&full);
    while !probe.exists() {
        match probe.parent() {
            Some(pp) if pp != probe => probe = pp.to_path_buf(),
            _ => break,
        }
    }
    let target = canon(&probe);
    roots.into_iter().any(|r| target.starts_with(&canon(r)))
}

/// Найти файл по ссылке на диске (для файлов вне папки игры).
pub fn resolve_on_disk(base_dir: &Path, reference: &str, texture: bool) -> Option<PathBuf> {
    let r = reference.trim().replace('\\', "/");
    let from_root = r.to_ascii_lowercase().starts_with("~res:");
    // Относительную ссылку («../x») не нормализуем: «..» отсчитывается от папки сцены.
    let rel = if from_root { normalize(&r) } else { r.trim_start_matches("./").to_string() };
    let cands = if texture { texture_candidates(&rel) } else { vec![rel] };
    // Подниматься вверх: ссылки «~res:/» отсчитываются от Data.
    let mut dir = Some(base_dir.to_path_buf());
    let mut depth = 0;
    while let Some(d) = dir {
        for c in &cands {
            for name in [format!("{c}.dvpl"), c.clone()] {
                if let Some(p) = find_ci(&d, &name).map(|p| lexical_clean(&p)).filter(|p| p.is_file()) {
                    return Some(p);
                }
            }
        }
        if !reference.starts_with("~res:") || depth > 8 {
            break;
        }
        depth += 1;
        dir = d.parent().map(|x| x.to_path_buf());
    }
    None
}

/// Убрать «.» и «..» из пути, не обращаясь к диску.
pub fn lexical_clean(p: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Номер игры в Steam и имя её папки.
pub const STEAM_APP_ID: &str = "444200";
pub const STEAM_GAME_DIR: &str = "World of Tanks Blitz";

/// Папки Steam на этом компьютере: сам Steam и его библиотеки на других дисках.
pub fn steam_dirs() -> Vec<PathBuf> {
    let mut bases: Vec<PathBuf> = Vec::new();
    if cfg!(windows) {
        for var in ["ProgramFiles(x86)", "ProgramFiles"] {
            bases.extend(std::env::var_os(var).map(|p| PathBuf::from(p).join("Steam")));
        }
        bases.push(PathBuf::from(r"C:\Program Files (x86)\Steam"));
    } else if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for p in [".local/share/Steam", ".steam/steam", ".var/app/com.valvesoftware.Steam/.local/share/Steam"] {
            bases.push(home.join(p));
        }
    }
    let mut out: Vec<PathBuf> = Vec::new();
    for base in bases {
        let vdf = std::fs::read_to_string(base.join("steamapps").join("libraryfolders.vdf")).unwrap_or_default();
        let libs = vdf.lines().filter_map(|l| l.trim().strip_prefix("\"path\"")).map(|p| PathBuf::from(p.trim().trim_matches('"').replace("\\\\", "\\")));
        for p in std::iter::once(base.clone()).chain(libs) {
            if p.is_dir() && !out.contains(&p) {
                out.push(p);
            }
        }
    }
    out
}

/// Поиск папок игры по умолчанию: (Data, packs).
pub fn default_roots() -> (Option<PathBuf>, Option<PathBuf>) {
    let steam = steam_dirs();
    let data = steam.iter().map(|s| s.join("steamapps").join("common").join(STEAM_GAME_DIR).join("Data")).find(|d| d.is_dir());
    let packs = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("wotblitz").join("packs")).filter(|p| p.is_dir())
    } else {
        // Proton: у каждой игры свой «диск C:».
        let inside = "pfx/drive_c/users/steamuser/AppData/Local/wotblitz/packs";
        steam.iter().map(|s| s.join("steamapps/compatdata").join(STEAM_APP_ID).join(inside)).find(|d| d.is_dir())
    };
    (data, packs)
}

/// Путь `p` относительно `root` (без учёта регистра и вида слэшей).
pub fn relative_to(p: &Path, root: &Path) -> Option<PathBuf> {
    let mut it = p.components();
    for r in root.components() {
        let c = it.next()?;
        if c.as_os_str().to_string_lossy().to_lowercase() != r.as_os_str().to_string_lossy().to_lowercase() {
            return None;
        }
    }
    Some(it.as_path().to_path_buf())
}

/// Существующий файл или папка `rel` (через «/») внутри `base` без учёта регистра.
/// В Windows так ищет сама система, в Linux имена приходится сравнивать самим.
pub fn find_ci(base: &Path, rel: &str) -> Option<PathBuf> {
    let direct = base.join(rel);
    if direct.exists() {
        return Some(direct);
    }
    if cfg!(windows) {
        return None;
    }
    let mut cur = base.to_path_buf();
    for part in rel.split('/').filter(|s| !s.is_empty() && *s != ".") {
        if part == ".." {
            cur.pop();
            continue;
        }
        let exact = cur.join(part);
        if exact.exists() {
            cur = exact;
            continue;
        }
        let low = part.to_lowercase();
        cur = std::fs::read_dir(&cur).ok()?.flatten().find(|e| e.file_name().to_string_lossy().to_lowercase() == low)?.path();
    }
    Some(cur)
}

/// Прочитать файл (только чтение) и снять DVPL, если есть.
pub struct Loaded {
    pub data: Vec<u8>,
    pub dvpl: Option<dvpl::DvplInfo>,
    pub disk_size: u64,
    pub error: Option<String>,
}

pub fn load(path: &Path) -> std::io::Result<Loaded> {
    let raw = std::fs::read(path)?;
    let disk_size = raw.len() as u64;
    let named_dvpl = path.to_string_lossy().to_ascii_lowercase().ends_with(".dvpl");
    if dvpl::has_footer(&raw) {
        match dvpl::decode(&raw) {
            Ok((data, info)) => return Ok(Loaded { data, dvpl: Some(info), disk_size, error: None }),
            Err(e) => {
                return Ok(Loaded { data: raw, dvpl: None, disk_size, error: Some(format!("DVPL не распакован: {e}. Показаны сырые байты.")) });
            }
        }
    }
    let error = named_dvpl.then(|| "Имя оканчивается на .dvpl, но подписи DVPL в конце файла нет. Показаны сырые байты.".to_string());
    Ok(Loaded { data: raw, dvpl: None, disk_size, error })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn russian_names_do_not_break_anything() {
        assert_eq!(normalize("Моды/../Танки\\й.txt"), "Танки/й.txt");
        assert_eq!(normalize("~RES:/Gfx/иконка.psd"), "Gfx/иконка.psd");
        let dir = std::env::temp_dir().join(format!("blitz-vfs-ru-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Картинки")).unwrap();
        std::fs::write(dir.join("Картинки/пустой.txt"), b"x").unwrap();
        std::fs::write(dir.join("Картинки/й.yaml.dvpl"), b"x").unwrap();
        let v = Vfs::scan(vec![Root { kind: RootKind::Data, path: dir.clone() }], &|_| {});
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(v.entries.iter().map(|e| e.logical.as_str()).collect::<Vec<_>>(), ["Картинки/й.yaml", "Картинки/пустой.txt"]);
        assert!(v.find("картинки/ПУСТОЙ.txt").is_some());
    }

    #[test]
    fn paths() {
        assert_eq!(normalize("~res:/3d/Tanks/../Maps/x.sc2"), "3d/Maps/x.sc2");
        assert_eq!(join("3d/Tanks/USSR", "images/T-34.tex"), "3d/Tanks/USSR/images/T-34.tex");
        assert_eq!(join("3d/Tanks/USSR", "~res:/3d/a.tex"), "3d/a.tex");
        assert_eq!(ext_of("Gfx/a/texture0.packed.webp.dvpl"), "webp");
        assert_eq!(ext_of("x.sc2"), "sc2");
        assert!(texture_candidates("images/Maus.tex").contains(&"images/Maus.dx11.dds".to_string()));
        assert_eq!(relative_to(Path::new("/Game/data/3d/Maps"), Path::new("/game/Data")), Some(PathBuf::from("3d/Maps")));
        assert_eq!(relative_to(Path::new("/other/3d"), Path::new("/game/Data")), None);
    }

    #[test]
    fn relative_target_counts_from_current_dir() {
        // «unpack x.dvpl out» из папки игры: относительный путь не должен обходить запрет записи.
        let cwd = std::env::current_dir().unwrap();
        for p in ["out", "out/new/x.yaml", "./out", "нет/../out"] {
            assert!(is_inside_any(Path::new(p), [cwd.as_path()].into_iter()), "{p}");
        }
        assert!(!is_inside_any(Path::new("../рядом/x"), [cwd.as_path()].into_iter()));
        assert!(!is_inside_any(&std::env::temp_dir().join("out"), [cwd.as_path()].into_iter()));
    }
}
