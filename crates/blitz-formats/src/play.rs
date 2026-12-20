//! Проигрывание сценария сцены без видеокарты: часы боя, события и действия,
//! анимации по ключам (самолёты, лодки, мигалки), скелетные анимации (мельницы,
//! светофоры, червь), переключение состояний (разрушение), падение деревьев и
//! столбов. Окно и командная строка берут отсюда мировые матрицы узлов, позы
//! скелетов и видимость состояний.
//!
//! Эффекты частиц и звуки сценарий запускает, но здесь они только учитываются.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, VecDeque};

use crate::model::{transform_point, Model};
use crate::sc2::{mat_mul, trs_matrix, IDENTITY};
use crate::scenario::{self, event, kind, Scenario};
use crate::skeleton::Pose;

/// Строка журнала событий: когда, с каким узлом и что.
#[derive(Debug, Clone)]
pub struct LogLine {
    pub time: f32,
    /// Узел (или `SCENE` — про всю сцену).
    pub node: usize,
    pub text: String,
}

/// Узел строки журнала, которая относится ко всей сцене.
pub const SCENE: usize = usize::MAX;

/// Чем кончился выстрел.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shot {
    /// Разрушен объект с переключателем (номер переключателя).
    Destroyed(usize),
    /// Падает дерево, столб или фонарь.
    Toppled(usize),
    /// Уже разрушен или уже упал.
    AlreadyDone(usize),
    /// Не разрушается (номер узла, в который попали).
    Solid(usize),
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    at: f32,
    seq: u64,
    owner: usize,
    action: usize,
}

