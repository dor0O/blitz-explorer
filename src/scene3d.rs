//! Загрузка 3D-сцены — общая для окна и командной строки: сцена SC2, геометрия SCG,
//! ландшафт из карты высот, текстуры материалов (с мипами). Плюс выбор узла лучом.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use blitz_formats::dump::{self, Kind};
use blitz_formats::model::{self, Model};
use blitz_formats::picture::{self, RgbaImage};
use blitz_formats::play::Player;
use blitz_formats::scenario::Scenario;
use blitz_formats::texture;
use blitz_formats::vfs::{self, Vfs};
use blitz_formats::{anim, dvpl, sc2, scg, skeleton};

use crate::jobs;

/// Поиск файлов, на которые ссылается сцена.
pub trait Resolver: Send + Sync {
    /// Найти и прочитать файл; вернуть (имя для показа, данные без DVPL).
    fn load(&self, reference: &str, texture: bool) -> Option<(String, Vec<u8>)>;
}

/// Поиск в общем дереве Data + packs (с перекрытием, как в игре).
pub struct VfsResolver {
    pub vfs: Arc<Vfs>,
    pub dir: String,
}

impl Resolver for VfsResolver {
    fn load(&self, reference: &str, texture: bool) -> Option<(String, Vec<u8>)> {
        let i = if texture { self.vfs.resolve_texture(&self.dir, reference) } else { self.vfs.resolve(&self.dir, reference) }?;
        let e = &self.vfs.entries[i];
        let l = vfs::load(&e.sources.first()?.path).ok()?;
        Some((e.logical.clone(), l.data))
    }
}

/// Поиск рядом с файлом на диске (для файлов вне папки игры и для командной строки).
pub struct DiskResolver {
    pub dir: PathBuf,
}

impl Resolver for DiskResolver {
    fn load(&self, reference: &str, texture: bool) -> Option<(String, Vec<u8>)> {
        let p = vfs::resolve_on_disk(&self.dir, reference, texture)?;
        let l = vfs::load(&p).ok()?;
        Some((p.display().to_string(), l.data))
    }
}

/// Сначала дерево игры, потом диск.
pub struct ChainResolver(pub Vec<Box<dyn Resolver>>);

impl Resolver for ChainResolver {
    fn load(&self, reference: &str, texture: bool) -> Option<(String, Vec<u8>)> {
        self.0.iter().find_map(|r| r.load(reference, texture))
    }
}

/// Папки для поиска файлов сцены без окна: сначала packs (они перекрывают Data), потом рядом с файлом.
pub fn disk_resolver_for(path: &Path) -> ChainResolver {
    let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
    let mut chain: Vec<Box<dyn Resolver>> = Vec::new();
    if let (Some(data), Some(packs)) = vfs::default_roots() {
        if let Some(rel) = vfs::relative_to(&dir, &data) {
            chain.push(Box::new(DiskResolver { dir: packs.join(rel) }));
        }
    }
    chain.push(Box::new(DiskResolver { dir }));
    ChainResolver(chain)
}

/// Текстура для видеокарты: RGBA8, полная цепочка мипов.
pub struct TexImage {
    pub width: u32,
    pub height: u32,
    pub mips: Vec<Vec<u8>>,
    pub name: String,
    /// Размер исходника (до уменьшения).
    pub source_size: (u32, u32),
}

impl TexImage {
    pub fn bytes(&self) -> usize {
        self.mips.iter().map(|m| m.len()).sum()
    }
}

