//! Экспорт модели в glTF 2.0 (.glb) и OBJ (+ MTL + PNG).
//! В игре Z — вверх; glTF и OBJ ожидают Y вверх, поэтому добавляется поворот −90° вокруг X.

use std::collections::HashMap;
use std::fmt::Write as _;

use crate::model::{normal_matrix, transform_dir, transform_point, Model};
use crate::picture::RgbaImage;

fn json_str(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(o, "\\u{:04x}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn fnum(v: f32) -> String {
    if v.is_finite() {
        let s = format!("{v}");
        s
    } else {
        "0".into()
    }
}

struct Bin {
    data: Vec<u8>,
    views: Vec<String>,
    accessors: Vec<String>,
}

impl Bin {
    fn align(&mut self) {
        while self.data.len() % 4 != 0 {
            self.data.push(0);
        }
    }

    fn view(&mut self, bytes: &[u8], target: Option<u32>) -> usize {
        self.align();
        let off = self.data.len();
        self.data.extend_from_slice(bytes);
        let t = target.map(|t| format!(",\"target\":{t}")).unwrap_or_default();
        self.views.push(format!("{{\"buffer\":0,\"byteOffset\":{off},\"byteLength\":{}{t}}}", bytes.len()));
        self.views.len() - 1
    }

    fn accessor(&mut self, view: usize, comp: u32, count: usize, ty: &str, normalized: bool, minmax: Option<(Vec<f32>, Vec<f32>)>) -> usize {
        let mut s = format!("{{\"bufferView\":{view},\"componentType\":{comp},\"count\":{count},\"type\":\"{ty}\"");
        if normalized {
            s.push_str(",\"normalized\":true");
        }
        if let Some((mn, mx)) = minmax {
            let j = |v: &Vec<f32>| v.iter().map(|x| fnum(*x)).collect::<Vec<_>>().join(",");
            let _ = write!(s, ",\"min\":[{}],\"max\":[{}]", j(&mn), j(&mx));
        }
        s.push('}');
        self.accessors.push(s);
        self.accessors.len() - 1
    }
}

fn f32_bytes<const N: usize>(v: &[[f32; N]]) -> Vec<u8> {
    let mut b = Vec::with_capacity(v.len() * N * 4);
    for a in v {
        for x in a {
            b.extend_from_slice(&x.to_le_bytes());
        }
    }
    b
}

/// Имя файла без запрещённых символов.
pub fn safe_name(s: &str) -> String {
    let t: String = s.chars().map(|c| if c.is_alphanumeric() || "-_. ".contains(c) { c } else { '_' }).collect();
    let t = t.trim().trim_matches('.').to_string();
    if t.is_empty() { "unnamed".into() } else { t }
}

/// Записать .glb. `parts` — какие части выгружать. `texture` — картинка по ссылке из материала.
pub fn to_glb(model: &Model, parts: &[usize], texture: &mut dyn FnMut(&str) -> Option<RgbaImage>, warnings: &mut Vec<String>) -> Vec<u8> {
    let mut bin = Bin { data: Vec::new(), views: Vec::new(), accessors: Vec::new() };
    let mut images = Vec::new();
    let mut textures_json = Vec::new();
    let mut materials_json = Vec::new();
    let mut mat_map: HashMap<usize, usize> = HashMap::new();
    let mut tex_map: HashMap<String, Option<usize>> = HashMap::new();
    // Атрибуты сеток.
    struct MeshAcc {
        pos: usize,
        nrm: Option<usize>,
        uv: Option<usize>,
        col: Option<usize>,
        idx: usize,
        lines: bool,
    }
    let mut mesh_acc: HashMap<usize, MeshAcc> = HashMap::new();
    let mut meshes_json = Vec::new();
    let mut node_mesh: HashMap<usize, usize> = HashMap::new();
    let mut by_node: HashMap<usize, Vec<usize>> = HashMap::new();
    for &pi in parts {
        by_node.entry(model.parts[pi].node).or_default().push(pi);
    }
    let mut node_ids: Vec<usize> = by_node.keys().copied().collect();
    node_ids.sort();
    for ni in node_ids {
        let mut prims = Vec::new();
        for &pi in &by_node[&ni] {
            let p = &model.parts[pi];
            let md = &model.meshes[p.mesh];
            if md.positions.is_empty() || md.indices.is_empty() {
                continue;
            }
            if !mesh_acc.contains_key(&p.mesh) {
                let v = bin.view(&f32_bytes(&md.positions), Some(34962));
                // glTF требует точные min/max по самим вершинам (габарит сетки, например у
                // ландшафта, бывает задан шире данных).
                let (mn, mx) = md.positions.iter().fold(([f32::MAX; 3], [f32::MIN; 3]), |(mut a, mut b), p| {
                    for k in 0..3 {
                        a[k] = a[k].min(p[k]);
                        b[k] = b[k].max(p[k]);
                    }
                    (a, b)
                });
                let pos = bin.accessor(v, 5126, md.positions.len(), "VEC3", false, Some((mn.to_vec(), mx.to_vec())));
                let nrm = (md.normals.len() == md.positions.len()).then(|| {
                    let v = bin.view(&f32_bytes(&md.normals), Some(34962));
                    bin.accessor(v, 5126, md.normals.len(), "VEC3", false, None)
                });
                let uv = (md.uv0.len() == md.positions.len()).then(|| {
                    let v = bin.view(&f32_bytes(&md.uv0), Some(34962));
                    bin.accessor(v, 5126, md.uv0.len(), "VEC2", false, None)
                });
                let col = (md.colors.len() == md.positions.len()).then(|| {
                    let bytes: Vec<u8> = md.colors.iter().flatten().copied().collect();
                    let v = bin.view(&bytes, Some(34962));
                    bin.accessor(v, 5121, md.colors.len(), "VEC4", true, None)
                });
                let ib: Vec<u8> = md.indices.iter().flat_map(|i| i.to_le_bytes()).collect();
                let v = bin.view(&ib, Some(34963));
                let idx = bin.accessor(v, 5125, md.indices.len(), "SCALAR", false, None);
                mesh_acc.insert(p.mesh, MeshAcc { pos, nrm, uv, col, idx, lines: md.lines });
            }
            let acc = &mesh_acc[&p.mesh];
            // Материал.
            let gm = *mat_map.entry(p.material).or_insert_with(|| {
                let mm = &model.materials[p.material];
                let tex = mm.albedo.as_ref().and_then(|r| {
                    tex_map
                        .entry(r.clone())
                        .or_insert_with(|| {
                            let img = texture(r)?;
                            let png = match img.to_png() {
                                Ok(p) => p,
                                Err(e) => {
                                    warnings.push(format!("{r}: PNG: {e}"));
                                    return None;
                                }
                            };
                            let v = bin.view(&png, None);
                            images.push(format!("{{\"bufferView\":{v},\"mimeType\":\"image/png\",\"name\":{}}}", json_str(r)));
                            textures_json.push(format!("{{\"source\":{},\"sampler\":0}}", images.len() - 1));
                            Some(textures_json.len() - 1)
                        })
                        .to_owned()
                });
                if mm.albedo.is_some() && tex.is_none() {
                    warnings.push(format!("материал «{}»: текстура не найдена: {}", mm.name, mm.albedo.as_deref().unwrap_or("")));
                }
                let mut s = format!("{{\"name\":{},\"doubleSided\":true,\"pbrMetallicRoughness\":{{\"metallicFactor\":0,\"roughnessFactor\":0.8", json_str(&mm.name));
                if let Some(t) = tex {
                    let _ = write!(s, ",\"baseColorTexture\":{{\"index\":{t}}}");
                }
                s.push('}');
                if mm.alpha_test {
                    let _ = write!(s, ",\"alphaMode\":\"MASK\",\"alphaCutoff\":{}", fnum(mm.alpha_cutoff));
                } else if mm.alpha_blend {
                    s.push_str(",\"alphaMode\":\"BLEND\"");
                }
                s.push('}');
                materials_json.push(s);
                materials_json.len() - 1
            });
            let mut attrs = format!("\"POSITION\":{}", acc.pos);
            if let Some(n) = acc.nrm {
                let _ = write!(attrs, ",\"NORMAL\":{n}");
            }
            if let Some(u) = acc.uv {
                let _ = write!(attrs, ",\"TEXCOORD_0\":{u}");
            }
            if let Some(c) = acc.col {
                let _ = write!(attrs, ",\"COLOR_0\":{c}");
            }
            let mode = if acc.lines { 1 } else { 4 };
            prims.push(format!("{{\"attributes\":{{{attrs}}},\"indices\":{},\"material\":{gm},\"mode\":{mode}}}", acc.idx));
        }
        if !prims.is_empty() {
            meshes_json.push(format!("{{\"name\":{},\"primitives\":[{}]}}", json_str(&model.nodes[ni].name), prims.join(",")));
            node_mesh.insert(ni, meshes_json.len() - 1);
        }
    }
    // Узлы: вся иерархия сцены + корневой узел-поворот.
    let mut nodes_json = Vec::new();
    for (i, n) in model.nodes.iter().enumerate() {
        let mut s = format!("{{\"name\":{}", json_str(&n.name));
        if n.local != crate::sc2::IDENTITY {
            let _ = write!(s, ",\"matrix\":[{}]", n.local.iter().map(|x| fnum(*x)).collect::<Vec<_>>().join(","));
        }
        if let Some(m) = node_mesh.get(&i) {
            let _ = write!(s, ",\"mesh\":{m}");
        }
        if !n.children.is_empty() {
            let _ = write!(s, ",\"children\":[{}]", n.children.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(","));
        }
        s.push('}');
        nodes_json.push(s);
    }
    let root = nodes_json.len();
    nodes_json.push(format!(
        "{{\"name\":\"Z-up → Y-up\",\"rotation\":[-0.70710677,0,0,0.70710677],\"children\":[{}]}}",
        model.roots.iter().map(|c| c.to_string()).collect::<Vec<_>>().join(",")
    ));
    bin.align();
    let mut json = String::new();
    json.push_str("{\"asset\":{\"version\":\"2.0\",\"generator\":\"Blitz Explorer\"},\"scene\":0,");
    let _ = write!(json, "\"scenes\":[{{\"nodes\":[{root}]}}],");
    let _ = write!(json, "\"nodes\":[{}],", nodes_json.join(","));
    if !meshes_json.is_empty() {
        let _ = write!(json, "\"meshes\":[{}],", meshes_json.join(","));
    }
    if !materials_json.is_empty() {
        let _ = write!(json, "\"materials\":[{}],", materials_json.join(","));
    }
    if !images.is_empty() {
        let _ = write!(json, "\"images\":[{}],\"textures\":[{}],", images.join(","), textures_json.join(","));
        json.push_str("\"samplers\":[{\"magFilter\":9729,\"minFilter\":9987,\"wrapS\":10497,\"wrapT\":10497}],");
    }
    if !bin.accessors.is_empty() {
        let _ = write!(json, "\"accessors\":[{}],\"bufferViews\":[{}],", bin.accessors.join(","), bin.views.join(","));
    }
    let _ = write!(json, "\"buffers\":[{{\"byteLength\":{}}}]}}", bin.data.len());
    let mut jb = json.into_bytes();
    while jb.len() % 4 != 0 {
        jb.push(b' ');
    }
    let total = 12 + 8 + jb.len() + 8 + bin.data.len();
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"glTF");
    out.extend_from_slice(&2u32.to_le_bytes());
    out.extend_from_slice(&(total as u32).to_le_bytes());
    out.extend_from_slice(&(jb.len() as u32).to_le_bytes());
    out.extend_from_slice(b"JSON");
    out.extend_from_slice(&jb);
    out.extend_from_slice(&(bin.data.len() as u32).to_le_bytes());
    out.extend_from_slice(b"BIN\0");
    out.extend_from_slice(&bin.data);
    out
}

