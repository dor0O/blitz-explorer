//! SC2 (заголовок "SFV2") — сцена DAVA. Устройство (проверено на 11.22):
//! `SFV2`, u32 версия, u32 число корневых узлов; KA v1 с тегами версий;
//! u32 размер дескриптора + дескриптор (u32 тип файла + данные);
//! затем один KA v2 с ключами `#dataNodes` (вектор архивов: NMaterial, …)
//! и `#hierarchy` (вектор корневых Entity; дети — в их `#hierarchy`).
//! Геометрия лежит в соседнем .scg, на неё ссылается `rb.datasource`.

use std::collections::HashMap;

use crate::ka::{self, KeyedArchive, Value};
use crate::util::{FormatError, Reader, Result};

#[derive(Debug, Clone, Default)]
pub struct Sc2File {
    pub version: u32,
    pub node_count: u32,
    pub version_tags: KeyedArchive,
    pub descriptor: Vec<u8>,
    pub data_nodes: Vec<KeyedArchive>,
    pub hierarchy: Vec<KeyedArchive>,
    /// Прочие ключи основного архива (кроме `#dataNodes` и `#hierarchy`).
    pub extra: Vec<(String, Value)>,
    /// Размер и смещение основного архива.
    pub main_offset: usize,
    pub warnings: Vec<String>,
}

impl Sc2File {
    pub fn descriptor_file_type(&self) -> Option<u32> {
        if self.descriptor.len() >= 4 {
            Some(u32::from_le_bytes(self.descriptor[..4].try_into().unwrap()))
        } else {
            None
        }
    }
}

pub fn is_sc2(data: &[u8]) -> bool {
    data.starts_with(b"SFV2")
}

fn archives_of(v: Value, what: &str, warnings: &mut Vec<String>) -> Vec<KeyedArchive> {
    match v {
        Value::Vector(items) => items
            .into_iter()
            .filter_map(|it| match it {
                Value::Archive(a) => Some(*a),
                other => {
                    warnings.push(format!("{what}: ожидался архив, а встретился {}", other.type_name()));
                    None
                }
            })
            .collect(),
        Value::Archive(a) => {
            // Старый вариант: архив с ключами "0000", "0001", ...
            let a = *a;
            a.entries
                .into_iter()
                .filter_map(|(_, v)| match v {
                    Value::Archive(x) => Some(*x),
                    _ => None,
                })
                .collect()
        }
        other => {
            warnings.push(format!("{what}: неожиданный тип {}", other.type_name()));
            Vec::new()
        }
    }
}

pub fn parse(data: &[u8]) -> Result<Sc2File> {
    let mut r = Reader::new(data);
    if r.fourcc()? != *b"SFV2" {
        return Err(FormatError::invalid("нет сигнатуры SFV2"));
    }
    let mut f = Sc2File { version: r.u32()?, node_count: r.u32()?, ..Default::default() };
    if f.version < 40 {
        f.warnings.push(format!("старая версия сцены {} — разбор может быть неполным", f.version));
    }
    // Теги версий.
    if r.peek(2) == Some(b"KA") {
        f.version_tags = ka::read_archive(&mut r, None)?;
    }
    // Дескриптор: u32 размер + данные.
    if r.peek(2) != Some(b"KA") {
        let size = r.u32()? as usize;
        if size > r.remaining() {
            return Err(FormatError::invalid(format!("размер дескриптора {size} больше файла")));
        }
        f.descriptor = r.bytes(size)?.to_vec();
    }
    f.main_offset = r.pos;
    let main = ka::read_archive(&mut r, None)?;
    if let Some(e) = &main.error {
        f.warnings.push(format!("основной архив: {e}"));
    }
    for (k, v) in main.entries {
        match k.as_str() {
            "#dataNodes" => f.data_nodes = archives_of(v, "#dataNodes", &mut f.warnings),
            "#hierarchy" => f.hierarchy = archives_of(v, "#hierarchy", &mut f.warnings),
            _ => f.extra.push((k, v)),
        }
    }
    if !r.eof() {
        f.warnings.push(format!("после основного архива осталось {} байт", r.remaining()));
    }
    Ok(f)
}