/// Декодировать текстуру/картинку, уменьшив до `limit` по большей стороне.
/// `with_mips` — построить полную цепочку мипов (для видеокарты).
pub fn decode_texture(name: &str, data: &[u8], limit: u32, with_mips: bool) -> Result<TexImage, String> {
    let mut file_mips: Vec<RgbaImage> = Vec::new();
    let source_size;
    match dump::detect(name, data) {
        Kind::Texture => {
            let info = texture::parse(data).map_err(|e| e.to_string())?;
            source_size = (info.width, info.height);
            let mut surfs: Vec<_> = info.surfaces.iter().filter(|s| s.face == 0).collect();
            surfs.sort_by_key(|s| s.mip);
            if surfs.is_empty() {
                return Err("в текстуре нет поверхностей".into());
            }
            let start = surfs.iter().position(|s| s.width.max(s.height) <= limit).unwrap_or(surfs.len() - 1);
            let end = if with_mips { surfs.len() } else { start + 1 };
            for s in &surfs[start..end] {
                match picture::decode_surface(data, &info, s) {
                    Ok(img) => file_mips.push(img),
                    Err(e) if file_mips.is_empty() => return Err(e.to_string()),
                    Err(_) => break,
                }
            }
        }
        _ => {
            let (img, _) = picture::decode_image(data, &vfs::ext_of(name)).map_err(|e| e.to_string())?;
            source_size = (img.width, img.height);
            file_mips.push(img);
        }
    }
    let mut it = file_mips.into_iter();
    let mut first = it.next().ok_or("пустая текстура")?;
    while first.width.max(first.height) > limit.max(1) {
        first = first.half();
    }
    let (width, height) = (first.width, first.height);
    let mut mips = vec![first];
    while with_mips {
        let last = mips.last().unwrap();
        if last.width <= 1 && last.height <= 1 {
            break;
        }
        let (w, h) = ((last.width / 2).max(1), (last.height / 2).max(1));
        let next = match it.next() {
            Some(m) if m.width == w && m.height == h => m,
            _ => last.half(),
        };
        mips.push(next);
    }
    Ok(TexImage { width, height, mips: mips.into_iter().map(|m| m.pixels).collect(), name: name.to_string(), source_size })
}

pub struct LoadedScene {
    pub model: Model,
    /// Текстура альбедо для каждого материала модели.
    pub textures: Vec<Option<Arc<TexImage>>>,
    /// Найденное имя файла текстуры (или причина, почему её нет).
    pub texture_notes: Vec<String>,
    /// Исходный размер текстуры материала.
    pub texture_sizes: Vec<Option<(u32, u32)>>,
    pub warnings: Vec<String>,
    pub scg_name: Option<String>,
    pub texture_limit: u32,
    /// Варианты материалов (раскраски) и выбранный.
    pub config_names: Vec<String>,
    pub config: usize,
    /// Сценарий: действия, анимации, состояния, разрушаемость.
    pub scenario: Scenario,
}

impl LoadedScene {
    /// Видимость от состояний переключателей, как при загрузке карты в игре.
    pub fn initial_state_vis(&self) -> Option<Vec<i8>> {
        (!self.scenario.is_empty()).then(|| Player::new(&self.model, &self.scenario).vis)
    }
}

/// Имя файла без пути и без «.dvpl».
pub fn bare_name(name: &str) -> String {
    let f = Path::new(name).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| name.to_string());
    let f = f.rsplit('/').next().unwrap_or(&f).to_string();
    dvpl::strip_dvpl_suffix(&f).unwrap_or(&f).to_string()
}

