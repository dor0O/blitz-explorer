//! Скелет (SkeletonComponent) и скин-сетки (SkinnedMesh): поза костей по анимации
//! `.anim` и перенос вершин по костям (скиннинг на процессоре).
//!
//! SkeletonComponent (проверено на картах 11.22): `jointsCount` и архив `joints`
//! («0000», «0001»…) с полями `joint.name`, `joint.uid` («node-…» — так кость названа
//! в файле .anim), `joint.parentIndex` (0xFFFFFF — корень), `joint.bindPose` — кость
//! при привязке относительно родителя (те же числа, что в дорожках анимаций),
//! `joint.invBindPose` — обратная к позе привязки в пространстве модели,
//! `joint.bbox.min/max` — габариты вершин кости в её собственном пространстве.
//!
//! SkinnedMesh: у батча `skinnedObject.batchN.targetsData` — номера костей скелета
//! (i32), на которые ссылаются вершины батча: jointIndex + jointWeight (до 4 костей
//! с весами) или hardJointIndex (одна кость).
//!
//! Кость в пространстве модели = родитель · своя (у корня — своя), как
//! `objectSpaceTransforms` в DAVA; матрица скиннинга = кость · invBindPose.
//! Пока анимация не шла, кости стоят в bindPose и вершины лежат как в файле.

use crate::anim::{Clip, Trs};
use crate::ka::{KeyedArchive, Value};
use crate::mesh::MeshData;
use crate::model::{normal_matrix, transform_dir, transform_point};
use crate::sc2::{mat_mul, IDENTITY};

#[derive(Debug, Clone)]
pub struct Joint {
    pub name: String,
    pub uid: String,
    pub parent: Option<usize>,
    /// Поза привязки относительно родителя (у корня — относительно сущности).
    pub bind: [f32; 16],
    /// Обратная к позе привязки в пространстве модели.
    pub inv_bind: [f32; 16],
    pub bbox_min: [f32; 3],
    pub bbox_max: [f32; 3],
    /// `bind`, разложенная на перенос, поворот, масштаб — для величин, которых нет в анимации.
    pub rest: Trs,
    /// Поза привязки в пространстве модели (цепочка родителей).
    pub bind_model: [f32; 16],
}

#[derive(Debug, Clone, Default)]
pub struct Skeleton {
    pub joints: Vec<Joint>,
    /// Порядок обхода: родитель раньше детей.
    order: Vec<usize>,
}

/// Поза скелета.
#[derive(Debug, Clone, Default)]
pub struct Pose {
    /// Кости в пространстве модели (сущности со скелетом).
    pub joints: Vec<[f32; 16]>,
    /// Матрицы скиннинга: кость · invBindPose.
    pub skin: Vec<[f32; 16]>,
}

/// Обратная к аффинной матрице (поворот, масштаб, перенос).
pub fn affine_inverse(m: &[f32; 16]) -> [f32; 16] {
    let nm = normal_matrix(m);
    // normal_matrix = (M⁻¹)ᵀ для 3×3; транспонируем обратно.
    let mut r = IDENTITY;
    for row in 0..3 {
        for col in 0..3 {
            r[col * 4 + row] = nm[row * 4 + col];
        }
    }
    let t = transform_dir(&r, [m[12], m[13], m[14]]);
    r[12] = -t[0];
    r[13] = -t[1];
    r[14] = -t[2];
    r
}

fn vec3(v: Option<&Value>) -> Option<[f32; 3]> {
    match v? {
        Value::Vector3(x) => Some(*x),
        _ => None,
    }
}

