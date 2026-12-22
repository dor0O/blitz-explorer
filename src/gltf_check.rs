//! Проверка выгруженного .glb (служебная команда `glb-check`): разбор JSON и
//! двоичного блока, проверка ссылок и диапазонов, затем сборка модели обратно
//! из файла и отрисовка — чтобы глазами сравнить с исходной сценой.

use std::collections::HashMap;
#[cfg(feature = "gui")]
use std::path::Path;
use std::sync::Arc;

use blitz_formats::mesh::MeshData;
use blitz_formats::model::{Model, ModelMaterial, ModelNode, Part};
use blitz_formats::sc2::{mat_mul, trs_matrix, IDENTITY};

use blitz_formats::json::{parse as parse_json, Json};
use crate::scene3d;
#[cfg(feature = "gui")]
use crate::scene3d::LoadedScene;

struct Glb {
    json: Json,
    bin: Vec<u8>,
}

fn read_glb(b: &[u8]) -> Result<Glb, String> {
    let u32_at = |o: usize| -> Result<u32, String> { Ok(u32::from_le_bytes(b.get(o..o + 4).ok_or("обрыв файла")?.try_into().unwrap())) };
    if b.get(0..4) != Some(b"glTF") {
        return Err("нет сигнатуры glTF".into());
    }
    if u32_at(4)? != 2 {
        return Err(format!("версия контейнера {} (нужна 2)", u32_at(4)?));
    }
    if u32_at(8)? as usize != b.len() {
        return Err(format!("длина в заголовке {} ≠ размер файла {}", u32_at(8)?, b.len()));
    }
    let jl = u32_at(12)? as usize;
    if b.get(16..20) != Some(b"JSON") || jl % 4 != 0 {
        return Err("первый блок не JSON или не выровнен на 4".into());
    }
    let json = parse_json(b.get(20..20 + jl).ok_or("обрыв JSON")?)?;
    let mut bin = Vec::new();
    let o = 20 + jl;
    if o < b.len() {
        let bl = u32_at(o)? as usize;
        if b.get(o + 4..o + 8) != Some(b"BIN\0") || bl % 4 != 0 {
            return Err("второй блок не BIN или не выровнен на 4".into());
        }
        bin = b.get(o + 8..o + 8 + bl).ok_or("обрыв BIN")?.to_vec();
        if o + 8 + bl != b.len() {
            return Err("после BIN остались данные".into());
        }
    }
    Ok(Glb { json, bin })
}

/// Данные accessor'а как числа f32 (по компонентам) — со всеми проверками диапазонов.
fn accessor_floats(g: &Glb, idx: usize, errs: &mut Vec<String>) -> Option<(Vec<f32>, usize)> {
    let a = g.json.get("accessors")?.arr().get(idx)?;
    let comps = match a.get("type")?.str()? {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        "VEC4" => 4,
        "MAT4" => 16,
        t => {
            errs.push(format!("accessor {idx}: тип {t}"));
            return None;
        }
    };
    let ct = a.usize_of("componentType")?;
    let size = match ct {
        5120 | 5121 => 1,
        5122 | 5123 => 2,
        5125 | 5126 => 4,
        _ => {
            errs.push(format!("accessor {idx}: componentType {ct}"));
            return None;
        }
    };
    let count = a.usize_of("count")?;
    let vi = a.usize_of("bufferView")?;
    let v = g.json.get("bufferViews")?.arr().get(vi)?;
    let off = v.usize_of("byteOffset").unwrap_or(0) + a.usize_of("byteOffset").unwrap_or(0);
    let stride = v.usize_of("byteStride").unwrap_or(comps * size);
    let vlen = v.usize_of("byteLength")?;
    let need = if count == 0 { 0 } else { (count - 1) * stride + comps * size };
    if a.usize_of("byteOffset").unwrap_or(0) + need > vlen {
        errs.push(format!("accessor {idx}: нужно {need} байт, во view {vi} только {vlen}"));
        return None;
    }
    if off % size != 0 {
        errs.push(format!("accessor {idx}: смещение {off} не кратно {size}"));
    }
    let norm = a.get("normalized").is_some_and(|x| matches!(x, Json::Bool(true)));
    let mut out = Vec::with_capacity(count * comps);
    for i in 0..count {
        for c in 0..comps {
            let p = off + i * stride + c * size;
            let bytes = g.bin.get(p..p + size)?;
            let x = match ct {
                5126 => f32::from_le_bytes(bytes.try_into().unwrap()),
                5125 => u32::from_le_bytes(bytes.try_into().unwrap()) as f32,
                5123 => u16::from_le_bytes(bytes.try_into().unwrap()) as f32 / if norm { 65535.0 } else { 1.0 },
                5121 => bytes[0] as f32 / if norm { 255.0 } else { 1.0 },
                5122 => i16::from_le_bytes(bytes.try_into().unwrap()) as f32,
                _ => bytes[0] as i8 as f32,
            };
            out.push(x);
        }
    }
    // min/max, если заданы, должны совпадать с данными.
    if let (Some(mn), Some(mx)) = (a.floats("min"), a.floats("max")) {
        for c in 0..comps.min(mn.len()).min(mx.len()) {
            let (dmin, dmax) = out.iter().skip(c).step_by(comps).fold((f32::MAX, f32::MIN), |(a, b), &x| (a.min(x), b.max(x)));
            if count > 0 && ((dmin - mn[c]).abs() > 1e-4 * (1.0 + mn[c].abs()) || (dmax - mx[c]).abs() > 1e-4 * (1.0 + mx[c].abs())) {
                errs.push(format!("accessor {idx}: min/max [{c}] = {}/{} а в данных {dmin}/{dmax}", mn[c], mx[c]));
            }
        }
    }
    Some((out, comps))
}