/// Загрузить сцену целиком. `progress` получает краткое описание шага,
/// `config` — номер варианта материалов (раскраски), 0 — «Default».
pub fn load_scene(name: &str, data: &[u8], res: &dyn Resolver, progress: &dyn Fn(&str), config: usize) -> Result<LoadedScene, String> {
    progress("сцена");
    let f = sc2::parse(data).map_err(|e| format!("SC2: {e}"))?;
    let mut scene = sc2::Scene::from_file(&f);
    let config_names = scene.config_names();
    let config = config.min(config_names.len() - 1);
    scene.config = config;
    let mut warnings: Vec<String> = scene.warnings.clone();
    let base = bare_name(name);
    let stem = if base.to_ascii_lowercase().ends_with(".sc2") { &base[..base.len() - 4] } else { base.as_str() };
    let scg_ref = format!("{stem}.scg");
    progress("геометрия");
    let mut scg_name = None;
    let scg = match res.load(&scg_ref, false) {
        Some((n, bytes)) => match scg::parse(&bytes) {
            Ok(g) => {
                scg_name = Some(n);
                Some(g)
            }
            Err(e) => {
                warnings.push(format!("{scg_ref}: {e}"));
                None
            }
        },
        None => None,
    };
    let mut model = Model::build(&scene, scg.as_ref());
    drop(scg);
    warnings.extend(model.warnings.iter().cloned());
    progress("сценарий");
    let mut scenario = Scenario::from_scene(&scene);
    // Скелетные анимации: каждый файл .anim читается один раз.
    let mut clips: HashMap<String, Option<Arc<anim::Clip>>> = HashMap::new();
    let mut missing_anim = 0;
    let mut anim_warnings: Vec<String> = Vec::new();
    for e in scenario.entities.iter_mut() {
        let Some(m) = e.motion.as_mut() else { continue };
        if m.file.is_empty() {
            continue;
        }
        let clip = clips
            .entry(m.file.clone())
            .or_insert_with(|| {
                let (_, bytes) = res.load(&m.file, false)?;
                match anim::parse(&bytes) {
                    Ok(c) => {
                        if let Some(w) = c.warnings.first() {
                            anim_warnings.push(format!("{}: {w}", m.file));
                        }
                        Some(Arc::new(c))
                    }
                    Err(err) => {
                        anim_warnings.push(format!("{}: {err}", m.file));
                        None
                    }
                }
            })
            .clone();
        if clip.is_none() {
            missing_anim += 1;
        }
        m.length = clip.as_ref().map(|c| c.duration);
        m.clip = clip;
    }
    if missing_anim > 0 {
        warnings.push(format!("скелетные анимации без файла .anim: {missing_anim}"));
    }
    warnings.extend(anim_warnings.into_iter().take(5).map(|w| format!("анимация {w}")));
    if let Some(w) = scenario.warnings.first() {
        warnings.push(format!("сценарий: {w}"));
    }
    if let Some(l) = model.landscape.clone() {
        progress("ландшафт");
        match res.load(&l.heightmap, false) {
            Some((_, hb)) => match picture::parse_heightmap(&hb) {
                Ok(hm) => {
                    model.add_terrain(&hm, 1024);
                }
                Err(e) => warnings.push(format!("карта высот {}: {e}", l.heightmap)),
            },
            None => warnings.push(format!("не найдена карта высот {}", l.heightmap)),
        }
    }
    // Текстуры: каждую уникальную — один раз, в несколько потоков.
    progress("текстуры");
    let big_scene = model.parts.len() > 400;
    let limit = if big_scene { 512 } else { 2048 };
    // Сначала лучший слот каждого материала; где файла нет — следующий слот.
    let candidates: Vec<Vec<String>> = model.materials.iter().map(|m| model::albedo_candidates(&m.textures)).collect();
    let mut decoded: HashMap<String, Result<Arc<TexImage>, String>> = HashMap::new();
    let mut chosen: Vec<Option<String>> = vec![None; model.materials.len()];
    let max_rank = candidates.iter().map(|c| c.len()).max().unwrap_or(0);
    for rank in 0..max_rank {
        let mut need: Vec<String> = Vec::new();
        for (i, c) in candidates.iter().enumerate() {
            let satisfied = chosen[i].as_ref().is_some_and(|r| matches!(decoded.get(r), Some(Ok(_))));
            if let (false, Some(r)) = (satisfied, c.get(rank)) {
                if !decoded.contains_key(r) && !need.contains(r) {
                    need.push(r.clone());
                }
            }
        }
        let results = jobs::par_map(need.clone(), |r| {
            let (n, bytes) = res.load(&r, true).ok_or_else(|| "файл не найден".to_string())?;
            jobs::guarded(|| decode_texture(&n, &bytes, limit, true)).map(Arc::new).map_err(|e| format!("{n}: {e}"))
        });
        decoded.extend(need.into_iter().zip(results));
        for (i, c) in candidates.iter().enumerate() {
            let satisfied = chosen[i].as_ref().is_some_and(|r| matches!(decoded.get(r), Some(Ok(_))));
            if let (false, Some(r)) = (satisfied, c.get(rank)) {
                if matches!(decoded.get(r), Some(Ok(_))) || chosen[i].is_none() {
                    chosen[i] = Some(r.clone());
                }
            }
        }
    }
    let mut textures = Vec::with_capacity(model.materials.len());
    let mut notes = Vec::with_capacity(model.materials.len());
    let mut sizes = Vec::with_capacity(model.materials.len());
    let mut failed: Vec<String> = Vec::new();
    for (i, m) in model.materials.iter_mut().enumerate() {
        match chosen[i].as_ref().map(|r| (r, decoded.get(r))) {
            Some((r, Some(Ok(t)))) => {
                textures.push(Some(t.clone()));
                notes.push(t.name.clone());
                sizes.push(Some(t.source_size));
                m.albedo = Some(r.clone());
            }
            Some((r, Some(Err(e)))) => {
                textures.push(None);
                notes.push(format!("не загружена: {e}"));
                sizes.push(None);
                if !failed.iter().any(|f| f.starts_with(r.as_str())) {
                    failed.push(format!("{r}: {e}"));
                }
            }
            _ => {
                textures.push(None);
                notes.push("нет цветовой текстуры".into());
                sizes.push(None);
            }
        }
    }
    if !failed.is_empty() {
        warnings.push(format!("не загружено текстур: {} (например: {})", failed.len(), failed.iter().take(5).cloned().collect::<Vec<_>>().join("; ")));
    }
    Ok(LoadedScene { model, textures, texture_notes: notes, texture_sizes: sizes, warnings, scg_name, texture_limit: limit, config_names, config, scenario })
}