impl PartialEq for Pending {
    fn eq(&self, o: &Self) -> bool {
        self.cmp(o) == Ordering::Equal
    }
}
impl Eq for Pending {}
impl PartialOrd for Pending {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Pending {
    /// Обратный порядок: BinaryHeap отдаёт самое раннее.
    fn cmp(&self, o: &Self) -> Ordering {
        o.at.total_cmp(&self.at).then(o.seq.cmp(&self.seq))
    }
}

#[derive(Debug, Clone, Copy)]
struct Running {
    node: usize,
    data: u64,
    start: f32,
    scale: f32,
    repeats: u32,
}

#[derive(Debug, Clone)]
struct MotionRun {
    node: usize,
    start: f32,
    /// Когда закончится (None — по кругу без конца).
    end: Option<f32>,
    /// Секунды анимации за секунду боя.
    rate: f32,
    /// Дорожка анимации для каждой кости скелета (пусто — нечего двигать:
    /// нет скелета или файла .anim).
    binding: Vec<Option<usize>>,
}

/// Поза скелета узла и габариты кожи в ней (в пространстве узла).
#[derive(Debug, Clone)]
pub struct SkinPose {
    pub pose: Pose,
    pub bounds: Option<([f32; 3], [f32; 3])>,
}

#[derive(Debug, Clone, Copy)]
struct Fall {
    node: usize,
    pivot: [f32; 3],
    axis: [f32; 3],
    theta: f32,
    omega: f32,
    /// 3g / 2L — падение стержня длины L вокруг нижнего конца.
    k: f32,
    max: f32,
}

/// Повороты падения: угол, до которого валится объект (≈ 83°).
const FALL_MAX: f32 = 1.45;

/// Тип столкновений (CollisionTypeComponent) по-русски.
pub fn collision_name(kind: i32) -> String {
    match kind {
        0 => "нет".into(),
        3 => "разрушаемый, прочный".into(),
        4 => "разрушаемый, хрупкий".into(),
        5 => "падает от удара (столб, фонарь)".into(),
        6 => "неразрушаемый".into(),
        8 => "дерево или куст, падает".into(),
        10 => "объём".into(),
        k => format!("тип {k}"),
    }
}

/// Сколько раз идёт анимация: «по кругу», «1 раз», «3 раза», «5 раз».
pub fn repeats_word(repeats: u32) -> String {
    match repeats {
        0 | u32::MAX => "по кругу".to_string(),
        n => {
            let word = if (2..=4).contains(&(n % 10)) && !(12..=14).contains(&(n % 100)) { "раза" } else { "раз" };
            format!("{n} {word}")
        }
    }
}

/// То же для подписи после длительности: «, по кругу», «» (один раз), «, 3 раза».
pub fn repeats_text(repeats: u32) -> String {
    if repeats == 1 {
        String::new()
    } else {
        format!(", {}", repeats_word(repeats))
    }
}

/// Действие сценария по-русски: когда и что. `target` — имя цели.
pub fn describe_action(a: &scenario::Action, target: Option<&str>) -> String {
    let when = match a.event {
        event::ADDED_TO_SCENE => "при начале боя".to_string(),
        event::CUSTOM => format!("по событию «{}»", a.user_event),
        event::ANIMATION_END => "когда кончится анимация".to_string(),
        event::STATE_ACTIVATED if a.state_activated < 0 => "при смене состояния".to_string(),
        event::STATE_ACTIVATED => format!("при включении состояния {}", a.state_activated),
        e => format!("по событию {e}"),
    };
    let delay = if a.delay > 0.0 { format!(" через {:.1} с", a.delay) } else { String::new() };
    let t = match target {
        Some(n) => format!("«{n}»"),
        None => format!("«{}» (не найдена)", a.target),
    };
    let what = match a.kind {
        kind::PARTICLE_START => format!("эффект {t}"),
        kind::SOUND_START => format!("звук {t}"),
        kind::PARTICLE_STOP => format!("остановить эффект {t}"),
        kind::SOUND_STOP => format!("остановить звук {t}"),
        kind::ANIMATION_START => format!("анимация {t}"),
        kind::ANIMATION_STOP => format!("остановить анимацию {t}"),
        kind::SWITCH_STATE => format!("{t} → состояние {}", a.switch_index),
        kind::TRIGGER_EVENT | kind::TRIGGER_TARGET_EVENT => format!("событие «{}» для {t}", a.event_to_trigger),
        k => format!("действие {k} для {t}"),
    };
    format!("{when}{delay}: {what}")
}

pub struct Player {
    /// Секунды от начала боя.
    pub time: f32,
    /// Бой начат (события старта отправлены).
    pub battle: bool,
    seq: u64,
    rng: u32,
    queue: BinaryHeap<Pending>,
    anims: Vec<Running>,
    motions: Vec<MotionRun>,
    /// Позы скелетов узлов, которые сдвинула скелетная анимация (остальные
    /// скин-сетки лежат как в файле).
    poses: HashMap<usize, SkinPose>,
    skin_changed: Vec<usize>,
    falls: Vec<Fall>,
    fallen: Vec<bool>,
    /// Состояние переключателя у сущности (−1 — нет переключателя или ничего не включено).
    pub state: Vec<i32>,
    initial_state: Vec<i32>,
    /// Узел — состояние переключателя: (переключатель, номер состояния).
    state_of: Vec<Option<(usize, usize)>>,
    anim_m: Vec<Option<[f32; 16]>>,
    pre_m: Vec<Option<[f32; 16]>>,
    /// Мировые матрицы узлов сейчас.
    pub world: Vec<[f32; 16]>,
    subtree_end: Vec<usize>,
    dirty: Vec<usize>,
    changed: Vec<bool>,
    changed_list: Vec<usize>,
    /// Видимость от состояний: 1 — включённое во время игры состояние (показывать,
    /// даже если оно скрыто в файле), −1 — выключенное, 0 — как в файле.
    pub vis: Vec<i8>,
    /// Видимость изменилась — списки частей нужно пересобрать.
    pub vis_dirty: bool,
    pub log: VecDeque<LogLine>,
    pub destroyed: usize,
    pub toppled: usize,
    /// Сколько раз сценарий запускал эффекты и звуки (их нет на экране).
    pub effects_started: usize,
    pub sounds_started: usize,
}

fn translation(t: [f32; 3]) -> [f32; 16] {
    let mut m = IDENTITY;
    m[12] = t[0];
    m[13] = t[1];
    m[14] = t[2];
    m
}

/// Поворот на угол `theta` вокруг оси `axis`, проходящей через точку `pivot`.
pub fn rotation_about(pivot: [f32; 3], axis: [f32; 3], theta: f32) -> [f32; 16] {
    let (s, c) = (theta * 0.5).sin_cos();
    let r = trs_matrix([0.0; 3], [axis[0] * s, axis[1] * s, axis[2] * s, c], [1.0; 3]);
    mat_mul(&translation(pivot), &mat_mul(&r, &translation([-pivot[0], -pivot[1], -pivot[2]])))
}

impl Player {
    pub fn new(model: &Model, sc: &Scenario) -> Player {
        let n = model.nodes.len();
        let mut subtree_end = vec![0usize; n];
        for i in (0..n).rev() {
            // Узлы идут обходом в глубину: поддерево узла — непрерывный отрезок.
            subtree_end[i] = model.nodes[i].children.iter().map(|&c| subtree_end[c]).max().unwrap_or(i + 1).max(i + 1);
        }
        let mut state = vec![-1i32; n];
        let mut state_of = vec![None; n];
        for (i, e) in sc.entities.iter().enumerate().take(n) {
            if let Some(sw) = &e.switcher {
                state[i] = if sw.active >= 0 && (sw.active as usize) < sw.nodes.len() { sw.active } else { -1 };
                for (k, nd) in sw.nodes.iter().enumerate() {
                    if let Some(nd) = *nd {
                        if nd < n && state_of[nd].is_none() {
                            state_of[nd] = Some((i, k));
                        }
                    }
                }
            }
        }
        let mut p = Player {
            time: 0.0,
            battle: false,
            seq: 0,
            rng: 0x9E37_79B9,
            queue: BinaryHeap::new(),
            anims: Vec::new(),
            motions: Vec::new(),
            poses: HashMap::new(),
            skin_changed: Vec::new(),
            falls: Vec::new(),
            fallen: vec![false; n],
            initial_state: state.clone(),
            state,
            state_of,
            anim_m: vec![None; n],
            pre_m: vec![None; n],
            world: model.nodes.iter().map(|x| x.world).collect(),
            subtree_end,
            dirty: Vec::new(),
            changed: vec![false; n],
            changed_list: Vec::new(),
            vis: vec![0; n],
            vis_dirty: true,
            log: VecDeque::new(),
            destroyed: 0,
            toppled: 0,
            effects_started: 0,
            sounds_started: 0,
        };
        for i in 0..n.min(sc.entities.len()) {
            p.apply_vis(sc, i);
        }
        p
    }

