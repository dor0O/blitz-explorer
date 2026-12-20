//! Модель для отрисовки и экспорта: узлы сцены SC2 + сетки из SCG + материалы.
//! Координаты как в игре: Z вверх.

use std::collections::HashMap;

use crate::mesh::{self, MeshData};
use crate::sc2::{mat_mul, Scene, IDENTITY};
use crate::scg::ScgFile;

#[derive(Debug, Clone)]
pub struct ModelNode {
    pub name: String,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub local: [f32; 16],
    pub world: [f32; 16],
    pub parts: Vec<usize>,
}

#[derive(Debug, Clone)]
pub struct Part {
    pub node: usize,
    pub mesh: usize,
    pub material: usize,
    pub lod: i32,
    pub switch: i32,
    pub class: String,
    /// Наибольший LOD у объекта, которому принадлежит часть.
    pub object_max_lod: i32,
    /// Объект скрыт флагами в самом файле.
    pub hidden_in_file: bool,
    /// Скин-сетка: кости скелета узла, на которые ссылаются вершины (пусто — без костей).
    pub joints: Vec<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct ModelMaterial {
    pub id: u64,
    pub name: String,
    pub fx: String,
    pub albedo: Option<String>,
    pub normal: Option<String>,
    pub textures: Vec<(String, String)>,
    pub alpha_test: bool,
    pub alpha_blend: bool,
    /// Служебная геометрия, которую игра не показывает (объём тени ShadowVolume).
    pub service: bool,
    /// Порог отсечения по альфе (свойство alphatestThreshold, иначе 0.5).
    pub alpha_cutoff: f32,
}

#[derive(Debug, Clone, Default)]
pub struct Model {
    pub nodes: Vec<ModelNode>,
    pub roots: Vec<usize>,
    pub parts: Vec<Part>,
    pub meshes: Vec<MeshData>,
    pub mesh_ids: Vec<u64>,
    pub materials: Vec<ModelMaterial>,
    pub max_lod: i32,
    pub max_switch: i32,
    pub landscape: Option<LandscapeRef>,
    pub warnings: Vec<String>,
}

/// Ландшафт: сетку строим из карты высот, когда она загружена.
#[derive(Debug, Clone)]
pub struct LandscapeRef {
    pub node: usize,
    pub heightmap: String,
    pub bbox_min: [f32; 3],
    pub bbox_max: [f32; 3],
    pub material: usize,
    pub part: Option<usize>,
}

/// Слоты цветовой текстуры по убыванию предпочтения. У новых танков (PBR, шейдер
/// StandardAllQualities) настоящий цвет — `baseColorMap` (images_pbr/*_BC), а
/// `albedo` — серый запасной вариант для слабых настроек (проверено на E-100, 11.22).
const ALBEDO_SLOTS: [&str; 6] = ["baseColorMap", "albedo", "diffuse", "diffuseMap", "colorMap", "colorTexture"];

/// Все цветовые текстуры материала в порядке предпочтения (без повторов).
pub fn albedo_candidates(textures: &[(String, String)]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in ALBEDO_SLOTS {
        if let Some((_, p)) = textures.iter().find(|(k, _)| k.eq_ignore_ascii_case(s)) {
            if !out.contains(p) {
                out.push(p.clone());
            }
        }
    }
    out
}

fn add_material(m: &mut Model, scene: &Scene, id: u64, mat_of: &mut HashMap<u64, usize>) -> usize {
    if let Some(&i) = mat_of.get(&id) {
        return i;
    }
    let textures = scene.material_textures(id);
    let fx = scene.material_fx(id).unwrap_or("").to_string();
    let name = scene.materials.get(&id).map(|x| x.name.clone()).unwrap_or_else(|| format!("{id:016X}"));
    let flag = |f: &str| scene.material_flag(id, f).unwrap_or(0) != 0;
    let preset = |p: &str| scene.material_preset(id, p).unwrap_or(false);
    let fxl = fx.to_ascii_lowercase();
    let alpha_blend = preset("AlphaBlend") || flag("ALPHABLEND") || flag("ALPHA_BLEND") || fxl.contains("alphablend") || fxl.contains("transparent");
    m.materials.push(ModelMaterial {
        id,
        name,
        albedo: pick_albedo(&textures),
        normal: pick_normal(&textures),
        alpha_test: !alpha_blend && (preset("AlphaTest") || flag("ALPHATEST") || flag("ALPHA_TEST") || fxl.contains("alphatest")),
        alpha_blend,
        service: fxl.contains("shadowvolume"),
        alpha_cutoff: scene
            .material_prop(id, "alphatestThreshold")
            .and_then(|p| p.values.first().copied())
            .filter(|v| v.is_finite() && *v > 0.0 && *v < 1.0)
            .unwrap_or(0.5),
        fx,
        textures,
    });
    let i = m.materials.len() - 1;
    mat_of.insert(id, i);
    i
}

/// Сетка ландшафта из карты высот. Высота 0…65535 растягивается на габариты по Z.
/// `max_res` — наибольшее число вершин по стороне (прорежение для огромных карт).
pub fn terrain_mesh(hm: &crate::picture::Heightmap, mn: [f32; 3], mx: [f32; 3], max_res: u32) -> MeshData {
    let s = hm.size as usize;
    if s < 2 || hm.heights.len() < s * s {
        return MeshData::default();
    }
    let step = s.div_ceil(max_res.max(2) as usize).max(1);
    let n = (s - 1) / step + 1;
    let span = [(mx[0] - mn[0]), (mx[1] - mn[1]), (mx[2] - mn[2])];
    let h = |x: usize, y: usize| hm.heights[y.min(s - 1) * s + x.min(s - 1)] as f32 / 65535.0 * span[2];
    let k = 1.0 / (s - 1) as f32;
    let cell = [span[0] * k, span[1] * k];
    let mut md = MeshData::default();
    md.positions.reserve(n * n);
    for j in 0..n {
        for i in 0..n {
            let (x, y) = ((i * step).min(s - 1), (j * step).min(s - 1));
            md.positions.push([mn[0] + x as f32 * cell[0], mn[1] + y as f32 * cell[1], mn[2] + h(x, y)]);
            // Высоты: строка карты = +Y (проверено по высотам объектов на 3 картах).
            // Текстура местности хранится сверху вниз, поэтому v перевёрнут.
            md.uv0.push([x as f32 * k, 1.0 - y as f32 * k]);
            let (x0, x1) = (x.saturating_sub(1), (x + 1).min(s - 1));
            let (y0, y1) = (y.saturating_sub(1), (y + 1).min(s - 1));
            let dzdx = (h(x1, y) - h(x0, y)) / (((x1 - x0) as f32) * cell[0]).max(1e-6);
            let dzdy = (h(x, y1) - h(x, y0)) / (((y1 - y0) as f32) * cell[1]).max(1e-6);
            let l = (dzdx * dzdx + dzdy * dzdy + 1.0).sqrt();
            md.normals.push([-dzdx / l, -dzdy / l, 1.0 / l]);
        }
    }
    md.indices.reserve((n - 1) * (n - 1) * 6);
    for j in 0..n - 1 {
        for i in 0..n - 1 {
            let a = (j * n + i) as u32;
            let (b, c) = (a + 1, a + n as u32);
            let d = c + 1;
            md.indices.extend_from_slice(&[a, b, d, a, d, c]);
        }
    }
    md.aabb_min = mn;
    md.aabb_max = [mx[0], mx[1], mn[2] + span[2]];
    md
}

fn pick_albedo(textures: &[(String, String)]) -> Option<String> {
    for s in ALBEDO_SLOTS {
        if let Some((_, p)) = textures.iter().find(|(k, _)| k.eq_ignore_ascii_case(s)) {
            return Some(p.clone());
        }
    }
    None
}

fn pick_normal(textures: &[(String, String)]) -> Option<String> {
    textures.iter().find(|(k, _)| k.to_ascii_lowercase().contains("normal")).map(|(_, p)| p.clone())
}

impl Model {
    pub fn build(scene: &Scene, scg: Option<&ScgFile>) -> Model {
        let mut m = Model::default();
        let world = scene.world_matrices();
        for (i, e) in scene.entities.iter().enumerate() {
            m.nodes.push(ModelNode {
                name: e.name.clone(),
                parent: e.parent,
                children: e.children.clone(),
                local: e.local,
                world: world.get(i).copied().unwrap_or(IDENTITY),
                parts: Vec::new(),
            });
        }
        m.roots = scene.roots.clone();
        let mut mesh_of: HashMap<u64, Option<usize>> = HashMap::new();
        let mut mat_of: HashMap<u64, usize> = HashMap::new();
        let mut missing_geo = 0usize;
        for (ni, e) in scene.entities.iter().enumerate() {
            let Some(ro) = &e.render else { continue };
            if let Some(l) = &ro.landscape {
                if m.landscape.is_none() {
                    let material = add_material(&mut m, scene, l.material, &mut mat_of);
                    m.landscape = Some(LandscapeRef { node: ni, heightmap: l.heightmap.clone(), bbox_min: l.bbox_min, bbox_max: l.bbox_max, material, part: None });
                }
            }
            let object_max_lod = ro.batches.iter().map(|b| b.lod_index).max().unwrap_or(-1);
            // Флаг VISIBLE (бит 0) у RenderObject.
            let hidden_in_file = ro.flags != 0 && ro.flags & 1 == 0;
            for b in &ro.batches {
                let mesh_idx = *mesh_of.entry(b.datasource).or_insert_with(|| {
                    let pg = scg.and_then(|g| g.find(b.datasource))?;
                    match mesh::decode(pg) {
                        Ok(md) => {
                            m.meshes.push(md);
                            m.mesh_ids.push(b.datasource);
                            Some(m.meshes.len() - 1)
                        }
                        Err(err) => {
                            m.warnings.push(format!("сетка {:016X}: {err}", b.datasource));
                            None
                        }
                    }
                });
                let Some(mesh) = mesh_idx else {
                    missing_geo += 1;
                    continue;
                };
                let mat = add_material(&mut m, scene, b.material, &mut mat_of);
                let pi = m.parts.len();
                m.parts.push(Part {
                    node: ni,
                    mesh,
                    material: mat,
                    lod: b.lod_index,
                    switch: b.switch_index,
                    class: ro.class.clone(),
                    object_max_lod,
                    hidden_in_file,
                    joints: b.joint_targets.clone(),
                });
                m.nodes[ni].parts.push(pi);
                m.max_lod = m.max_lod.max(b.lod_index);
                m.max_switch = m.max_switch.max(b.switch_index);
            }
        }
        if missing_geo > 0 {
            if scg.is_none() {
                m.warnings.push(format!("нет файла .scg рядом со сценой: {missing_geo} частей без геометрии"));
            } else {
                m.warnings.push(format!("{missing_geo} частей ссылаются на отсутствующую геометрию"));
            }
        }
        m
    }