/// Текстура в полном размере (без мипов) для экспорта.
pub fn full_texture(res: &dyn Resolver, reference: &str) -> Option<RgbaImage> {
    let (n, b) = res.load(reference, true)?;
    let t = jobs::guarded(|| decode_texture(&n, &b, 8192, false)).ok()?;
    Some(RgbaImage { width: t.width, height: t.height, pixels: t.mips.into_iter().next()? })
}

/// Экспорт частей модели в .glb или .obj (по расширению `path`). Перед каждой
/// записью проверяется, что файл не попадает в папку игры (`protected`).
pub fn export_model(scene: &LoadedScene, parts: &[usize], res: &dyn Resolver, path: &Path, protected: &[PathBuf]) -> Result<String, String> {
    use blitz_formats::export;
    let check = |p: &Path| -> Result<(), String> {
        if vfs::is_inside_any(p, protected.iter().map(|x| x.as_path())) {
            Err(format!("нельзя писать в папку игры: {}", p.display()))
        } else {
            Ok(())
        }
    };
    check(path)?;
    if parts.is_empty() {
        return Err("нечего экспортировать: нет видимых частей".into());
    }
    // Каждую текстуру декодируем один раз; заранее и в несколько потоков.
    let mut refs: Vec<String> = parts.iter().filter_map(|&pi| scene.model.materials[scene.model.parts[pi].material].albedo.clone()).collect();
    refs.sort();
    refs.dedup();
    let decoded = jobs::par_map(refs.clone(), |r| full_texture(res, &r));
    let cache: HashMap<String, Option<RgbaImage>> = refs.into_iter().zip(decoded).collect();
    let mut tex = |reference: &str| -> Option<RgbaImage> { cache.get(reference).cloned().flatten() };
    let mut warnings = Vec::new();
    let note = |w: &[String]| if w.is_empty() { String::new() } else { format!("; предупреждений: {} (первое: {})", w.len(), w[0]) };
    let glb = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("glb"));
    if glb {
        let bytes = export::to_glb(&scene.model, parts, &mut tex, &mut warnings);
        std::fs::write(path, &bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(format!("Сохранено: {} ({:.1} МБ, частей {}){}", path.display(), bytes.len() as f64 / 1048576.0, parts.len(), note(&warnings)))
    } else {
        let dir = path.parent().map(|p| p.to_path_buf()).unwrap_or_default();
        let file_stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "model".into());
        let mtl_name = format!("{}.mtl", blitz_formats::export::safe_name(&file_stem));
        let o = export::to_obj(&scene.model, parts, &mtl_name, &mut tex, &mut warnings);
        let mtl_path = dir.join(&mtl_name);
        check(&mtl_path)?;
        std::fs::write(path, o.obj.as_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
        std::fs::write(&mtl_path, o.mtl.as_bytes()).map_err(|e| format!("{}: {e}", mtl_path.display()))?;
        for (name, png) in &o.images {
            let p = dir.join(name);
            check(&p)?;
            if let Some(pd) = p.parent() {
                std::fs::create_dir_all(pd).map_err(|e| format!("{}: {e}", pd.display()))?;
            }
            std::fs::write(&p, png).map_err(|e| format!("{}: {e}", p.display()))?;
        }
        Ok(format!("Сохранено: {} + {} + текстур {} (частей {}){}", path.display(), mtl_name, o.images.len(), parts.len(), note(&warnings)))
    }
}