    /// Вернуть всё как в файле (часы на 0, бой не начат).
    pub fn reset(&mut self, model: &Model, sc: &Scenario) {
        let touched: Vec<usize> = (0..self.world.len()).filter(|&i| self.anim_m[i].is_some() || self.pre_m[i].is_some()).collect();
        let mut fresh = Player::new(model, sc);
        for t in touched {
            for j in t..fresh.subtree_end[t] {
                if !fresh.changed[j] {
                    fresh.changed[j] = true;
                    fresh.changed_list.push(j);
                }
            }
        }
        // Скин-сетки — обратно как в файле.
        fresh.skin_changed = self.poses.keys().copied().collect();
        *self = fresh;
    }

    /// Начало боя: всё на места, затем события «сцена загружена» и «onBattleStart».
    pub fn start_battle(&mut self, model: &Model, sc: &Scenario) {
        self.reset(model, sc);
        self.battle = true;
        for (i, e) in sc.entities.iter().enumerate().take(self.world.len()) {
            for (ai, a) in e.actions.iter().enumerate() {
                let start = a.event == event::ADDED_TO_SCENE || (a.event == event::CUSTOM && a.user_event == "onBattleStart");
                // Включённое при загрузке состояние тоже считается «включившимся».
                let initial = a.event == event::STATE_ACTIVATED && self.state[i] >= 0 && (a.state_activated == self.state[i] || a.state_activated < 0);
                if start || initial {
                    self.schedule(sc, i, ai);
                }
            }
        }
        self.note(SCENE, "начало боя".to_string());
    }

    fn rand01(&mut self) -> f32 {
        // xorshift: одинаковый разброс задержек при каждом запуске.
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        (x >> 8) as f32 / (1u32 << 24) as f32
    }