// ---------------------------------------------------------------------------
// Модель сцены поверх архивов.

/// Свойство материала: байтовый массив `[тип u8][кол-во u32][float × n]`.
#[derive(Debug, Clone)]
pub struct MatProp {
    pub kind: u8,
    pub count: u32,
    pub values: Vec<f32>,
}

impl MatProp {
    pub fn parse(b: &[u8]) -> Option<MatProp> {
        if b.len() < 5 {
            return None;
        }
        let kind = b[0];
        let count = u32::from_le_bytes(b[1..5].try_into().ok()?);
        let values = b[5..].chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
        Some(MatProp { kind, count, values })
    }

    pub fn kind_name(&self) -> &'static str {
        match self.kind {
            0 => "float",
            1 => "float2",
            2 => "float3",
            3 => "float4",
            4 => "float4x4",
            _ => "?",
        }
    }
}

/// Один вариант материала. У новых танков их несколько (`configArchive_N`):
/// «Default» и раскраски, например «Skin2» (проверено на E-100, 11.22).
#[derive(Debug, Clone, Default)]
pub struct MatConfig {
    pub name: String,
    pub fx_name: Option<String>,
    pub textures: Vec<(String, String)>,
    pub properties: Vec<(String, MatProp)>,
    pub flags: Vec<(String, i64)>,
    /// «enabledPresets»: AlphaBlend, AlphaTest, AlphaMask… (проверено на картах 11.22).
    pub presets: Vec<(String, bool)>,
}

#[derive(Debug, Clone, Default)]
pub struct Material {
    pub id: u64,
    pub name: String,
    pub parent: Option<u64>,
    pub quality_group: Option<String>,
    /// Поля варианта 0 (для старого формата — поля самого материала).
    pub fx_name: Option<String>,
    pub textures: Vec<(String, String)>,
    pub properties: Vec<(String, MatProp)>,
    pub flags: Vec<(String, i64)>,
    pub presets: Vec<(String, bool)>,
    /// Все варианты; всегда хотя бы один.
    pub configs: Vec<MatConfig>,
    pub archive: KeyedArchive,
}

#[derive(Debug, Clone, Default)]
pub struct Batch {
    pub datasource: u64,
    pub material: u64,
    pub lod_index: i32,
    pub switch_index: i32,
    pub aabb: Option<([f32; 3], [f32; 3])>,
    pub class: String,
    /// SkinnedMesh: кости скелета, на которые ссылаются вершины батча
    /// (`skinnedObject.batchN.targetsData`, i32). Пусто — батч без костей.
    pub joint_targets: Vec<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct RenderObject {
    pub class: String,
    pub batches: Vec<Batch>,
    pub flags: u32,
    pub landscape: Option<LandscapeInfo>,
}

/// Ландшафт карты: карта высот, габариты и материал (проверено на картах 11.22).
#[derive(Debug, Clone, Default)]
pub struct LandscapeInfo {
    pub heightmap: String,
    pub bbox_min: [f32; 3],
    pub bbox_max: [f32; 3],
    pub material: u64,
}

#[derive(Debug, Clone)]
pub struct Entity {
    pub name: String,
    pub id: u32,
    pub flags: u32,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    /// Локальная матрица (столбцы, как в DAVA: перенос в элементах 12..14).
    pub local: [f32; 16],
    pub world_saved: Option<[f32; 16]>,
    pub render: Option<RenderObject>,
    pub lod_distances: Vec<f32>,
    pub component_names: Vec<String>,
    pub archive: KeyedArchive,
}

#[derive(Debug, Clone, Default)]
pub struct Scene {
    pub materials: HashMap<u64, Material>,
    pub material_order: Vec<u64>,
    pub entities: Vec<Entity>,
    pub roots: Vec<usize>,
    pub other_nodes: Vec<KeyedArchive>,
    pub warnings: Vec<String>,
    /// Выбранный вариант материалов (раскраска); 0 — «Default».
    pub config: usize,
}

pub const IDENTITY: [f32; 16] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];