/// «gun_04», «gun_04_mask» → ("gun", 4).
fn variant_number(lower: &str) -> Option<(&'static str, u32)> {
    for prefix in ["gun_", "turret_"] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            let tail = &rest[digits.len()..];
            if !digits.is_empty() && (tail.is_empty() || tail == "_mask") {
                return Some((if prefix == "gun_" { "gun" } else { "turret" }, digits.parse().ok()?));
            }
        }
    }
    None
}

/// Номер раскраски в конце имени: «hull_nc_skin4» → 4.
fn skin_number(lower: &str) -> Option<usize> {
    let i = lower.rfind("_skin")?;
    let n = &lower[i + 5..];
    if n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    n.parse().ok()
}

/// Видимость по умолчанию с учётом сценария: обломки «_crash» внутри состояний
/// разрушаемых объектов по имени не прячутся — их прячет и показывает само состояние.
pub fn default_scene_visibility(scene: &LoadedScene) -> Vec<bool> {
    let m = &scene.model;
    let mut vis = default_node_visibility(m, scene.config);
    let mut in_state = vec![false; m.nodes.len()];
    for sw in scene.scenario.entities.iter().filter_map(|e| e.switcher.as_ref()) {
        for &n in sw.nodes.iter().flatten() {
            if n < in_state.len() {
                in_state[n] = true;
            }
        }
    }
    for i in 0..m.nodes.len() {
        if let Some(p) = m.nodes[i].parent.filter(|&p| p < i) {
            in_state[i] |= in_state[p];
        }
        if in_state[i] && !vis[i] && m.nodes[i].name.to_ascii_lowercase().contains("_crash") {
            vis[i] = true;
        }
    }
    vis
}