    fn schedule(&mut self, sc: &Scenario, owner: usize, ai: usize) {
        let Some(a) = sc.entities.get(owner).and_then(|e| e.actions.get(ai)) else { return };
        let jitter = if a.delay_variation > 0.0 { a.delay_variation * self.rand01() } else { 0.0 };
        let at = self.time + a.delay.max(0.0) + jitter;
        self.queue.push(Pending { at, seq: self.seq, owner, action: ai });
        self.seq += 1;
    }

    /// Действия сущности по событию `ev`.
    fn entity_event(&mut self, sc: &Scenario, n: usize, ev: u32) {
        let Some(e) = sc.entities.get(n) else { return };
        for ai in 0..e.actions.len() {
            if e.actions[ai].event == ev {
                self.schedule(sc, n, ai);
            }
        }
    }

    /// Своё событие игры (userEventId) у сущности.
    pub fn custom_event(&mut self, sc: &Scenario, n: usize, name: &str) {
        let Some(e) = sc.entities.get(n) else { return };
        for ai in 0..e.actions.len() {
            let a = &e.actions[ai];
            if a.event == event::CUSTOM && a.user_event == name {
                self.schedule(sc, n, ai);
            }
        }
    }

    fn note(&mut self, node: usize, text: String) {
        self.log.push_back(LogLine { time: self.time, node, text });
        while self.log.len() > 300 {
            self.log.pop_front();
        }
    }

    /// Продвинуть часы на `dt` секунд.
    pub fn update(&mut self, dt: f32, model: &Model, sc: &Scenario) {
        let target = self.time + dt.max(0.0);
        let mut guard = 0;
        while let Some(p) = self.queue.peek().copied() {
            if p.at > target || guard > 200_000 {
                break;
            }
            self.queue.pop();
            self.time = self.time.max(p.at);
            self.fire(sc, p.owner, p.action);
            guard += 1;
        }
        self.time = target;
        self.step_anims(sc);
        self.step_motions(sc);
        self.step_falls(dt.max(0.0));
        self.flush(model);
    }

    fn fire(&mut self, sc: &Scenario, owner: usize, ai: usize) {
        let Some(a) = sc.entities.get(owner).and_then(|e| e.actions.get(ai)) else { return };
        let Some(t) = a.target_entity else { return };
        if t >= self.world.len() {
            return;
        }
        match a.kind {
            kind::ANIMATION_START => self.start_anim(sc, t, a.motion_speed, a.stop_after_repeats),
            kind::ANIMATION_STOP => self.stop_anim(t),
            kind::SWITCH_STATE => {
                if a.switch_index >= 0 {
                    self.set_state(sc, t, a.switch_index);
                }
            }
            kind::TRIGGER_EVENT | kind::TRIGGER_TARGET_EVENT => {
                if !a.event_to_trigger.is_empty() {
                    let ev = a.event_to_trigger.clone();
                    self.custom_event(sc, t, &ev);
                }
            }
            kind::PARTICLE_START => self.effects_started += 1,
            kind::SOUND_START => self.sounds_started += 1,
            _ => {}
        }
    }

    /// `stop_after` — из действия: остановить после стольких повторов (−1 — как у компонента).
    fn start_anim(&mut self, sc: &Scenario, t: usize, speed: f32, stop_after: i32) {
        let e = &sc.entities[t];
        let speed = if speed > 0.0 && speed.is_finite() { speed } else { 1.0 };
        if let Some(ar) = e.animation {
            if let Some(data) = sc.animations.get(&ar.data) {
                let scale = if ar.time_scale > 0.0 { ar.time_scale } else { 1.0 } * speed;
                let repeats = if stop_after > 0 { stop_after as u32 } else { ar.repeats };
                self.anims.retain(|r| r.node != t);
                self.anims.push(Running { node: t, data: ar.data, start: self.time, scale, repeats });
                self.note(t, format!("анимация {:.1} с{}", data.duration / scale, repeats_text(repeats)));
            }
        }
        if let Some(m) = &e.motion {
            let rate = (if m.rate > 0.0 { m.rate } else { 1.0 }) * speed;
            let repeats = if stop_after > 0 { stop_after as u32 } else { m.repeats };
            // Файла .anim нет — считаем, что движение длится 2 секунды.
            let len = m.clip.as_ref().map(|c| c.duration).or(m.length).unwrap_or(2.0).max(1e-3);
            let end = if repeats == 0 || repeats == u32::MAX { None } else { Some(self.time + len * repeats as f32 / rate) };
            let binding = match (&m.clip, &e.skeleton) {
                (Some(c), Some(sk)) => sk.bind_clip(c),
                _ => Vec::new(),
            };
            let why_still = if e.skeleton.is_none() {
                " (у объекта нет скелета — не двигается)"
            } else if m.clip.is_none() {
                " (нет файла .anim — не двигается)"
            } else if binding.iter().all(|b| b.is_none()) {
                " (кости не нашли свои дорожки — не двигается)"
            } else {
                ""
            };
            let binding = if why_still.is_empty() { binding } else { Vec::new() };
            self.motions.retain(|r| r.node != t);
            self.motions.push(MotionRun { node: t, start: self.time, end, rate, binding });
            let how = match end {
                Some(e) => format!("{:.1} с", e - self.time),
                None => "по кругу".into(),
            };
            self.note(t, format!("скелетная анимация {how}{why_still}"));
        }
    }