/// Матрица из переноса, кватерниона (x, y, z, w) и масштаба.
pub fn trs_matrix(t: [f32; 3], q: [f32; 4], s: [f32; 3]) -> [f32; 16] {
    let [x, y, z, w] = q;
    let (x2, y2, z2) = (x + x, y + y, z + z);
    let (xx, xy, xz) = (x * x2, x * y2, x * z2);
    let (yy, yz, zz) = (y * y2, y * z2, z * z2);
    let (wx, wy, wz) = (w * x2, w * y2, w * z2);
    [
        (1.0 - (yy + zz)) * s[0],
        (xy + wz) * s[0],
        (xz - wy) * s[0],
        0.0,
        (xy - wz) * s[1],
        (1.0 - (xx + zz)) * s[1],
        (yz + wx) * s[1],
        0.0,
        (xz + wy) * s[2],
        (yz - wx) * s[2],
        (1.0 - (xx + yy)) * s[2],
        0.0,
        t[0],
        t[1],
        t[2],
        1.0,
    ]
}

/// Произведение матриц a·b (столбцовое хранение).
pub fn mat_mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut r = [0f32; 16];
    for c in 0..4 {
        for row in 0..4 {
            let mut s = 0.0;
            for k in 0..4 {
                s += a[k * 4 + row] * b[c * 4 + k];
            }
            r[c * 4 + row] = s;
        }
    }
    r
}

fn read_id(v: Option<&Value>) -> Option<u64> {
    match v? {
        Value::ByteArray(b) if b.len() >= 8 => Some(u64::from_le_bytes(b[..8].try_into().unwrap())),
        Value::ByteArray(b) if b.len() >= 4 => Some(u32::from_le_bytes(b[..4].try_into().unwrap()) as u64),
        other => other.as_u64(),
    }
}

fn parse_config(a: &KeyedArchive) -> MatConfig {
    let mut c = MatConfig {
        name: a.get_str("configName").unwrap_or("").to_string(),
        fx_name: a.get_str("fxName").map(|s| s.to_string()),
        ..Default::default()
    };
    if let Some(t) = a.get_archive("textures") {
        for (k, v) in &t.entries {
            if let Some(s) = v.as_str() {
                c.textures.push((k.clone(), s.to_string()));
            }
        }
    }
    if let Some(p) = a.get_archive("properties") {
        for (k, v) in &p.entries {
            if let Some(mp) = v.as_bytes().and_then(MatProp::parse) {
                c.properties.push((k.clone(), mp));
            }
        }
    }
    if let Some(fl) = a.get_archive("flags") {
        for (k, v) in &fl.entries {
            c.flags.push((k.clone(), v.as_i64().unwrap_or(0)));
        }
    }
    if let Some(pr) = a.get_archive("enabledPresets") {
        for (k, v) in &pr.entries {
            c.presets.push((k.clone(), v.as_bool().unwrap_or(false)));
        }
    }
    c
}

