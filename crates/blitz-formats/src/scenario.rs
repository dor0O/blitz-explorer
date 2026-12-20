//! Сценарий сцены: что в ней движется и что происходит по событиям.
//! Всё лежит в компонентах сущностей SC2 (проверено на картах 11.22):
//! * ActionComponent — действия «0000», «0001»… с полями `act.*`;
//! * AnimationComponent — движение сущности по ключам: `animation` — id узла
//!   AnimationData в `#dataNodes`, `animationTimeScale`, `repeatsCount`;
//! * AnimationData — `duration`, `invPose`, `keyCount`, `key_N_time/translation/rotation/scale`;
//! * StateSwitcherComponent — состояния объекта: `ssc.stateN` — имя дочерней сущности,
//!   `ssc.activeState`; у разрушаемых объектов 0 — целый, 1 — обломки;
//! * CollisionTypeComponent — `CollisionType`, `Health`, `FallingType`, `MaterialKind`;
//! * MotionComponent — скелетная анимация из файла .anim;
//! * ParticleEffectComponent и SoundComponent — эффекты и звуки (здесь только отмечаются).

use std::collections::HashMap;

use crate::ka::{KeyedArchive, Value};
use crate::sc2::{mat_mul, trs_matrix, Scene, IDENTITY};

/// Цель действия «сама сущность».
pub const SELF_TARGET: &str = "*** Self ***";

/// Что делает действие (`act.type`). Значения выведены по всем картам 11.22
/// из того, на какие компоненты направлены действия каждого типа.
pub mod kind {
    /// Запустить эффект частиц (цель — ParticleEffectComponent).
    pub const PARTICLE_START: u32 = 1;
    /// Запустить звук (цель — SoundComponent).
    pub const SOUND_START: u32 = 2;
    /// Остановить эффект.
    pub const PARTICLE_STOP: u32 = 4;
    /// Остановить звук.
    pub const SOUND_STOP: u32 = 5;
    /// Запустить анимацию (AnimationComponent или MotionComponent).
    pub const ANIMATION_START: u32 = 6;
    /// Остановить анимацию.
    pub const ANIMATION_STOP: u32 = 7;
    /// Включить состояние `act.switchIndex` у переключателя.
    pub const SWITCH_STATE: u32 = 9;
    /// Послать событие `act.eventToTrigger`.
    pub const TRIGGER_EVENT: u32 = 10;
    /// Послать событие `act.eventToTrigger` цели.
    pub const TRIGGER_TARGET_EVENT: u32 = 11;
}

/// Когда срабатывает действие (`act.event`).
pub mod event {
    /// Сцена загружена — начало боя (с задержкой `act.delay`).
    pub const ADDED_TO_SCENE: u32 = 1;
    /// Своё событие игры `act.userEventId`: «start», «touch», «onBattleStart», «onDestroy»…
    pub const CUSTOM: u32 = 2;
    /// Анимация сущности закончилась.
    pub const ANIMATION_END: u32 = 3;
    /// Переключатель включил состояние `act.stateActivated` (−1 — любое).
    pub const STATE_ACTIVATED: u32 = 11;
}

/// Типы столкновений (`CollisionType`), у которых объект падает от удара:
/// 5 — фонари, столбы, светофоры, кактусы; 8 — деревья и кусты.
pub fn falls(collision_kind: i32) -> bool {
    collision_kind == 5 || collision_kind == 8
}

/// Типы столкновений целого разрушаемого объекта (состояние 0 переключателя):
/// 3 — твёрдые (ящики, заборы, машины), 4 — хрупкие (палатки, корзины).
pub fn breakable(collision_kind: i32) -> bool {
    collision_kind == 3 || collision_kind == 4
}

/// Длительность скелетной анимации из заголовка файла .anim:
/// «DVAF», u32 версия, u32, u32 размер, f32 длительность (проверено на worm_main.anim).
pub fn anim_file_duration(data: &[u8]) -> Option<f32> {
    if data.len() < 20 || &data[..4] != b"DVAF" {
        return None;
    }
    let d = f32::from_le_bytes(data[16..20].try_into().ok()?);
    (d.is_finite() && d > 0.0 && d < 3600.0).then_some(d)
}