/// Видимость узлов по умолчанию: без точек крепления (HP_*), без «_crash»,
/// без купола тумана и рамки карты, без запасных вариантов пушек и башен
/// (виден вариант с наименьшим номером, вместе с его «_mask»). Детали раскраски
/// «…_skinN» видны только при выбранной раскраске N (тогда прячется обычная
/// деталь с тем же именем без «_skinN»). Всё это можно включить в списке узлов.
pub fn default_node_visibility(model: &Model, config: usize) -> Vec<bool> {
    let mut vis = vec![true; model.nodes.len()];
    let mut groups: HashMap<(Option<usize>, &'static str), Vec<(u32, usize)>> = HashMap::new();
    for (i, n) in model.nodes.iter().enumerate() {
        let l = n.name.to_ascii_lowercase();
        let border = n.parts.iter().any(|&pi| model.parts[pi].class == "MapBorderRenderObject");
        // Небо (шейдер Skyobject) в игре рисуется «на бесконечности», в просмотре мешает.
        let sky = n.parts.iter().any(|&pi| model.materials[model.parts[pi].material].fx.to_ascii_lowercase().contains("skyobject"));
        if l.starts_with("hp_") || l.contains("_crash") || l.starts_with("fog") || border || sky {
            vis[i] = false;
        }
        if let Some((prefix, num)) = variant_number(&l) {
            groups.entry((n.parent, prefix)).or_default().push((num, i));
        }
        if let Some(k) = skin_number(&l) {
            if k != config {
                vis[i] = false;
            } else if let Some(p) = n.parent {
                // Обычная деталь заменяется деталью раскраски.
                let plain = &l[..l.rfind("_skin").unwrap_or(l.len())];
                for &c in &model.nodes[p].children {
                    if model.nodes[c].name.eq_ignore_ascii_case(plain) {
                        vis[c] = false;
                    }
                }
            }
        }
    }
    for (_, g) in groups {
        let lowest = g.iter().map(|x| x.0).min().unwrap_or(0);
        for &(num, i) in &g {
            if num != lowest {
                vis[i] = false;
            }
        }
    }
    vis
}

/// Обратная матрица 4×4 (столбцовое хранение).
pub fn invert(m: &[f32; 16]) -> Option<[f32; 16]> {
    let mut inv = [0f32; 16];
    inv[0] = m[5] * m[10] * m[15] - m[5] * m[11] * m[14] - m[9] * m[6] * m[15] + m[9] * m[7] * m[14] + m[13] * m[6] * m[11] - m[13] * m[7] * m[10];
    inv[4] = -m[4] * m[10] * m[15] + m[4] * m[11] * m[14] + m[8] * m[6] * m[15] - m[8] * m[7] * m[14] - m[12] * m[6] * m[11] + m[12] * m[7] * m[10];
    inv[8] = m[4] * m[9] * m[15] - m[4] * m[11] * m[13] - m[8] * m[5] * m[15] + m[8] * m[7] * m[13] + m[12] * m[5] * m[11] - m[12] * m[7] * m[9];
    inv[12] = -m[4] * m[9] * m[14] + m[4] * m[10] * m[13] + m[8] * m[5] * m[14] - m[8] * m[6] * m[13] - m[12] * m[5] * m[10] + m[12] * m[6] * m[9];
    inv[1] = -m[1] * m[10] * m[15] + m[1] * m[11] * m[14] + m[9] * m[2] * m[15] - m[9] * m[3] * m[14] - m[13] * m[2] * m[11] + m[13] * m[3] * m[10];
    inv[5] = m[0] * m[10] * m[15] - m[0] * m[11] * m[14] - m[8] * m[2] * m[15] + m[8] * m[3] * m[14] + m[12] * m[2] * m[11] - m[12] * m[3] * m[10];
    inv[9] = -m[0] * m[9] * m[15] + m[0] * m[11] * m[13] + m[8] * m[1] * m[15] - m[8] * m[3] * m[13] - m[12] * m[1] * m[11] + m[12] * m[3] * m[9];
    inv[13] = m[0] * m[9] * m[14] - m[0] * m[10] * m[13] - m[8] * m[1] * m[14] + m[8] * m[2] * m[13] + m[12] * m[1] * m[10] - m[12] * m[2] * m[9];
    inv[2] = m[1] * m[6] * m[15] - m[1] * m[7] * m[14] - m[5] * m[2] * m[15] + m[5] * m[3] * m[14] + m[13] * m[2] * m[7] - m[13] * m[3] * m[6];
    inv[6] = -m[0] * m[6] * m[15] + m[0] * m[7] * m[14] + m[4] * m[2] * m[15] - m[4] * m[3] * m[14] - m[12] * m[2] * m[7] + m[12] * m[3] * m[6];
    inv[10] = m[0] * m[5] * m[15] - m[0] * m[7] * m[13] - m[4] * m[1] * m[15] + m[4] * m[3] * m[13] + m[12] * m[1] * m[7] - m[12] * m[3] * m[5];
    inv[14] = -m[0] * m[5] * m[14] + m[0] * m[6] * m[13] + m[4] * m[1] * m[14] - m[4] * m[2] * m[13] - m[12] * m[1] * m[6] + m[12] * m[2] * m[5];
    inv[3] = -m[1] * m[6] * m[11] + m[1] * m[7] * m[10] + m[5] * m[2] * m[11] - m[5] * m[3] * m[10] - m[9] * m[2] * m[7] + m[9] * m[3] * m[6];
    inv[7] = m[0] * m[6] * m[11] - m[0] * m[7] * m[10] - m[4] * m[2] * m[11] + m[4] * m[3] * m[10] + m[8] * m[2] * m[7] - m[8] * m[3] * m[6];
    inv[11] = -m[0] * m[5] * m[11] + m[0] * m[7] * m[9] + m[4] * m[1] * m[11] - m[4] * m[3] * m[9] - m[8] * m[1] * m[7] + m[8] * m[3] * m[5];
    inv[15] = m[0] * m[5] * m[10] - m[0] * m[6] * m[9] - m[4] * m[1] * m[10] + m[4] * m[2] * m[9] + m[8] * m[1] * m[6] - m[8] * m[2] * m[5];
    let det = m[0] * inv[0] + m[1] * inv[4] + m[2] * inv[8] + m[3] * inv[12];
    if det.abs() < 1e-30 {
        return None;
    }
    let k = 1.0 / det;
    for v in &mut inv {
        *v *= k;
    }
    Some(inv)
}

fn ray_aabb(o: [f32; 3], d: [f32; 3], mn: [f32; 3], mx: [f32; 3]) -> Option<f32> {
    let mut t0 = 0f32;
    let mut t1 = f32::MAX;
    for k in 0..3 {
        if d[k].abs() < 1e-12 {
            if o[k] < mn[k] || o[k] > mx[k] {
                return None;
            }
            continue;
        }
        let inv = 1.0 / d[k];
        let (mut a, mut b) = ((mn[k] - o[k]) * inv, (mx[k] - o[k]) * inv);
        if a > b {
            std::mem::swap(&mut a, &mut b);
        }
        t0 = t0.max(a);
        t1 = t1.min(b);
        if t0 > t1 {
            return None;
        }
    }
    Some(t0)
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]]
}
fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// Мировая матрица части: из сценария (матрицы узлов во время игры сцены) или из модели.
fn world_of(m: &Model, p: &model::Part, play: Option<&Player>) -> [f32; 16] {
    play.and_then(|pl| pl.world.get(p.node).copied()).unwrap_or_else(|| m.part_world(p))
}