impl Skeleton {
    /// Скелет из архива SkeletonComponent (None — костей нет).
    pub fn from_component(c: &KeyedArchive) -> Option<Skeleton> {
        let arch = c.get_archive("joints")?;
        let mut joints = Vec::new();
        for (_, v) in arch.indexed() {
            let Some(j) = v.as_archive() else { continue };
            let bind = j.get("joint.bindPose").or(j.get("joint.bindTransform")).and_then(|v| v.as_matrix4()).unwrap_or(IDENTITY);
            // Без обратной матрицы в файле — посчитаем по цепочке родителей ниже.
            let inv_bind = j.get("joint.invBindPose").or(j.get("joint.bindTransformInv")).and_then(|v| v.as_matrix4()).unwrap_or([f32::NAN; 16]);
            joints.push(Joint {
                name: j.get_str("joint.name").unwrap_or("").to_string(),
                uid: j.get_str("joint.uid").unwrap_or("").to_string(),
                parent: j.get_u64("joint.parentIndex").map(|p| p as usize),
                bind,
                inv_bind,
                bbox_min: vec3(j.get("joint.bbox.min")).unwrap_or([0.0; 3]),
                bbox_max: vec3(j.get("joint.bbox.max")).unwrap_or([0.0; 3]),
                rest: Trs::from_matrix(&bind),
                bind_model: bind,
            });
        }
        if joints.is_empty() {
            return None;
        }
        let n = joints.len();
        // Родитель вне списка (0xFFFFFF) или сам себе — корень.
        for i in 0..n {
            if joints[i].parent.is_some_and(|p| p >= n || p == i) {
                joints[i].parent = None;
            }
        }
        // Обход: родитель раньше детей; кольца разрываются (кость становится корнем).
        let mut order = Vec::with_capacity(n);
        let mut state = vec![0u8; n];
        for start in 0..n {
            let mut chain = Vec::new();
            let mut cur = Some(start);
            while let Some(c) = cur {
                if state[c] == 2 {
                    break;
                }
                if state[c] == 1 {
                    joints[c].parent = None;
                    break;
                }
                state[c] = 1;
                chain.push(c);
                cur = joints[c].parent;
            }
            for &c in chain.iter().rev() {
                state[c] = 2;
                order.push(c);
            }
        }
        for &i in &order {
            if let Some(p) = joints[i].parent {
                joints[i].bind_model = mat_mul(&joints[p].bind_model, &joints[i].bind);
            }
            if joints[i].inv_bind[0].is_nan() {
                joints[i].inv_bind = affine_inverse(&joints[i].bind_model);
            }
        }
        Some(Skeleton { joints, order })
    }

    /// Дорожка анимации для каждой кости (по uid, затем по имени).
    pub fn bind_clip(&self, clip: &Clip) -> Vec<Option<usize>> {
        self.joints.iter().map(|j| clip.track_for(&j.uid, &j.name)).collect()
    }

    /// Поза привязки: кости как в файле, вершины на месте.
    pub fn rest_pose(&self) -> Pose {
        self.pose_at(&Clip::default(), &[], 0.0)
    }

    /// Поза в момент `t` анимации; `binding` — из [`Skeleton::bind_clip`].
    /// Кость без дорожки стоит как в позе привязки (относительно родителя).
    pub fn pose_at(&self, clip: &Clip, binding: &[Option<usize>], t: f32) -> Pose {
        let n = self.joints.len();
        let mut joints = vec![IDENTITY; n];
        for &j in &self.order {
            let jt = &self.joints[j];
            let local = match binding.get(j).copied().flatten().and_then(|k| clip.tracks.get(k)) {
                Some(tr) => tr.sample(t, &jt.rest).matrix(),
                None => jt.bind,
            };
            joints[j] = match jt.parent {
                Some(p) => mat_mul(&joints[p], &local),
                None => local,
            };
        }
        let skin = (0..n).map(|j| mat_mul(&joints[j], &self.joints[j].inv_bind)).collect();
        Pose { joints, skin }
    }
}

impl Pose {
    /// Габариты кожи в пространстве модели: габариты костей, перенесённые позой.
    /// None — у костей нет габаритов.
    pub fn bounds(&self, sk: &Skeleton) -> Option<([f32; 3], [f32; 3])> {
        let mut mn = [f32::MAX; 3];
        let mut mx = [f32::MIN; 3];
        let mut any = false;
        for (j, jt) in sk.joints.iter().enumerate() {
            if jt.bbox_min == jt.bbox_max {
                continue;
            }
            let Some(m) = self.joints.get(j) else { continue };
            for c in 0..8 {
                let v = [
                    if c & 1 == 0 { jt.bbox_min[0] } else { jt.bbox_max[0] },
                    if c & 2 == 0 { jt.bbox_min[1] } else { jt.bbox_max[1] },
                    if c & 4 == 0 { jt.bbox_min[2] } else { jt.bbox_max[2] },
                ];
                let p = transform_point(m, v);
                for k in 0..3 {
                    mn[k] = mn[k].min(p[k]);
                    mx[k] = mx[k].max(p[k]);
                }
                any = true;
            }
        }
        any.then_some((mn, mx))
    }
}