#[derive(Debug, Clone, Default)]
pub struct Action {
    /// `act.event` — по какому событию срабатывает.
    pub event: u32,
    /// `act.type` — что делает.
    pub kind: u32,
    /// `act.entityName`: «*** Self ***», имя или путь «A->B».
    pub target: String,
    pub delay: f32,
    pub delay_variation: f32,
    /// Для события «включилось состояние»: какое (−1 — любое).
    pub state_activated: i32,
    /// Для переключения состояния: какое включить.
    pub switch_index: i32,
    pub stop_after_repeats: i32,
    pub stop_when_empty: bool,
    pub user_event: String,
    pub event_to_trigger: String,
    pub motion_speed: f32,
    pub motion_frame_time: f32,
    /// Найденная цель.
    pub target_entity: Option<usize>,
}

fn parse_action(a: &KeyedArchive) -> Action {
    Action {
        event: a.get_u64("act.event").unwrap_or(0) as u32,
        kind: a.get_u64("act.type").unwrap_or(0) as u32,
        target: a.get_str("act.entityName").unwrap_or("").to_string(),
        delay: a.get_f32("act.delay").unwrap_or(0.0),
        delay_variation: a.get_f32("act.delayVariation").unwrap_or(0.0),
        state_activated: a.get_i64("act.stateActivated").unwrap_or(-1) as i32,
        switch_index: a.get_i64("act.switchIndex").unwrap_or(-1) as i32,
        stop_after_repeats: a.get_i64("act.stopAfterNRepeats").unwrap_or(-1) as i32,
        stop_when_empty: a.get_bool("act.stopWhenEmpty").unwrap_or(false),
        user_event: a.get_str("act.userEventId").unwrap_or("").to_string(),
        event_to_trigger: a.get_str("act.eventToTrigger").unwrap_or("").to_string(),
        motion_speed: a.get_f32("act.motionSpeed").unwrap_or(1.0),
        motion_frame_time: a.get_f32("act.motionFrameTime").unwrap_or(0.0),
        target_entity: None,
    }
}

/// Ключ анимации: момент времени и положение (перенос, кватернион x y z w, масштаб).
#[derive(Debug, Clone, Copy)]
pub struct AnimKey {
    pub time: f32,
    pub translation: [f32; 3],
    pub rotation: [f32; 4],
    pub scale: [f32; 3],
}

/// Узел AnimationData: ключи движения одной сущности.
#[derive(Debug, Clone, Default)]
pub struct AnimationData {
    pub id: u64,
    pub duration: f32,
    pub inv_pose: [f32; 16],
    pub keys: Vec<AnimKey>,
}

fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// Сферическая интерполяция кватернионов (короткой дугой).
pub fn slerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let mut d = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    let mut b = b;
    if d < 0.0 {
        d = -d;
        b = [-b[0], -b[1], -b[2], -b[3]];
    }
    let (ka, kb) = if d > 0.9995 {
        (1.0 - t, t)
    } else {
        let th = d.clamp(-1.0, 1.0).acos();
        let s = th.sin();
        (((1.0 - t) * th).sin() / s, (t * th).sin() / s)
    };
    let q = [a[0] * ka + b[0] * kb, a[1] * ka + b[1] * kb, a[2] * ka + b[2] * kb, a[3] * ka + b[3] * kb];
    let l = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt().max(1e-20);
    [q[0] / l, q[1] / l, q[2] / l, q[3] / l]
}