    fn stop_anim(&mut self, t: usize) {
        if self.anims.iter().any(|r| r.node == t) {
            self.anims.retain(|r| r.node != t);
            self.anim_m[t] = None;
            self.dirty.push(t);
        }
        self.motions.retain(|r| r.node != t);
    }

    fn step_anims(&mut self, sc: &Scenario) {
        let mut finished = Vec::new();
        for i in 0..self.anims.len() {
            let r = self.anims[i];
            let Some(data) = sc.animations.get(&r.data) else { continue };
            let dur = data.duration.max(1e-3);
            let local = ((self.time - r.start) * r.scale).max(0.0);
            let endless = r.repeats == 0 || r.repeats == u32::MAX;
            self.anim_m[r.node] = if !endless && local >= dur * r.repeats as f32 {
                finished.push(r.node);
                // Как в DAVA: после последнего повтора объект возвращается на своё место.
                None
            } else {
                Some(data.matrix_at(local % dur))
            };
            self.dirty.push(r.node);
        }
        if !finished.is_empty() {
            self.anims.retain(|r| !finished.contains(&r.node));
            for n in finished {
                self.note(n, "анимация закончилась".into());
                self.entity_event(sc, n, event::ANIMATION_END);
            }
        }
    }

    fn step_motions(&mut self, sc: &Scenario) {
        let now = self.time;
        let mut done = Vec::new();
        let mut posed = Vec::new();
        for r in &self.motions {
            let finished = r.end.is_some_and(|e| now >= e);
            if finished {
                done.push(r.node);
            }
            if r.binding.is_empty() {
                continue;
            }
            let e = &sc.entities[r.node];
            let (Some(m), Some(sk)) = (&e.motion, &e.skeleton) else { continue };
            let Some(clip) = &m.clip else { continue };
            let dur = clip.duration.max(1e-3);
            // Как в DAVA: после последнего повтора поза остаётся на последнем кадре,
            // а с rewindOnFinish — возвращается к началу.
            let t = if finished {
                if m.rewind {
                    0.0
                } else {
                    dur
                }
            } else {
                (((now - r.start) * r.rate).max(0.0)) % dur
            };
            let pose = sk.pose_at(clip, &r.binding, t);
            let bounds = pose.bounds(sk);
            posed.push((r.node, SkinPose { pose, bounds }));
        }
        for (n, p) in posed {
            self.poses.insert(n, p);
            self.skin_changed.push(n);
        }
        if !done.is_empty() {
            self.motions.retain(|m| !done.contains(&m.node));
            for n in done {
                self.note(n, "скелетная анимация закончилась".into());
                self.entity_event(sc, n, event::ANIMATION_END);
            }
        }
    }

    /// Поза скелета узла (None — скин-сетка лежит как в файле).
    pub fn pose(&self, node: usize) -> Option<&SkinPose> {
        self.poses.get(&node)
    }

    /// Узлы, у которых сменилась поза скелета с прошлого вызова.
    pub fn take_skin_changed(&mut self) -> Vec<usize> {
        let mut v = std::mem::take(&mut self.skin_changed);
        v.sort_unstable();
        v.dedup();
        v
    }