    /// Добавить сетку ландшафта из загруженной карты высот.
    pub fn add_terrain(&mut self, hm: &crate::picture::Heightmap, max_res: u32) -> Option<usize> {
        let l = self.landscape.as_mut()?;
        if l.part.is_some() {
            return l.part;
        }
        let md = terrain_mesh(hm, l.bbox_min, l.bbox_max, max_res);
        if md.positions.is_empty() {
            return None;
        }
        self.meshes.push(md);
        self.mesh_ids.push(0);
        let pi = self.parts.len();
        self.parts.push(Part {
            node: l.node,
            mesh: self.meshes.len() - 1,
            material: l.material,
            lod: -1,
            switch: -1,
            class: "Landscape".into(),
            object_max_lod: -1,
            hidden_in_file: false,
            joints: Vec::new(),
        });
        l.part = Some(pi);
        self.nodes[l.node].parts.push(pi);
        Some(pi)
    }

    /// Видна ли часть при выбранном LOD и переключателе (как в DAVA: −1 — всегда).
    pub fn part_active(&self, p: &Part, lod: i32, switch: i32) -> bool {
        let lod_ok = p.lod < 0 || p.lod == lod.min(p.object_max_lod);
        let sw_ok = p.switch < 0 || p.switch == switch;
        lod_ok && sw_ok
    }