fn parse_material(a: &KeyedArchive) -> Material {
    let mut m = Material {
        id: read_id(a.get("#id")).unwrap_or(0),
        name: a.get_str("materialName").unwrap_or("").to_string(),
        parent: a.get_u64("parentMaterialKey").filter(|&p| p != 0),
        quality_group: a.get_str("qualityGroup").map(|s| s.to_string()),
        archive: a.clone(),
        ..Default::default()
    };
    // Новый формат: configCount + configArchive_0…N; старый — поля прямо в материале.
    let count = a.get_u64("configCount").unwrap_or(0).min(256) as usize;
    for i in 0..count {
        if let Some(ca) = a.get_archive(&format!("configArchive_{i}")) {
            m.configs.push(parse_config(ca));
        }
    }
    if m.configs.is_empty() {
        m.configs.push(parse_config(a));
    }
    let c0 = m.configs[0].clone();
    m.fx_name = c0.fx_name;
    m.textures = c0.textures;
    m.properties = c0.properties;
    m.flags = c0.flags;
    m.presets = c0.presets;
    m
}

fn parse_render_object(ro: &KeyedArchive) -> RenderObject {
    let mut out = RenderObject {
        class: ro.get_str("##name").unwrap_or("?").to_string(),
        flags: ro.get_i64("ro.flags").unwrap_or(0) as u32,
        ..Default::default()
    };
    if let Some(batches) = ro.get_archive("ro.batches") {
        for (i, (_, v)) in batches.indexed().enumerate() {
            let Some(b) = v.as_archive() else { continue };
            let aabb = match b.get("rb.aabbox") {
                Some(Value::AABBox3(mn, mx)) => Some((*mn, *mx)),
                _ => None,
            };
            out.batches.push(Batch {
                datasource: b.get_u64("rb.datasource").unwrap_or(0),
                material: b.get_u64("rb.nmatname").unwrap_or(0),
                lod_index: ro.get_i64(&format!("rb{i}.lodIndex")).unwrap_or(-1) as i32,
                switch_index: ro.get_i64(&format!("rb{i}.switchIndex")).unwrap_or(-1) as i32,
                aabb,
                class: b.get_str("rb.classname").or(b.get_str("##name")).unwrap_or("").to_string(),
                joint_targets: ro
                    .get_bytes(&format!("skinnedObject.batch{i}.targetsData"))
                    .map(|d| d.chunks_exact(4).map(|c| i32::from_le_bytes(c.try_into().unwrap()).max(0) as u32).collect())
                    .unwrap_or_default(),
            });
        }
    }
    if let Some(hmap) = ro.get_str("hmap") {
        let bbox = match ro.get("bbox") {
            Some(Value::AABBox3(mn, mx)) => Some((*mn, *mx)),
            Some(Value::ByteArray(b)) if b.len() >= 24 => {
                let f = |i: usize| f32::from_le_bytes(b[i * 4..i * 4 + 4].try_into().unwrap());
                Some(([f(0), f(1), f(2)], [f(3), f(4), f(5)]))
            }
            _ => None,
        };
        if let Some((mn, mx)) = bbox {
            out.landscape = Some(LandscapeInfo { heightmap: hmap.to_string(), bbox_min: mn, bbox_max: mx, material: ro.get_u64("matname").unwrap_or(0) });
        }
    }
    out
}