/// Скин-сетка в позе скелета из сценария: положения вершин (None — как в файле).
fn posed_positions(m: &Model, p: &model::Part, play: Option<&Player>) -> Option<Vec<[f32; 3]>> {
    let md = &m.meshes[p.mesh];
    if p.joints.is_empty() || md.joints.len() != md.positions.len() {
        return None;
    }
    let sp = play?.pose(p.node)?;
    Some(skeleton::skin_vertices(md, &p.joints, &sp.pose.skin).0)
}

fn bounds_of(points: &[[f32; 3]]) -> ([f32; 3], [f32; 3]) {
    let mut mn = [f32::MAX; 3];
    let mut mx = [f32::MIN; 3];
    for q in points {
        for k in 0..3 {
            mn[k] = mn[k].min(q[k]);
            mx[k] = mx[k].max(q[k]);
        }
    }
    (mn, mx)
}

/// Ближайшее пересечение луча (в мире) с частью; t — в единицах параметра луча.
/// `play` — сценарий: узлы и скелеты там, куда их сдвинула игра сцены.
pub fn ray_part(m: &Model, part: usize, o: [f32; 3], d: [f32; 3], best: f32, play: Option<&Player>) -> Option<f32> {
    let p = &m.parts[part];
    let md = &m.meshes[p.mesh];
    if md.lines || md.indices.len() < 3 {
        return None;
    }
    let inv = invert(&world_of(m, p, play))?;
    let lo = model::transform_point(&inv, o);
    let ld = model::transform_dir(&inv, d);
    let posed = posed_positions(m, p, play);
    let positions: &[[f32; 3]] = posed.as_deref().unwrap_or(&md.positions);
    let (bmn, bmx) = if posed.is_some() { bounds_of(positions) } else { (md.aabb_min, md.aabb_max) };
    let t_box = ray_aabb(lo, ld, bmn, bmx)?;
    if t_box > best {
        return None;
    }
    let mut hit: Option<f32> = None;
    // Листья SpeedTree встают к камере — для луча это шары вокруг опор
    // (три четверти радиуса карточки: углы карточек прозрачные).
    for (c, r) in md.billboard_spheres() {
        let r = r * 0.75;
        let oc = sub(lo, c);
        let a = dot(ld, ld);
        let b = dot(ld, oc);
        let disc = b * b - a * (dot(oc, oc) - r * r);
        if disc < 0.0 || a < 1e-20 {
            continue;
        }
        let t = (-b - disc.sqrt()) / a;
        if t > 1e-6 && t < hit.unwrap_or(best) {
            hit = Some(t);
        }
    }
    for tri in md.indices.chunks_exact(3) {
        if md.billboard(tri[0] as usize) {
            continue;
        }
        let (Some(a), Some(b), Some(c)) = (positions.get(tri[0] as usize), positions.get(tri[1] as usize), positions.get(tri[2] as usize)) else {
            continue;
        };
        let e1 = sub(*b, *a);
        let e2 = sub(*c, *a);
        let pv = cross(ld, e2);
        let det = dot(e1, pv);
        if det.abs() < 1e-12 {
            continue;
        }
        let inv_det = 1.0 / det;
        let tv = sub(lo, *a);
        let u = dot(tv, pv) * inv_det;
        if !(0.0..=1.0).contains(&u) {
            continue;
        }
        let qv = cross(tv, e1);
        let v = dot(ld, qv) * inv_det;
        if v < 0.0 || u + v > 1.0 {
            continue;
        }
        let t = dot(e2, qv) * inv_det;
        if t > 1e-6 && t < hit.unwrap_or(best) {
            hit = Some(t);
        }
    }
    hit
}