    /// Время от начала скелетной анимации узла (если она идёт).
    pub fn motion_time(&self, node: usize) -> Option<f32> {
        self.motions.iter().find(|m| m.node == node).map(|m| self.time - m.start)
    }

    fn step_falls(&mut self, dt: f32) {
        if self.falls.is_empty() {
            return;
        }
        let steps = (dt / 0.004).ceil().clamp(1.0, 2000.0) as usize;
        let h = dt / steps as f32;
        for f in &mut self.falls {
            for _ in 0..steps {
                if f.theta >= f.max {
                    break;
                }
                f.omega += f.k * f.theta.sin() * h;
                f.theta = (f.theta + f.omega * h).min(f.max);
            }
            self.pre_m[f.node] = Some(rotation_about(f.pivot, f.axis, f.theta));
            self.dirty.push(f.node);
        }
        self.falls.retain(|f| f.theta < f.max);
    }

    /// Пересчитать мировые матрицы поддеревьев, которые сдвинулись.
    fn flush(&mut self, model: &Model) {
        if self.dirty.is_empty() {
            return;
        }
        let mut d = std::mem::take(&mut self.dirty);
        d.sort_unstable();
        d.dedup();
        let mut covered = 0;
        for root in d {
            if root < covered || root >= self.world.len() {
                continue;
            }
            let end = self.subtree_end[root];
            for j in root..end {
                let parent = model.nodes[j].parent.map(|p| self.world[p]).unwrap_or(IDENTITY);
                let mut w = mat_mul(&parent, &model.nodes[j].local);
                if let Some(a) = &self.anim_m[j] {
                    w = mat_mul(&w, a);
                }
                if let Some(p) = &self.pre_m[j] {
                    w = mat_mul(p, &w);
                }
                self.world[j] = w;
                if !self.changed[j] {
                    self.changed[j] = true;
                    self.changed_list.push(j);
                }
            }
            covered = end;
        }
    }

    /// Узлы, которые сдвинулись с прошлого вызова.
    pub fn take_changed(&mut self) -> Vec<usize> {
        for &i in &self.changed_list {
            self.changed[i] = false;
        }
        std::mem::take(&mut self.changed_list)
    }

    /// Что-то движется или ждёт своего времени.
    pub fn busy(&self) -> bool {
        !self.anims.is_empty() || !self.falls.is_empty() || !self.queue.is_empty() || !self.motions.is_empty()
    }

    pub fn running_animations(&self) -> usize {
        self.anims.len() + self.motions.len()
    }

    fn apply_vis(&mut self, sc: &Scenario, sw: usize) {
        let Some(s) = sc.entities.get(sw).and_then(|e| e.switcher.as_ref()) else { return };
        let (cur, init) = (self.state[sw], self.initial_state[sw]);
        for (k, nd) in s.nodes.iter().enumerate() {
            let Some(nd) = *nd else { continue };
            if nd < self.vis.len() {
                self.vis[nd] = if k as i32 == cur {
                    if cur == init {
                        0
                    } else {
                        1
                    }
                } else {
                    -1
                };
            }
        }
    }

    /// Включить состояние переключателя (как действие «переключить»).
    pub fn set_state(&mut self, sc: &Scenario, sw: usize, idx: i32) -> bool {
        let Some(s) = sc.entities.get(sw).and_then(|e| e.switcher.as_ref()) else { return false };
        if idx < 0 || idx as usize >= s.nodes.len() || self.state[sw] == idx {
            return false;
        }
        self.state[sw] = idx;
        self.apply_vis(sc, sw);
        self.vis_dirty = true;
        let name = s.states[idx as usize].clone();
        self.note(sw, format!("состояние {idx} «{name}»"));
        for (ai, a) in sc.entities[sw].actions.iter().enumerate() {
            if a.event == event::STATE_ACTIVATED && (a.state_activated == idx || a.state_activated < 0) {
                self.schedule(sc, sw, ai);
            }
        }
        true
    }