fn add_entity(scene: &mut Scene, a: &KeyedArchive, parent: Option<usize>, depth: usize) -> usize {
    let idx = scene.entities.len();
    let mut e = Entity {
        name: a.get_str("name").unwrap_or("").to_string(),
        id: a.get_i64("id").unwrap_or(0) as u32,
        flags: a.get_i64("flags").unwrap_or(0) as u32,
        parent,
        children: Vec::new(),
        local: IDENTITY,
        world_saved: None,
        render: None,
        lod_distances: Vec::new(),
        component_names: Vec::new(),
        archive: KeyedArchive::default(),
    };
    // Архив сущности без детей (дети — отдельные узлы дерева).
    let mut own = a.clone();
    own.entries.retain(|(k, _)| k != "#hierarchy");
    if let Some(comps) = a.get_archive("components") {
        for (_, v) in comps.indexed() {
            let Some(c) = v.as_archive() else { continue };
            let tn = c.get_str("comp.typename").map(|s| s.to_string()).unwrap_or_else(|| {
                c.get_i64("comp.type").map(|t| format!("тип {t}")).unwrap_or_else(|| "?".into())
            });
            match tn.as_str() {
                "TransformComponent" => {
                    if let Some(m) = c.get("tc.localMatrix").and_then(|v| v.as_matrix4()) {
                        e.local = m;
                    } else {
                        let t = match c.get("tc.localTranslation") {
                            Some(Value::Vector3(v)) => *v,
                            _ => [0.0; 3],
                        };
                        let q = match c.get("tc.localRotation") {
                            Some(Value::Vector4(v)) => *v,
                            _ => [0.0, 0.0, 0.0, 1.0],
                        };
                        let s = match c.get("tc.localScale") {
                            Some(Value::Vector3(v)) => *v,
                            _ => [1.0; 3],
                        };
                        e.local = trs_matrix(t, q, s);
                    }
                    if let Some(m) = c.get("tc.worldMatrix").and_then(|v| v.as_matrix4()) {
                        e.world_saved = Some(m);
                    } else if let (Some(Value::Vector3(t)), Some(Value::Vector4(q)), Some(Value::Vector3(s))) =
                        (c.get("tc.worldTranslation"), c.get("tc.worldRotation"), c.get("tc.worldScale"))
                    {
                        e.world_saved = Some(trs_matrix(*t, *q, *s));
                    }
                }
                "RenderComponent" => {
                    if let Some(ro) = c.get_archive("rc.renderObj") {
                        e.render = Some(parse_render_object(ro));
                    }
                }
                "LodComponent" => {
                    if let Some(ld) = c.get_archive("lc.loddist") {
                        for (_, v) in &ld.entries {
                            if let Some(f) = v.as_f32() {
                                e.lod_distances.push(f);
                            }
                        }
                    }
                }
                _ => {}
            }
            e.component_names.push(tn);
        }
    }
    e.archive = own;
    scene.entities.push(e);
    if depth > 256 {
        scene.warnings.push("слишком глубокая иерархия, дальше не читаю".into());
        return idx;
    }
    if let Some(children) = a.get_vector("#hierarchy") {
        for c in children {
            if let Some(ca) = c.as_archive() {
                let ci = add_entity(scene, ca, Some(idx), depth + 1);
                scene.entities[idx].children.push(ci);
            }
        }
    }
    idx
}

impl Scene {
    pub fn from_file(f: &Sc2File) -> Scene {
        let mut s = Scene { warnings: f.warnings.clone(), ..Default::default() };
        for n in &f.data_nodes {
            match n.get_str("##name") {
                Some("NMaterial") => {
                    let m = parse_material(n);
                    s.material_order.push(m.id);
                    s.materials.insert(m.id, m);
                }
                _ => s.other_nodes.push(n.clone()),
            }
        }
        for h in &f.hierarchy {
            let i = add_entity(&mut s, h, None, 0);
            s.roots.push(i);
        }
        s
    }