/// Часть под лучом и расстояние до попадания (точка — o + d·t). `play` — сценарий:
/// узлы там, куда их сдвинула игра сцены (самолёты летят, деревья лежат, червь в прыжке).
pub fn pick_hit(m: &Model, parts: &[usize], o: [f32; 3], d: [f32; 3], play: Option<&Player>) -> Option<(usize, f32)> {
    // Сначала грубо по габаритам в мире, ближние вперёд.
    let mut cands: Vec<(f32, usize)> = Vec::new();
    for &pi in parts {
        let p = &m.parts[pi];
        let md = &m.meshes[p.mesh];
        if md.positions.is_empty() {
            continue;
        }
        let w = world_of(m, p, play);
        // Скелет в позе: габариты кожи по костям.
        let (amn, amx) = play.map(|pl| pl.part_bounds(m, pi)).unwrap_or((md.aabb_min, md.aabb_max));
        let mut mn = [f32::MAX; 3];
        let mut mx = [f32::MIN; 3];
        for c in 0..8 {
            let v = [if c & 1 == 0 { amn[0] } else { amx[0] }, if c & 2 == 0 { amn[1] } else { amx[1] }, if c & 4 == 0 { amn[2] } else { amx[2] }];
            let t = model::transform_point(&w, v);
            for k in 0..3 {
                mn[k] = mn[k].min(t[k]);
                mx[k] = mx[k].max(t[k]);
            }
        }
        if let Some(t) = ray_aabb(o, d, mn, mx) {
            cands.push((t, pi));
        }
    }
    cands.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut best = f32::MAX;
    let mut best_part = None;
    for (t_box, pi) in cands {
        if t_box > best {
            break;
        }
        if let Some(t) = ray_part(m, pi, o, d, best, play) {
            best = t;
            best_part = Some(pi);
        }
    }
    best_part.map(|p| (p, best))
}

/// Какие части рисовать: непрозрачные (по материалу) и полупрозрачные отдельно.
/// `state_vis` — видимость от состояний переключателей (см. `play::Player::vis`):
/// выключенные состояния скрыты, включённые во время игры показываются, даже если
/// в файле они скрыты (обломки). «Скрытые в файле» (`show_hidden`) показывают всё.
pub fn visible_parts(model: &Model, node_vis: &[bool], state_vis: Option<&[i8]>, lod: i32, switch: i32, show_hidden: bool) -> (Vec<usize>, Vec<usize>) {
    let n = model.nodes.len();
    let mut eff = vec![true; n];
    let mut reveal = vec![false; n];
    for i in 0..n {
        let own = node_vis.get(i).copied().unwrap_or(true);
        let sv = state_vis.and_then(|s| s.get(i)).copied().unwrap_or(0);
        let (pe, pr) = model.nodes[i].parent.filter(|&p| p < i).map(|p| (eff[p], reveal[p])).unwrap_or((true, false));
        eff[i] = own && pe && (sv >= 0 || show_hidden);
        reveal[i] = pr || sv > 0;
    }
    let mut opaque = Vec::new();
    let mut blended = Vec::new();
    for (i, p) in model.parts.iter().enumerate() {
        let service = model.materials[p.material].service;
        let hidden = (p.hidden_in_file && !reveal[p.node]) || service;
        if !eff[p.node] || (hidden && !show_hidden) || !model.part_active(p, lod, switch) {
            continue;
        }
        if model.materials[p.material].alpha_blend {
            blended.push(i);
        } else {
            opaque.push(i);
        }
    }
    opaque.sort_by_key(|&i| (model.parts[i].material, model.parts[i].mesh));
    (opaque, blended)
}