/// Локальная матрица узла glTF (matrix или TRS).
fn node_matrix(n: &Json) -> [f32; 16] {
    if let Some(m) = n.floats("matrix").filter(|m| m.len() == 16) {
        let mut r = [0f32; 16];
        r.copy_from_slice(&m);
        return r;
    }
    let t = n.floats("translation").filter(|v| v.len() == 3).map(|v| [v[0], v[1], v[2]]).unwrap_or([0.0; 3]);
    let q = n.floats("rotation").filter(|v| v.len() == 4).map(|v| [v[0], v[1], v[2], v[3]]).unwrap_or([0.0, 0.0, 0.0, 1.0]);
    let s = n.floats("scale").filter(|v| v.len() == 3).map(|v| [v[0], v[1], v[2]]).unwrap_or([1.0; 3]);
    trs_matrix(t, q, s)
}

pub fn glb_check(args: &[String]) -> Result<(), String> {
    let pos = crate::cli::positional(args, &["--size", "--yaw", "--pitch", "--zoom", "--lod"]);
    let file = pos.first().ok_or("использование: glb-check <файл.glb> [out.png] [ключи render]")?;
    let bytes = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
    let g = read_glb(&bytes)?;
    let mut errs: Vec<String> = Vec::new();
    let j = &g.json;
    if j.get("asset").and_then(|a| a.get("version")).and_then(|v| v.str()) != Some("2.0") {
        errs.push("asset.version не 2.0".into());
    }
    let buf_len = j.get("buffers").and_then(|b| b.arr().first()).and_then(|b| b.usize_of("byteLength")).unwrap_or(0);
    if buf_len != g.bin.len() {
        errs.push(format!("buffers[0].byteLength {buf_len} ≠ BIN {}", g.bin.len()));
    }
    for (i, v) in j.get("bufferViews").map(|x| x.arr()).unwrap_or(&[]).iter().enumerate() {
        let (o, l) = (v.usize_of("byteOffset").unwrap_or(0), v.usize_of("byteLength").unwrap_or(0));
        if o + l > g.bin.len() {
            errs.push(format!("bufferView {i}: {o}+{l} за пределами BIN"));
        }
    }
    let nodes = j.get("nodes").map(|x| x.arr()).unwrap_or(&[]);
    let meshes = j.get("meshes").map(|x| x.arr()).unwrap_or(&[]);
    let materials = j.get("materials").map(|x| x.arr()).unwrap_or(&[]);
    let textures = j.get("textures").map(|x| x.arr()).unwrap_or(&[]);
    let images = j.get("images").map(|x| x.arr()).unwrap_or(&[]);
    // Картинки: PNG внутри файла должны декодироваться.
    let mut decoded_images: Vec<Option<Arc<scene3d::TexImage>>> = Vec::new();
    for (i, im) in images.iter().enumerate() {
        let img = im.usize_of("bufferView").and_then(|vi| j.get("bufferViews")?.arr().get(vi)).and_then(|v| {
            let o = v.usize_of("byteOffset").unwrap_or(0);
            g.bin.get(o..o + v.usize_of("byteLength")?)
        });
        match img.map(|b| scene3d::decode_texture(&format!("image{i}.png"), b, 2048, true)) {
            Some(Ok(t)) => decoded_images.push(Some(Arc::new(t))),
            Some(Err(e)) => {
                errs.push(format!("image {i}: {e}"));
                decoded_images.push(None);
            }
            None => {
                errs.push(format!("image {i}: нет данных"));
                decoded_images.push(None);
            }
        }
    }
    // Мировые матрицы от корней сцены.
    let scene_roots: Vec<usize> = j
        .get("scenes")
        .and_then(|s| s.arr().get(j.usize_of("scene").unwrap_or(0)))
        .and_then(|s| s.get("nodes"))
        .map(|n| n.arr().iter().filter_map(|x| x.num().map(|v| v as usize)).collect())
        .unwrap_or_default();
    let mut world = vec![None::<[f32; 16]>; nodes.len()];
    let mut parent = vec![None::<usize>; nodes.len()];
    let mut stack: Vec<(usize, [f32; 16])> = scene_roots.iter().map(|&r| (r, IDENTITY)).collect();
    while let Some((n, pm)) = stack.pop() {
        let Some(node) = nodes.get(n) else {
            errs.push(format!("ссылка на несуществующий узел {n}"));
            continue;
        };
        if world[n].is_some() {
            errs.push(format!("узел {n} встречается в иерархии дважды"));
            continue;
        }
        let w = mat_mul(&pm, &node_matrix(node));
        world[n] = Some(w);
        for c in node.get("children").map(|x| x.arr()).unwrap_or(&[]) {
            if let Some(ci) = c.num().map(|v| v as usize) {
                parent[ci] = Some(n);
                stack.push((ci, w));
            }
        }
    }
    // Сборка модели обратно (Y вверх → Z вверх: поворот +90° вокруг X).
    let to_zup = trs_matrix([0.0; 3], [std::f32::consts::FRAC_1_SQRT_2, 0.0, 0.0, std::f32::consts::FRAC_1_SQRT_2], [1.0; 3]);
    let mut model = Model::default();
    for (i, n) in nodes.iter().enumerate() {
        model.nodes.push(ModelNode {
            name: n.get("name").and_then(|x| x.str()).unwrap_or("").to_string(),
            parent: parent[i],
            children: n.get("children").map(|x| x.arr().iter().filter_map(|c| c.num().map(|v| v as usize)).collect()).unwrap_or_default(),
            local: node_matrix(n),
            world: mat_mul(&to_zup, &world[i].unwrap_or(IDENTITY)),
            parts: Vec::new(),
        });
    }
    model.roots = scene_roots.clone();
    let mut tex_of_mat: Vec<Option<Arc<scene3d::TexImage>>> = Vec::new();
    for (i, m) in materials.iter().enumerate() {
        let t = m.get("pbrMetallicRoughness").and_then(|p| p.get("baseColorTexture")).and_then(|t| t.usize_of("index"));
        let img = t.and_then(|ti| textures.get(ti)).and_then(|t| t.usize_of("source"));
        if t.is_some() && img.is_none_or(|k| k >= images.len()) {
            errs.push(format!("material {i}: неверная ссылка на текстуру"));
        }
        let mode = m.get("alphaMode").and_then(|x| x.str()).unwrap_or("OPAQUE");
        model.materials.push(ModelMaterial {
            id: i as u64,
            name: m.get("name").and_then(|x| x.str()).unwrap_or("").to_string(),
            alpha_test: mode == "MASK",
            alpha_blend: mode == "BLEND",
            alpha_cutoff: m.get("alphaCutoff").and_then(|x| x.num()).unwrap_or(0.5) as f32,
            ..Default::default()
        });
        tex_of_mat.push(img.and_then(|k| decoded_images.get(k).cloned().flatten()));
    }
    let mut mesh_cache: HashMap<(usize, usize, Option<usize>, usize), usize> = HashMap::new();
    let (mut tris, mut verts) = (0usize, 0usize);
    for (ni, n) in nodes.iter().enumerate() {
        let Some(mi) = n.usize_of("mesh") else { continue };
        let Some(mesh) = meshes.get(mi) else {
            errs.push(format!("узел {ni}: нет сетки {mi}"));
            continue;
        };
        if world[ni].is_none() {
            errs.push(format!("узел {ni} с сеткой не входит в сцену"));
        }
        for (pi, p) in mesh.get("primitives").map(|x| x.arr()).unwrap_or(&[]).iter().enumerate() {
            let attrs = p.get("attributes");
            let Some(pos_i) = attrs.and_then(|a| a.usize_of("POSITION")) else {
                errs.push(format!("сетка {mi}/{pi}: нет POSITION"));
                continue;
            };
            let nrm_i = attrs.and_then(|a| a.usize_of("NORMAL"));
            let uv_i = attrs.and_then(|a| a.usize_of("TEXCOORD_0"));
            let Some(idx_i) = p.usize_of("indices") else {
                errs.push(format!("сетка {mi}/{pi}: нет indices"));
                continue;
            };
            let key = (pos_i, idx_i, uv_i, nrm_i.unwrap_or(usize::MAX));
            let mesh_index = match mesh_cache.get(&key) {
                Some(&k) => k,
                None => {
                    let Some((pos, 3)) = accessor_floats(&g, pos_i, &mut errs) else {
                        errs.push(format!("сетка {mi}/{pi}: POSITION не VEC3"));
                        continue;
                    };
                    let nv = pos.len() / 3;
                    let mut md = MeshData { positions: pos.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect(), ..Default::default() };
                    if let Some((nr, 3)) = nrm_i.and_then(|k| accessor_floats(&g, k, &mut errs)) {
                        if nr.len() / 3 != nv {
                            errs.push(format!("сетка {mi}/{pi}: NORMAL {} ≠ {nv}", nr.len() / 3));
                        }
                        md.normals = nr.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect();
                    }
                    if let Some((uv, 2)) = uv_i.and_then(|k| accessor_floats(&g, k, &mut errs)) {
                        if uv.len() / 2 != nv {
                            errs.push(format!("сетка {mi}/{pi}: TEXCOORD_0 {} ≠ {nv}", uv.len() / 2));
                        }
                        md.uv0 = uv.chunks_exact(2).map(|c| [c[0], c[1]]).collect();
                    }
                    let Some((ix, 1)) = accessor_floats(&g, idx_i, &mut errs) else {
                        errs.push(format!("сетка {mi}/{pi}: indices не SCALAR"));
                        continue;
                    };
                    md.indices = ix.iter().map(|&x| x as u32).collect();
                    if let Some(bad) = md.indices.iter().find(|&&x| x as usize >= nv) {
                        errs.push(format!("сетка {mi}/{pi}: индекс {bad} ≥ числа вершин {nv}"));
                        continue;
                    }
                    md.lines = p.usize_of("mode") == Some(1);
                    let (mut mn, mut mx) = ([f32::MAX; 3], [f32::MIN; 3]);
                    for v in &md.positions {
                        for k in 0..3 {
                            mn[k] = mn[k].min(v[k]);
                            mx[k] = mx[k].max(v[k]);
                        }
                    }
                    md.aabb_min = mn;
                    md.aabb_max = mx;
                    verts += nv;
                    if !md.lines {
                        tris += md.indices.len() / 3;
                    }
                    model.meshes.push(md);
                    model.mesh_ids.push(0);
                    mesh_cache.insert(key, model.meshes.len() - 1);
                    model.meshes.len() - 1
                }
            };
            let mat = match p.usize_of("material") {
                Some(k) if k < model.materials.len() => k,
                Some(k) => {
                    errs.push(format!("сетка {mi}/{pi}: нет материала {k}"));
                    continue;
                }
                None => {
                    model.materials.push(ModelMaterial { name: "(без материала)".into(), ..Default::default() });
                    tex_of_mat.push(None);
                    model.materials.len() - 1
                }
            };
            model.parts.push(Part {
                node: ni,
                mesh: mesh_index,
                material: mat,
                lod: -1,
                switch: -1,
                class: "glTF".into(),
                object_max_lod: 0,
                hidden_in_file: false,
                joints: Vec::new(),
            });
            let k = model.parts.len() - 1;
            model.nodes[ni].parts.push(k);
        }
    }
    println!(
        "{}: узлов {}, сеток {}, частей {}, материалов {}, текстур {}, вершин {verts}, треугольников {tris}, JSON {} КБ, BIN {:.1} МБ",
        file,
        nodes.len(),
        model.meshes.len(),
        model.parts.len(),
        materials.len(),
        images.len(),
        bytes.len().saturating_sub(g.bin.len()) / 1024,
        g.bin.len() as f64 / 1048576.0
    );
    if errs.is_empty() {
        println!("Ошибок не найдено.");
    } else {
        for e in errs.iter().take(30) {
            println!("ОШИБКА: {e}");
        }
        println!("Всего ошибок: {}", errs.len());
    }
    #[cfg(not(feature = "gui"))]
    if pos.len() > 1 {
        let _ = tex_of_mat;
        return Err(crate::cli::NO_3D.into());
    }
    #[cfg(feature = "gui")]
    if let Some(out) = pos.get(1) {
        let notes = vec![String::new(); model.materials.len()];
        let sizes = vec![None; model.materials.len()];
        let n_mat = model.materials.len();
        let scene = LoadedScene {
            model,
            textures: tex_of_mat,
            texture_notes: notes,
            texture_sizes: sizes,
            warnings: Vec::new(),
            scg_name: None,
            texture_limit: 2048,
            config_names: vec!["Default".into()],
            config: 0,
            scenario: Default::default(),
        };
        debug_assert_eq!(scene.textures.len(), n_mat);
        let size = crate::cli::arg_val(args, "--size")
            .and_then(|s| s.split_once('x'))
            .and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?)))
            .unwrap_or((1200u32, 800u32));
        let img = crate::render3d::render_loaded_cli(&scene, file, size, args, std::time::Instant::now())?;
        let png = img.to_png().map_err(|e| e.to_string())?;
        crate::cli::check_writable(Path::new(out))?;
        std::fs::write(out, png).map_err(|e| format!("{out}: {e}"))?;
        println!("картинка: {out}");
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(format!("в файле найдено ошибок: {}", errs.len()))
    }
}
