//! Развёртка PolygonGroup в массивы атрибутов для отрисовки и экспорта.

use crate::scg::{evf, layout, PolygonGroup};
use crate::util::{FormatError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Topology {
    Triangles,
    Lines,
}

#[derive(Debug, Clone, Default)]
pub struct MeshData {
    pub positions: Vec<[f32; 3]>,
    pub normals: Vec<[f32; 3]>,
    pub uv0: Vec<[f32; 2]>,
    pub uv1: Vec<[f32; 2]>,
    pub colors: Vec<[u8; 4]>,
    /// Кости вершины скин-сетки (до 4) — номера в списке костей батча — и их веса.
    /// Жёсткая привязка (hardJointIndex) — одна кость с весом 1. Пусто — сетка без костей.
    pub joints: Vec<[u8; 4]>,
    pub weights: Vec<[f32; 4]>,
    pub indices: Vec<u32>,
    pub lines: bool,
    pub aabb_min: [f32; 3],
    pub aabb_max: [f32; 3],
    /// Опорные точки вершин SpeedTree (xyz) и признак листа (w = 1). Вершина листа —
    /// угол карточки: смещение от опоры по X и Y в игре откладывается вправо и вверх
    /// на экране, так что карточка всегда повёрнута к камере.
    pub pivots: Vec<[f32; 4]>,
}

impl MeshData {
    /// Вершина `i` — угол листа-карточки, повёрнутой к камере.
    pub fn billboard(&self, i: usize) -> bool {
        self.pivots.get(i).is_some_and(|p| p[3] > 0.5)
    }

    pub fn has_billboards(&self) -> bool {
        self.pivots.iter().any(|p| p[3] > 0.5)
    }

    /// Листья-карточки как шары: опора и наибольший радиус карточки (для выбора лучом).
    pub fn billboard_spheres(&self) -> Vec<([f32; 3], f32)> {
        let mut out: Vec<([f32; 3], f32)> = Vec::new();
        for (i, p) in self.pivots.iter().enumerate() {
            if p[3] <= 0.5 {
                continue;
            }
            let q = self.positions[i];
            let r = ((q[0] - p[0]).powi(2) + (q[1] - p[1]).powi(2)).sqrt();
            match out.last_mut() {
                // Углы одной карточки идут подряд с одной опорой.
                Some(last) if last.0 == [p[0], p[1], p[2]] => last.1 = last.1.max(r),
                _ => out.push(([p[0], p[1], p[2]], r)),
            }
        }
        out
    }
    pub fn topology(&self) -> Topology {
        if self.lines {
            Topology::Lines
        } else {
            Topology::Triangles
        }
    }

    pub fn triangle_count(&self) -> usize {
        if self.lines {
            0
        } else {
            self.indices.len() / 3
        }
    }

    /// Посчитать нормали по треугольникам (если их нет в данных).
    pub fn compute_normals(&mut self) {
        let mut n = vec![[0f32; 3]; self.positions.len()];
        for t in self.indices.chunks_exact(3) {
            let (a, b, c) = (t[0] as usize, t[1] as usize, t[2] as usize);
            if a >= n.len() || b >= n.len() || c >= n.len() {
                continue;
            }
            let (pa, pb, pc) = (self.positions[a], self.positions[b], self.positions[c]);
            let u = [pb[0] - pa[0], pb[1] - pa[1], pb[2] - pa[2]];
            let v = [pc[0] - pa[0], pc[1] - pa[1], pc[2] - pa[2]];
            let f = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
            for i in [a, b, c] {
                for k in 0..3 {
                    n[i][k] += f[k];
                }
            }
        }
        for v in &mut n {
            let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
            if l > 1e-12 {
                for x in v.iter_mut() {
                    *x /= l;
                }
            } else {
                *v = [0.0, 0.0, 1.0];
            }
        }
        self.normals = n;
    }
}

fn f3(b: &[u8], o: usize) -> [f32; 3] {
    [
        f32::from_le_bytes(b[o..o + 4].try_into().unwrap()),
        f32::from_le_bytes(b[o + 4..o + 8].try_into().unwrap()),
        f32::from_le_bytes(b[o + 8..o + 12].try_into().unwrap()),
    ]
}

fn f2(b: &[u8], o: usize) -> [f32; 2] {
    [
        f32::from_le_bytes(b[o..o + 4].try_into().unwrap()),
        f32::from_le_bytes(b[o + 4..o + 8].try_into().unwrap()),
    ]
}

/// rhi::PrimitiveType: 1 — список треугольников, 2 — полоса треугольников, 10 — линии.
pub fn decode(pg: &PolygonGroup) -> Result<MeshData> {
    if pg.packing != 0 {
        return Err(FormatError::invalid(format!("упакованные вершины (packing = {}) не поддерживаются", pg.packing)));
    }
    let stride = crate::scg::vertex_stride(pg.vertex_format);
    if stride == 0 {
        return Err(FormatError::invalid("пустой формат вершины"));
    }
    if pg.vertex_format & evf::VERTEX == 0 {
        return Err(FormatError::invalid("в формате вершины нет позиции"));
    }
    if let Some(actual) = pg.actual_stride() {
        if actual != stride {
            return Err(FormatError::invalid(format!(
                "размер вершины по флагам {stride}, а по данным {actual} — неизвестная раскладка"
            )));
        }
    }
    let n = (pg.vertices.len() / stride).min(pg.vertex_count as usize);
    let lay = layout(pg.vertex_format);
    let off = |flag: u32| lay.iter().find(|(a, _)| a.flag == flag).map(|(_, o)| *o);
    let v = &pg.vertices[..];
    let mut m = MeshData::default();
    let po = off(evf::VERTEX).unwrap();
    m.positions = (0..n).map(|i| f3(v, i * stride + po)).collect();
    if let Some(o) = off(evf::NORMAL) {
        m.normals = (0..n).map(|i| f3(v, i * stride + o)).collect();
    }
    if let Some(o) = off(evf::TEXCOORD0) {
        m.uv0 = (0..n).map(|i| f2(v, i * stride + o)).collect();
    }
    if let Some(o) = off(evf::TEXCOORD1) {
        m.uv1 = (0..n).map(|i| f2(v, i * stride + o)).collect();
    }
    if let Some(o) = off(evf::COLOR) {
        m.colors = (0..n).map(|i| v[i * stride + o..i * stride + o + 4].try_into().unwrap()).collect();
    }
    // Номера костей записаны числами с плавающей точкой (проверено на черве и светофоре).
    let joint_no = |x: f32| if x.is_finite() && x >= 0.0 { x.round().min(255.0) as u8 } else { 0 };
    let fl = |i: usize, o: usize, k: usize| f32::from_le_bytes(v[i * stride + o + k * 4..i * stride + o + k * 4 + 4].try_into().unwrap());
    if let (Some(oi), Some(ow)) = (off(evf::JOINTINDEX), off(evf::JOINTWEIGHT)) {
        m.joints = (0..n).map(|i| [0, 1, 2, 3].map(|k| joint_no(fl(i, oi, k)))).collect();
        m.weights = (0..n).map(|i| [0, 1, 2, 3].map(|k| fl(i, ow, k))).collect();
    } else if let Some(o) = off(evf::HARD_JOINTINDEX) {
        m.joints = (0..n).map(|i| [joint_no(fl(i, o, 0)), 0, 0, 0]).collect();
        m.weights = vec![[1.0, 0.0, 0.0, 0.0]; n];
    }
    if let Some(o) = off(evf::PIVOT4) {
        m.pivots = (0..n)
            .map(|i| {
                let p = f3(v, i * stride + o);
                [p[0], p[1], p[2], f32::from_le_bytes(v[i * stride + o + 12..i * stride + o + 16].try_into().unwrap())]
            })
            .collect();
    } else if let Some(o) = off(evf::PIVOT_DEPRECATED) {
        // В старом формате признака нет: листья — если все смещения от опор лежат в плоскости XY
        // (у ствола и плоскостей дальнего LOD опора нулевая, а смещения — по высоте).
        let piv: Vec<[f32; 3]> = (0..n).map(|i| f3(v, i * stride + o)).collect();
        let flat = piv.iter().zip(&m.positions).all(|(p, q)| (q[2] - p[2]).abs() < 1e-4);
        let w = if flat { 1.0 } else { 0.0 };
        m.pivots = piv.into_iter().map(|p| [p[0], p[1], p[2], w]).collect();
    }
    let idx = pg.read_indices();
    let max_ok = |i: &u32| (*i as usize) < n;
    match pg.primitive_type {
        2 => {
            // Полоса → список, с чередованием порядка обхода.
            for k in 0..idx.len().saturating_sub(2) {
                let (a, b, c) = (idx[k], idx[k + 1], idx[k + 2]);
                if a == b || b == c || a == c {
                    continue;
                }
                if k % 2 == 0 {
                    m.indices.extend_from_slice(&[a, b, c]);
                } else {
                    m.indices.extend_from_slice(&[b, a, c]);
                }
            }
        }
        10 => {
            m.lines = true;
            m.indices = idx;
        }
        _ => {
            m.indices = idx;
            m.indices.truncate(m.indices.len() / 3 * 3);
        }
    }
    if !m.indices.iter().all(max_ok) {
        m.indices.retain(|i| max_ok(i));
        let k = if m.lines { 2 } else { 3 };
        m.indices.truncate(m.indices.len() / k * k);
    }
    let mut mn = [f32::MAX; 3];
    let mut mx = [f32::MIN; 3];
    for p in &m.positions {
        for k in 0..3 {
            mn[k] = mn[k].min(p[k]);
            mx[k] = mx[k].max(p[k]);
        }
    }
    // Карточка листа встаёт к камере: она может уйти от опоры на свой радиус в любую сторону.
    for (c, r) in m.billboard_spheres() {
        for k in 0..3 {
            mn[k] = mn[k].min(c[k] - r);
            mx[k] = mx[k].max(c[k] + r);
        }
    }
    if m.positions.is_empty() {
        mn = [0.0; 3];
        mx = [0.0; 3];
    }
    m.aabb_min = mn;
    m.aabb_max = mx;
    if m.normals.is_empty() && !m.lines {
        m.compute_normals();
    }
    Ok(m)
}