    /// Вариант материала, выбранный в сцене (если его нет — вариант 0).
    pub fn cfg<'a>(&self, m: &'a Material) -> &'a MatConfig {
        static EMPTY: std::sync::OnceLock<MatConfig> = std::sync::OnceLock::new();
        m.configs.get(self.config).or(m.configs.first()).unwrap_or_else(|| EMPTY.get_or_init(MatConfig::default))
    }

    /// Имена вариантов материалов (раскрасок) сцены: берутся у материала,
    /// у которого их больше всего. Один вариант — список из одного имени.
    pub fn config_names(&self) -> Vec<String> {
        let best = self.material_order.iter().filter_map(|id| self.materials.get(id)).max_by_key(|m| m.configs.len());
        match best {
            Some(m) if m.configs.len() > 1 => m
                .configs
                .iter()
                .enumerate()
                .map(|(i, c)| if c.name.is_empty() { format!("Вариант {i}") } else { c.name.clone() })
                .collect(),
            _ => vec!["Default".to_string()],
        }
    }

    /// Текстура слота с учётом родительских материалов.
    pub fn material_texture(&self, mat: u64, slot: &str) -> Option<&str> {
        let mut cur = Some(mat);
        let mut guard = 0;
        while let Some(id) = cur {
            let m = self.materials.get(&id)?;
            if let Some((_, p)) = self.cfg(m).textures.iter().find(|(k, _)| k == slot) {
                return Some(p);
            }
            cur = m.parent;
            guard += 1;
            if guard > 32 {
                break;
            }
        }
        None
    }

    /// Все текстуры материала с учётом родителей (ближайший уровень важнее).
    pub fn material_textures(&self, mat: u64) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::new();
        let mut cur = Some(mat);
        let mut guard = 0;
        while let Some(id) = cur {
            let Some(m) = self.materials.get(&id) else { break };
            for (k, v) in &self.cfg(m).textures {
                if !out.iter().any(|(ok, _)| ok == k) {
                    out.push((k.clone(), v.clone()));
                }
            }
            cur = m.parent;
            guard += 1;
            if guard > 32 {
                break;
            }
        }
        out
    }

    pub fn material_fx(&self, mat: u64) -> Option<&str> {
        let mut cur = Some(mat);
        let mut guard = 0;
        while let Some(id) = cur {
            let m = self.materials.get(&id)?;
            if let Some(fx) = &self.cfg(m).fx_name {
                return Some(fx);
            }
            cur = m.parent;
            guard += 1;
            if guard > 32 {
                break;
            }
        }
        None
    }

    /// Включённый пресет материала (с учётом родителей).
    pub fn material_preset(&self, mat: u64, preset: &str) -> Option<bool> {
        let mut cur = Some(mat);
        let mut guard = 0;
        while let Some(id) = cur {
            let m = self.materials.get(&id)?;
            if let Some((_, v)) = self.cfg(m).presets.iter().find(|(k, _)| k.eq_ignore_ascii_case(preset)) {
                return Some(*v);
            }
            cur = m.parent;
            guard += 1;
            if guard > 32 {
                break;
            }
        }
        None
    }

    pub fn material_flag(&self, mat: u64, flag: &str) -> Option<i64> {
        let mut cur = Some(mat);
        let mut guard = 0;
        while let Some(id) = cur {
            let m = self.materials.get(&id)?;
            if let Some((_, v)) = self.cfg(m).flags.iter().find(|(k, _)| k == flag) {
                return Some(*v);
            }
            cur = m.parent;
            guard += 1;
            if guard > 32 {
                break;
            }
        }
        None
    }

    pub fn material_prop(&self, mat: u64, name: &str) -> Option<&MatProp> {
        let mut cur = Some(mat);
        let mut guard = 0;
        while let Some(id) = cur {
            let m = self.materials.get(&id)?;
            if let Some((_, p)) = self.cfg(m).properties.iter().find(|(k, _)| k == name) {
                return Some(p);
            }
            cur = m.parent;
            guard += 1;
            if guard > 32 {
                break;
            }
        }
        None
    }

    /// Мировые матрицы, посчитанные по локальным.
    pub fn world_matrices(&self) -> Vec<[f32; 16]> {
        let mut out = vec![IDENTITY; self.entities.len()];
        for (i, e) in self.entities.iter().enumerate() {
            // Родитель всегда раньше ребёнка (обход в глубину).
            out[i] = match e.parent {
                Some(p) => mat_mul(&out[p], &e.local),
                None => e.local,
            };
        }
        out
    }

    /// Наибольший индекс LOD среди батчей.
    pub fn max_lod(&self) -> i32 {
        self.entities
            .iter()
            .filter_map(|e| e.render.as_ref())
            .flat_map(|r| r.batches.iter().map(|b| b.lod_index))
            .max()
            .unwrap_or(-1)
    }
}