    /// Сколько в сцене того, что можно сломать: (объекты с переключателем, деревья и кусты, столбы и фонари).
    pub fn breakables(&self, sc: &Scenario) -> (usize, usize, usize) {
        let mut sw = 0;
        let (mut trees, mut poles) = (0, 0);
        for (i, e) in sc.entities.iter().enumerate().take(self.world.len()) {
            if let Some(s) = &e.switcher {
                let cur = self.state[i];
                if cur >= 0 && s.nodes.get(cur as usize).copied().flatten().is_some_and(|n| self.state_breakable(sc, n)) {
                    sw += 1;
                }
            }
            match e.collision.map(|c| c.kind) {
                Some(8) => trees += 1,
                Some(5) => poles += 1,
                _ => {}
            }
        }
        (sw, trees, poles)
    }

    /// Состояние (и всё внутри него) — целый разрушаемый объект.
    fn state_breakable(&self, sc: &Scenario, n: usize) -> bool {
        (n..self.subtree_end[n]).any(|j| sc.entities.get(j).and_then(|e| e.collision).is_some_and(|c| scenario::breakable(c.kind)))
    }

    /// Что ломается при попадании в узел `hit`: ближайший падающий объект или
    /// включённое состояние разрушаемого объекта среди предков (None — ничего).
    pub fn breakable_at(&self, model: &Model, sc: &Scenario, hit: usize) -> Option<usize> {
        let mut cur = Some(hit);
        while let Some(n) = cur {
            if sc.entities.get(n).and_then(|e| e.collision).is_some_and(|c| scenario::falls(c.kind)) {
                return Some(n);
            }
            if let Some((sw, k)) = self.state_of[n] {
                if self.state[sw] == k as i32 && self.state_breakable(sc, n) {
                    return Some(sw);
                }
            }
            cur = model.nodes[n].parent;
        }
        None
    }

    /// Выстрел в узел `hit` по направлению `dir` (от камеры к цели).
    pub fn shoot(&mut self, model: &Model, sc: &Scenario, hit: usize, dir: [f32; 3]) -> Shot {
        let mut cur = Some(hit);
        while let Some(n) = cur {
            if sc.entities.get(n).and_then(|e| e.collision).is_some_and(|c| scenario::falls(c.kind)) {
                return self.topple(model, sc, n, dir);
            }
            if let Some((sw, k)) = self.state_of[n] {
                if self.state[sw] == k as i32 {
                    if self.state_breakable(sc, n) {
                        self.destroy(sc, sw);
                        return Shot::Destroyed(sw);
                    }
                    if self.state[sw] != self.initial_state[sw] {
                        return Shot::AlreadyDone(sw);
                    }
                }
            }
            cur = model.nodes[n].parent;
        }
        Shot::Solid(hit)
    }

    fn destroy(&mut self, sc: &Scenario, sw: usize) {
        self.destroyed += 1;
        self.note(sw, "разрушен".into());
        // Одни объекты разрушаются событием «onDestroy» (своя цепочка состояний),
        // остальные — просто переходят в следующее состояние (обломки).
        let own = sc.entities[sw].actions.iter().any(|a| a.event == event::CUSTOM && a.user_event == "onDestroy");
        if own {
            self.custom_event(sc, sw, "onDestroy");
        } else {
            let next = self.state[sw] + 1;
            self.set_state(sc, sw, next);
        }
    }

    /// Габариты части в пространстве её узла: скин-сетка в позе скелета — по костям,
    /// остальные — как сетка в файле.
    pub fn part_bounds(&self, model: &Model, pi: usize) -> ([f32; 3], [f32; 3]) {
        let p = &model.parts[pi];
        let md = &model.meshes[p.mesh];
        match self.poses.get(&p.node).and_then(|sp| sp.bounds) {
            Some(b) if !p.joints.is_empty() => b,
            _ => (md.aabb_min, md.aabb_max),
        }
    }