/// Вершины сетки, перенесённые костями: положения и нормали. `targets` — кости батча
/// (номера в скелете), `skin` — матрицы скиннинга позы. Вершины без костей или с
/// костью вне списка остаются на месте.
pub fn skin_vertices(md: &MeshData, targets: &[u32], skin: &[[f32; 16]]) -> (Vec<[f32; 3]>, Vec<[f32; 3]>) {
    let n = md.positions.len();
    let mut pos = Vec::with_capacity(n);
    let mut nrm = Vec::with_capacity(n);
    for i in 0..n {
        let p = md.positions[i];
        let nn = md.normals.get(i).copied().unwrap_or([0.0, 0.0, 1.0]);
        let (Some(js), Some(ws)) = (md.joints.get(i), md.weights.get(i)) else {
            pos.push(p);
            nrm.push(nn);
            continue;
        };
        let mut ap = [0f32; 3];
        let mut an = [0f32; 3];
        let mut sum = 0.0;
        for k in 0..4 {
            let w = ws[k];
            if w <= 0.0 {
                continue;
            }
            let Some(m) = targets.get(js[k] as usize).and_then(|&t| skin.get(t as usize)) else { continue };
            let q = transform_point(m, p);
            let d = transform_dir(m, nn);
            for c in 0..3 {
                ap[c] += w * q[c];
                an[c] += w * d[c];
            }
            sum += w;
        }
        if sum < 1e-6 {
            pos.push(p);
            nrm.push(nn);
            continue;
        }
        pos.push([ap[0] / sum, ap[1] / sum, ap[2] / sum]);
        let l = (an[0] * an[0] + an[1] * an[1] + an[2] * an[2]).sqrt();
        nrm.push(if l > 1e-12 { [an[0] / l, an[1] / l, an[2] / l] } else { nn });
    }
    (pos, nrm)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anim::{Channel, Track};
    use crate::ka::KeyedArchive;

    fn translate(t: [f32; 3]) -> [f32; 16] {
        let mut m = IDENTITY;
        m[12] = t[0];
        m[13] = t[1];
        m[14] = t[2];
        m
    }

    /// Кость как в файле: поза привязки относительно родителя, обратная — к позе в модели.
    fn joint_archive(name: &str, parent: u32, local: [f32; 16], model: [f32; 16]) -> KeyedArchive {
        KeyedArchive {
            entries: vec![
                ("joint.name".into(), Value::FastName(name.into())),
                ("joint.uid".into(), Value::FastName(format!("node-{name}"))),
                ("joint.parentIndex".into(), Value::UInt32(parent)),
                ("joint.bindPose".into(), Value::Matrix4(local)),
                ("joint.invBindPose".into(), Value::Matrix4(affine_inverse(&model))),
                ("joint.bbox.min".into(), Value::Vector3([-0.5, -0.5, -0.5])),
                ("joint.bbox.max".into(), Value::Vector3([0.5, 0.5, 0.5])),
            ],
            ..Default::default()
        }
    }

    /// Две кости столбиком: корень в (1,0,0), ребёнок на 2 выше него — в (1,0,2).
    fn two_bones() -> Skeleton {
        let joints = KeyedArchive {
            entries: vec![
                ("0000".into(), Value::Archive(Box::new(joint_archive("root", 0xFF_FFFF, translate([1.0, 0.0, 0.0]), translate([1.0, 0.0, 0.0]))))),
                ("0001".into(), Value::Archive(Box::new(joint_archive("tip", 0, translate([0.0, 0.0, 2.0]), translate([1.0, 0.0, 2.0]))))),
            ],
            ..Default::default()
        };
        let c = KeyedArchive { entries: vec![("joints".into(), Value::Archive(Box::new(joints)))], ..Default::default() };
        Skeleton::from_component(&c).unwrap()
    }

    #[test]
    fn affine_inverse_undoes_the_matrix() {
        let m = Trs { t: [3.0, -1.0, 2.0], q: [0.2, 0.3, -0.1, 0.927], s: [1.5; 3] }.matrix();
        let id = mat_mul(&m, &affine_inverse(&m));
        for k in 0..16 {
            assert!((id[k] - IDENTITY[k]).abs() < 1e-4, "{id:?}");
        }
    }

    #[test]
    fn rest_pose_keeps_vertices_and_child_follows_parent() {
        let sk = two_bones();
        assert_eq!(sk.joints[1].parent, Some(0));
        assert_eq!(sk.joints[0].parent, None);
        // Пустая анимация: кости в позе привязки, скиннинг — единичный.
        let empty = Clip::default();
        let p = sk.pose_at(&empty, &sk.bind_clip(&empty), 0.0);
        for m in &p.skin {
            for k in 0..16 {
                assert!((m[k] - IDENTITY[k]).abs() < 1e-5);
            }
        }
        // Поза привязки в модели — цепочка от корня.
        assert_eq!([sk.joints[1].bind_model[12], sk.joints[1].bind_model[13], sk.joints[1].bind_model[14]], [1.0, 0.0, 2.0]);
        // Корень повернули на 90° вокруг X (дорожка задаёт только поворот — положение
        // остаётся из позы привязки): верхняя кость уходит из (1,0,2) в (1,-2,0).
        let clip = Clip {
            duration: 1.0,
            tracks: vec![Track {
                uid: "node-root".into(),
                name: "root".into(),
                channels: vec![Channel { target: 1, dim: 4, interp: 1, times: vec![0.0], values: vec![0.70710677, 0.0, 0.0, 0.70710677] }],
            }],
            ..Default::default()
        };
        let p = sk.pose_at(&clip, &sk.bind_clip(&clip), 0.0);
        let tip = [p.joints[1][12], p.joints[1][13], p.joints[1][14]];
        assert!((tip[0] - 1.0).abs() < 1e-5 && (tip[1] + 2.0).abs() < 1e-5 && tip[2].abs() < 1e-5, "{tip:?}");
        // Вершина на верхней кости (жёсткая привязка) идёт за ней, на корне — поворачивается на месте.
        let md = MeshData {
            positions: vec![[1.0, 0.0, 2.5], [1.0, 0.0, 1.0]],
            normals: vec![[0.0, 0.0, 1.0]; 2],
            joints: vec![[1, 0, 0, 0], [0, 0, 0, 0]],
            weights: vec![[1.0, 0.0, 0.0, 0.0]; 2],
            ..Default::default()
        };
        let (pos, nrm) = skin_vertices(&md, &[0, 1], &p.skin);
        assert!((pos[0][0] - 1.0).abs() < 1e-5 && (pos[0][1] + 2.5).abs() < 1e-5 && pos[0][2].abs() < 1e-5, "{:?}", pos[0]);
        assert!((pos[1][1] + 1.0).abs() < 1e-5, "{:?}", pos[1]);
        assert!((nrm[0][1] + 1.0).abs() < 1e-5, "{:?}", nrm[0]);
        // Габариты кожи — по габаритам костей в новой позе.
        let (mn, mx) = p.bounds(&sk).unwrap();
        assert!(mn[1] < -2.4 && mx[1] > 0.4, "{mn:?} {mx:?}");
    }

    #[test]
    fn weights_blend_between_bones() {
        let sk = two_bones();
        let clip = Clip {
            duration: 1.0,
            tracks: vec![Track {
                uid: "node-tip".into(),
                name: "tip".into(),
                channels: vec![Channel { target: 0, dim: 3, interp: 0, times: vec![0.0], values: vec![1.0, 0.0, 2.0] }],
            }],
            ..Default::default()
        };
        let p = sk.pose_at(&clip, &sk.bind_clip(&clip), 0.0);
        let md = MeshData {
            positions: vec![[1.0, 0.0, 2.0]],
            normals: vec![[0.0, 0.0, 1.0]],
            joints: vec![[0, 1, 0, 0]],
            weights: vec![[0.5, 0.5, 0.0, 0.0]],
            ..Default::default()
        };
        // Половина веса на неподвижном корне, половина на кости, сдвинутой на 1 по X.
        let (pos, _) = skin_vertices(&md, &[0, 1], &p.skin);
        assert!((pos[0][0] - 1.5).abs() < 1e-5 && (pos[0][2] - 2.0).abs() < 1e-5, "{:?}", pos[0]);
    }
}