/// Результат экспорта в OBJ: текст OBJ, текст MTL и картинки (имя файла, PNG).
pub struct ObjExport {
    pub obj: String,
    pub mtl: String,
    pub images: Vec<(String, Vec<u8>)>,
}

pub fn to_obj(model: &Model, parts: &[usize], mtl_name: &str, texture: &mut dyn FnMut(&str) -> Option<RgbaImage>, warnings: &mut Vec<String>) -> ObjExport {
    let mut obj = String::new();
    let mut mtl = String::new();
    let mut images = Vec::new();
    let _ = writeln!(obj, "# Blitz Explorer\nmtllib {mtl_name}");
    let mut written_mats: HashMap<usize, String> = HashMap::new();
    let mut tex_files: HashMap<String, Option<String>> = HashMap::new();
    let mut used_names: HashMap<String, usize> = HashMap::new();
    let mut base = 1usize;
    // Z вверх → Y вверх: (x, y, z) → (x, z, −y).
    let swap = |v: [f32; 3]| [v[0], v[2], -v[1]];
    for &pi in parts {
        let p = &model.parts[pi];
        let md = &model.meshes[p.mesh];
        if md.positions.is_empty() || md.lines {
            continue;
        }
        let mat_name = written_mats
            .entry(p.material)
            .or_insert_with(|| {
                let mm = &model.materials[p.material];
                let mut name = safe_name(&mm.name).replace(' ', "_");
                let n = used_names.entry(name.clone()).or_insert(0);
                *n += 1;
                if *n > 1 {
                    name = format!("{name}_{n}");
                }
                let _ = writeln!(mtl, "newmtl {name}\nKd 1 1 1\nKa 0 0 0\nKs 0 0 0\nd 1\nillum 1");
                if let Some(r) = &mm.albedo {
                    let file = tex_files
                        .entry(r.clone())
                        .or_insert_with(|| {
                            let img = texture(r)?;
                            let png = img.to_png().ok()?;
                            let stem = crate::vfs::file_name(r);
                            let stem = stem.strip_suffix(".tex").unwrap_or(stem);
                            let fname = format!("textures/{}.png", safe_name(stem));
                            images.push((fname.clone(), png));
                            Some(fname)
                        })
                        .clone();
                    match file {
                        Some(f) => {
                            let _ = writeln!(mtl, "map_Kd {f}");
                        }
                        None => warnings.push(format!("материал «{}»: текстура не найдена: {r}", mm.name)),
                    }
                }
                mtl.push('\n');
                name
            })
            .clone();
        let w = model.part_world(p);
        let nm = normal_matrix(&w);
        let _ = writeln!(obj, "o {}_{}", safe_name(&model.nodes[p.node].name).replace(' ', "_"), pi);
        let _ = writeln!(obj, "usemtl {mat_name}");
        for v in &md.positions {
            let t = swap(transform_point(&w, *v));
            let _ = writeln!(obj, "v {} {} {}", fnum(t[0]), fnum(t[1]), fnum(t[2]));
        }
        let has_uv = md.uv0.len() == md.positions.len();
        if has_uv {
            for uv in &md.uv0 {
                let _ = writeln!(obj, "vt {} {}", fnum(uv[0]), fnum(1.0 - uv[1]));
            }
        }
        let has_n = md.normals.len() == md.positions.len();
        if has_n {
            for n in &md.normals {
                let t = transform_dir(&nm, *n);
                let l = (t[0] * t[0] + t[1] * t[1] + t[2] * t[2]).sqrt().max(1e-12);
                let t = swap([t[0] / l, t[1] / l, t[2] / l]);
                let _ = writeln!(obj, "vn {} {} {}", fnum(t[0]), fnum(t[1]), fnum(t[2]));
            }
        }
        for tri in md.indices.chunks_exact(3) {
            let f = |i: u32| {
                let k = base + i as usize;
                match (has_uv, has_n) {
                    (true, true) => format!("{k}/{k}/{k}"),
                    (true, false) => format!("{k}/{k}"),
                    (false, true) => format!("{k}//{k}"),
                    (false, false) => format!("{k}"),
                }
            };
            let _ = writeln!(obj, "f {} {} {}", f(tri[0]), f(tri[1]), f(tri[2]));
        }
        base += md.positions.len();
    }
    ObjExport { obj, mtl, images }
}