    /// Матрица части в мире.
    pub fn part_world(&self, p: &Part) -> [f32; 16] {
        self.nodes[p.node].world
    }

    /// Габариты видимых частей в мировых координатах.
    pub fn bounds(&self, filter: impl Fn(usize, &Part) -> bool) -> Option<([f32; 3], [f32; 3])> {
        let mut mn = [f32::MAX; 3];
        let mut mx = [f32::MIN; 3];
        let mut any = false;
        for (i, p) in self.parts.iter().enumerate() {
            if !filter(i, p) {
                continue;
            }
            let md = &self.meshes[p.mesh];
            if md.positions.is_empty() {
                continue;
            }
            let w = self.part_world(p);
            for c in 0..8 {
                let v = [
                    if c & 1 == 0 { md.aabb_min[0] } else { md.aabb_max[0] },
                    if c & 2 == 0 { md.aabb_min[1] } else { md.aabb_max[1] },
                    if c & 4 == 0 { md.aabb_min[2] } else { md.aabb_max[2] },
                ];
                let t = transform_point(&w, v);
                for k in 0..3 {
                    mn[k] = mn[k].min(t[k]);
                    mx[k] = mx[k].max(t[k]);
                }
                any = true;
            }
        }
        any.then_some((mn, mx))
    }
}

pub fn transform_point(m: &[f32; 16], v: [f32; 3]) -> [f32; 3] {
    [
        m[0] * v[0] + m[4] * v[1] + m[8] * v[2] + m[12],
        m[1] * v[0] + m[5] * v[1] + m[9] * v[2] + m[13],
        m[2] * v[0] + m[6] * v[1] + m[10] * v[2] + m[14],
    ]
}

pub fn transform_dir(m: &[f32; 16], v: [f32; 3]) -> [f32; 3] {
    [m[0] * v[0] + m[4] * v[1] + m[8] * v[2], m[1] * v[0] + m[5] * v[1] + m[9] * v[2], m[2] * v[0] + m[6] * v[1] + m[10] * v[2]]
}

/// Обратная-транспонированная 3×3 для нормалей (как столбцовая 4×4).
pub fn normal_matrix(m: &[f32; 16]) -> [f32; 16] {
    let a = [[m[0], m[4], m[8]], [m[1], m[5], m[9]], [m[2], m[6], m[10]]];
    let det = a[0][0] * (a[1][1] * a[2][2] - a[1][2] * a[2][1]) - a[0][1] * (a[1][0] * a[2][2] - a[1][2] * a[2][0])
        + a[0][2] * (a[1][0] * a[2][1] - a[1][1] * a[2][0]);
    if det.abs() < 1e-20 {
        return IDENTITY;
    }
    let inv_det = 1.0 / det;
    // Обратная матрица, затем транспонирование: элемент (r,c) = cofactor(r,c)/det.
    let cof = |r: usize, c: usize| {
        let rows: Vec<usize> = (0..3).filter(|&x| x != r).collect();
        let cols: Vec<usize> = (0..3).filter(|&x| x != c).collect();
        let d = a[rows[0]][cols[0]] * a[rows[1]][cols[1]] - a[rows[0]][cols[1]] * a[rows[1]][cols[0]];
        if (r + c) % 2 == 0 { d } else { -d }
    };
    let mut out = IDENTITY;
    for r in 0..3 {
        for c in 0..3 {
            // столбцовое хранение: out[c*4 + r]
            out[c * 4 + r] = cof(r, c) * inv_det;
        }
    }
    out
}

/// Перемножение для удобства экспортёров.
pub fn mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    mat_mul(a, b)
}