impl AnimationData {
    /// Ключ в момент `t` (секунды от начала): между ключами — линейно, поворот — по дуге.
    pub fn key_at(&self, t: f32) -> Option<AnimKey> {
        let first = self.keys.first()?;
        let i = self.keys.partition_point(|k| k.time <= t);
        if i == 0 {
            return Some(*first);
        }
        if i >= self.keys.len() {
            return self.keys.last().copied();
        }
        let (a, b) = (&self.keys[i - 1], &self.keys[i]);
        let span = b.time - a.time;
        let k = if span > 1e-9 { ((t - a.time) / span).clamp(0.0, 1.0) } else { 0.0 };
        Some(AnimKey {
            time: t,
            translation: lerp3(a.translation, b.translation, k),
            rotation: slerp(a.rotation, b.rotation, k),
            scale: lerp3(a.scale, b.scale, k),
        })
    }

    /// Матрица анимации (столбцовая): сначала invPose, затем ключ.
    /// Применяется к сущности раньше её собственной матрицы: мир = родитель · своя · анимация.
    pub fn matrix_at(&self, t: f32) -> [f32; 16] {
        match self.key_at(t) {
            Some(k) => mat_mul(&trs_matrix(k.translation, k.rotation, k.scale), &self.inv_pose),
            None => IDENTITY,
        }
    }
}

fn parse_animation_data(a: &KeyedArchive) -> Option<AnimationData> {
    let id = match a.get("#id")? {
        Value::ByteArray(b) if b.len() >= 8 => u64::from_le_bytes(b[..8].try_into().ok()?),
        other => other.as_u64()?,
    };
    let count = a.get_i64("keyCount").unwrap_or(0).clamp(0, 1_000_000) as usize;
    let mut keys = vec![AnimKey { time: 0.0, translation: [0.0; 3], rotation: [0.0, 0.0, 0.0, 1.0], scale: [1.0; 3] }; count];
    let mut seen = vec![false; count];
    // Ключи «key_<номер>_<поле>» идут в архиве по алфавиту — разбираем за один проход.
    for (k, v) in &a.entries {
        let Some(rest) = k.strip_prefix("key_") else { continue };
        let Some((num, field)) = rest.split_once('_') else { continue };
        let Ok(i) = num.parse::<usize>() else { continue };
        let Some(key) = keys.get_mut(i) else { continue };
        seen[i] = true;
        match (field, v) {
            ("time", v) => key.time = v.as_f32().unwrap_or(0.0),
            ("translation", Value::Vector3(t)) => key.translation = *t,
            ("rotation", Value::Vector4(q)) => key.rotation = *q,
            ("scale", Value::Vector3(s)) => key.scale = *s,
            _ => {}
        }
    }
    let mut keys: Vec<AnimKey> = keys.into_iter().zip(seen).filter(|(_, s)| *s).map(|(k, _)| k).collect();
    keys.sort_by(|a, b| a.time.total_cmp(&b.time));
    Some(AnimationData {
        id,
        duration: a.get_f32("duration").unwrap_or_else(|| keys.last().map(|k| k.time).unwrap_or(0.0)),
        inv_pose: a.get("invPose").and_then(|v| v.as_matrix4()).unwrap_or(IDENTITY),
        keys,
    })
}

/// AnimationComponent: какое движение и сколько раз.
#[derive(Debug, Clone, Copy, Default)]
pub struct AnimRef {
    pub data: u64,
    pub time_scale: f32,
    /// 0 и 0xFFFFFFFF — без конца.
    pub repeats: u32,
}

/// StateSwitcherComponent: состояния — дочерние сущности.
#[derive(Debug, Clone, Default)]
pub struct Switcher {
    pub states: Vec<String>,
    pub active: i32,
    /// Найденные сущности состояний (по порядку `states`).
    pub nodes: Vec<Option<usize>>,
}

/// CollisionTypeComponent.
#[derive(Debug, Clone, Copy, Default)]
pub struct Collision {
    pub kind: i32,
    pub health: i32,
    pub falling: i32,
    pub material: i32,
    pub density: f32,
}

/// MotionComponent: скелетная анимация.
#[derive(Debug, Clone, Default)]
pub struct Motion {
    pub file: String,
    pub rate: f32,
    /// 0 — без конца.
    pub repeats: u32,
    pub rewind: bool,
    /// Длительность из файла .anim (заполняет загрузчик сцены, если файл найден).
    pub length: Option<f32>,
    /// Сама анимация (заполняет загрузчик сцены; одна на всех, кто ссылается на файл).
    pub clip: Option<std::sync::Arc<crate::anim::Clip>>,
}