    /// Габариты поддерева узла в мире сейчас.
    pub fn subtree_bounds(&self, model: &Model, n: usize) -> Option<([f32; 3], [f32; 3])> {
        let mut mn = [f32::MAX; 3];
        let mut mx = [f32::MIN; 3];
        let mut any = false;
        for j in n..self.subtree_end[n] {
            for &pi in &model.nodes[j].parts {
                if model.meshes[model.parts[pi].mesh].positions.is_empty() {
                    continue;
                }
                let (bmn, bmx) = self.part_bounds(model, pi);
                for c in 0..8 {
                    let v = [if c & 1 == 0 { bmn[0] } else { bmx[0] }, if c & 2 == 0 { bmn[1] } else { bmx[1] }, if c & 4 == 0 { bmn[2] } else { bmx[2] }];
                    let t = transform_point(&self.world[j], v);
                    for k in 0..3 {
                        mn[k] = mn[k].min(t[k]);
                        mx[k] = mx[k].max(t[k]);
                    }
                    any = true;
                }
            }
        }
        any.then_some((mn, mx))
    }

    fn topple(&mut self, model: &Model, sc: &Scenario, n: usize, dir: [f32; 3]) -> Shot {
        if self.fallen[n] {
            return Shot::AlreadyDone(n);
        }
        let o = [self.world[n][12], self.world[n][13], self.world[n][14]];
        let (mn, mx) = self.subtree_bounds(model, n).unwrap_or((o, o));
        let height = (mx[2] - mn[2]).max(0.5);
        // Валится вокруг основания ствола: начало узла дерева обычно у земли
        // (низ габаритов ниже — его опускают карточки листьев).
        let base = if o[2] >= mn[2] && o[2] <= mx[2] { o[2] } else { mn[2] };
        let pivot = [o[0], o[1], base];
        let l = (dir[0] * dir[0] + dir[1] * dir[1]).sqrt();
        let h = if l > 1e-6 { [dir[0] / l, dir[1] / l] } else { [1.0, 0.0] };
        // Ось z × h: верх уходит по направлению выстрела.
        let axis = [-h[1], h[0], 0.0];
        self.falls.push(Fall { node: n, pivot, axis, theta: 0.04, omega: 0.5, k: 3.0 * 9.81 / (2.0 * height), max: FALL_MAX });
        self.fallen[n] = true;
        self.toppled += 1;
        self.note(n, format!("падает (высота {height:.0} м)"));
        self.custom_event(sc, n, "touch");
        self.custom_event(sc, n, "start");
        Shot::Toppled(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_about_moves_top_along_direction() {
        // Ось z × x = y: поворот вокруг y на 90° кладёт вершину (0,0,1) на +x.
        let m = rotation_about([0.0; 3], [0.0, 1.0, 0.0], std::f32::consts::FRAC_PI_2);
        let top = transform_point(&m, [0.0, 0.0, 1.0]);
        assert!((top[0] - 1.0).abs() < 1e-5 && top[2].abs() < 1e-5, "{top:?}");
        // Через точку опоры: сама опора не сдвигается.
        let m = rotation_about([5.0, 2.0, 1.0], [0.0, 1.0, 0.0], 0.7);
        let p = transform_point(&m, [5.0, 2.0, 1.0]);
        assert!((p[0] - 5.0).abs() < 1e-5 && (p[1] - 2.0).abs() < 1e-5 && (p[2] - 1.0).abs() < 1e-5);
    }

    #[test]
    fn repeats_are_spelled_in_russian() {
        let w: Vec<String> = [0, 1, 2, 4, 5, 11, 12, 21, 22, 25, u32::MAX].iter().map(|&n| repeats_word(n)).collect();
        assert_eq!(w, ["по кругу", "1 раз", "2 раза", "4 раза", "5 раз", "11 раз", "12 раз", "21 раз", "22 раза", "25 раз", "по кругу"]);
        assert_eq!((repeats_text(1), repeats_text(3)), (String::new(), ", 3 раза".to_string()));
    }

    #[test]
    fn pending_heap_gives_earliest_first() {
        let mut h = BinaryHeap::new();
        h.push(Pending { at: 5.0, seq: 0, owner: 0, action: 0 });
        h.push(Pending { at: 1.0, seq: 1, owner: 1, action: 0 });
        h.push(Pending { at: 1.0, seq: 2, owner: 2, action: 0 });
        assert_eq!(h.pop().unwrap().owner, 1);
        assert_eq!(h.pop().unwrap().owner, 2);
        assert_eq!(h.pop().unwrap().owner, 0);
    }
}