/// ParticleEffectComponent.
#[derive(Debug, Clone, Copy, Default)]
pub struct Particles {
    pub duration: f32,
    pub repeats: u32,
    pub emitters: usize,
}

#[derive(Debug, Clone, Default)]
pub struct EntityScript {
    pub actions: Vec<Action>,
    pub animation: Option<AnimRef>,
    pub switcher: Option<Switcher>,
    pub collision: Option<Collision>,
    pub motion: Option<Motion>,
    /// SkeletonComponent: кости скин-сетки этой сущности.
    pub skeleton: Option<std::sync::Arc<crate::skeleton::Skeleton>>,
    pub particles: Option<Particles>,
    /// События звука (wwise eventName).
    pub sounds: Vec<String>,
    pub speedtree: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Scenario {
    /// По номеру сущности сцены (совпадает с номером узла модели).
    pub entities: Vec<EntityScript>,
    pub animations: HashMap<u64, AnimationData>,
    pub warnings: Vec<String>,
}

/// Найти сущность по имени: сначала сам `root`, затем его потомки в глубину.
pub fn find_in_subtree(scene: &Scene, root: usize, name: &str) -> Option<usize> {
    let mut stack = vec![root];
    while let Some(i) = stack.pop() {
        let e = &scene.entities[i];
        if e.name == name {
            return Some(i);
        }
        stack.extend(e.children.iter().rev());
    }
    None
}

fn resolve_path(scene: &Scene, root: usize, segs: &[&str]) -> Option<usize> {
    let mut cur = root;
    for s in segs {
        cur = find_in_subtree(scene, cur, s)?;
    }
    Some(cur)
}

/// Цель действия: «*** Self ***» — сама сущность; имя или путь «A->B» ищется
/// сначала внутри неё, затем у её предков (так червь на Эль-Аламейне обращается
/// к своему переключателю-родителю), затем по всей сцене.
pub fn resolve_target(scene: &Scene, owner: usize, target: &str) -> Option<usize> {
    let t = target.trim();
    if t.is_empty() || t == SELF_TARGET {
        return Some(owner);
    }
    let segs: Vec<&str> = t.split("->").map(str::trim).filter(|s| !s.is_empty()).collect();
    if segs.is_empty() {
        return Some(owner);
    }
    let mut cur = Some(owner);
    while let Some(c) = cur {
        if let Some(i) = resolve_path(scene, c, &segs) {
            return Some(i);
        }
        cur = scene.entities[c].parent;
    }
    scene.roots.iter().find_map(|&r| resolve_path(scene, r, &segs))
}

fn component_list(a: &KeyedArchive) -> Vec<&KeyedArchive> {
    match a.get_archive("components") {
        Some(c) => c.indexed().filter_map(|(_, v)| v.as_archive()).collect(),
        None => Vec::new(),
    }
}

impl Scenario {
    pub fn from_scene(scene: &Scene) -> Scenario {
        let mut s = Scenario { entities: vec![EntityScript::default(); scene.entities.len()], ..Default::default() };
        for n in &scene.other_nodes {
            if n.get_str("##name") == Some("AnimationData") {
                match parse_animation_data(n) {
                    Some(a) => {
                        s.animations.insert(a.id, a);
                    }
                    None => s.warnings.push("узел AnimationData без #id — пропущен".into()),
                }
            }
        }
        let mut unresolved: Vec<String> = Vec::new();
        for (i, e) in scene.entities.iter().enumerate() {
            let es = &mut s.entities[i];
            for c in component_list(&e.archive) {
                match c.get_str("comp.typename").unwrap_or("") {
                    "ActionComponent" => {
                        for (_, v) in c.indexed() {
                            if let Some(a) = v.as_archive() {
                                es.actions.push(parse_action(a));
                            }
                        }
                    }
                    "AnimationComponent" => {
                        es.animation = Some(AnimRef {
                            data: c.get_u64("animation").unwrap_or(0),
                            time_scale: c.get_f32("animationTimeScale").unwrap_or(1.0),
                            repeats: c.get_u64("repeatsCount").unwrap_or(1) as u32,
                        });
                    }
                    "StateSwitcherComponent" => {
                        let n = c.get_u64("ssc.statesCount").unwrap_or(0).min(64) as usize;
                        let states: Vec<String> = (0..n).map(|k| c.get_str(&format!("ssc.state{k}")).unwrap_or("").to_string()).collect();
                        es.switcher = Some(Switcher { states, active: c.get_i64("ssc.activeState").unwrap_or(0) as i32, nodes: Vec::new() });
                    }
                    "CollisionTypeComponent" => {
                        es.collision = Some(Collision {
                            kind: c.get_i64("CollisionType").unwrap_or(-1) as i32,
                            health: c.get_i64("Health").unwrap_or(0) as i32,
                            falling: c.get_i64("FallingType").unwrap_or(0) as i32,
                            material: c.get_i64("MaterialKind").unwrap_or(0) as i32,
                            density: c.get_f32("Density").unwrap_or(0.0),
                        });
                    }
                    "MotionComponent" => {
                        es.motion = Some(Motion {
                            file: c.get_str("motion.filepath").unwrap_or("").to_string(),
                            rate: c.get_f32("motion.playbackRate").unwrap_or(1.0),
                            repeats: c.get_u64("simpleMotion.repeatsCount").unwrap_or(1) as u32,
                            rewind: c.get_bool("simpleMotion.rewindOnFinish").unwrap_or(false),
                            length: None,
                            clip: None,
                        });
                    }
                    "SkeletonComponent" => {
                        es.skeleton = crate::skeleton::Skeleton::from_component(c).map(std::sync::Arc::new);
                    }
                    "ParticleEffectComponent" => {
                        es.particles = Some(Particles {
                            duration: c.get_f32("pe.effectDuration").unwrap_or(0.0),
                            repeats: c.get_u64("pe.repeatsCount").unwrap_or(0) as u32,
                            emitters: c.get_vector("pe.emitters").map(|v| v.len()).unwrap_or(0),
                        });
                    }
                    "SoundComponent" => {
                        for (_, v) in c.indexed() {
                            if let Some(ev) = v.as_archive().and_then(|x| x.get_archive("wwise")).and_then(|w| w.get_str("eventName")) {
                                es.sounds.push(ev.to_string());
                            }
                        }
                    }
                    "SpeedTreeComponent" => es.speedtree = true,
                    _ => {}
                }
            }
        }
        // Цели действий и сущности состояний.
        for i in 0..scene.entities.len() {
            let mut actions = std::mem::take(&mut s.entities[i].actions);
            for a in &mut actions {
                a.target_entity = resolve_target(scene, i, &a.target);
                if a.target_entity.is_none() && unresolved.len() < 50 {
                    unresolved.push(format!("{} → «{}»", scene.entities[i].name, a.target));
                }
            }
            s.entities[i].actions = actions;
            if let Some(sw) = s.entities[i].switcher.as_mut() {
                // Состояния — потомки переключателя (обычно прямые дети).
                sw.nodes = sw
                    .states
                    .iter()
                    .map(|name| scene.entities[i].children.iter().copied().find(|&c| scene.entities[c].name == *name).or_else(|| {
                        scene.entities[i].children.iter().find_map(|&c| find_in_subtree(scene, c, name))
                    }))
                    .collect();
            }
        }
        if !unresolved.is_empty() {
            s.warnings.push(format!("не найдены цели действий: {}", unresolved.len()));
            s.warnings.extend(unresolved.into_iter().take(10).map(|u| format!("  цель не найдена: {u}")));
        }
        s
    }

    /// Есть ли в сцене что запускать.
    pub fn is_empty(&self) -> bool {
        self.entities.iter().all(|e| e.actions.is_empty() && e.animation.is_none() && e.switcher.is_none() && e.motion.is_none())
    }
}
