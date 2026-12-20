//! 3D-просмотр моделей и карт (SC2 + SCG): дерево узлов с флажками, LOD,
//! камера-орбита и полёт на WASD/QE, каркас, нормали, габариты, сетка пола,
//! выбор узла щелчком, экспорт.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use blitz_formats::model::{Model, Part};
use blitz_formats::play::{self, Player, Shot};
use blitz_formats::scenario::{event, kind};
use eframe::egui::{self, Align2, Color32, FontId, Rect, RichText, Sense, Stroke, Vec2};
use eframe::{egui_wgpu, wgpu};

use super::doc::Document;
use super::Shared;
use crate::jobs::Job;
use crate::render3d::{self, Camera, FrameParams, GpuScene, LineBatch, Renderer, Target};
use crate::scene3d::{self, LoadedScene, Resolver};

struct Ready {
    scene: Arc<LoadedScene>,
    gpu: GpuScene,
    resolver: Arc<dyn Resolver>,
    renderer: Arc<Renderer>,
}

/// Игра сцены: часы боя, анимации, разрушение щелчком.
struct PlayState {
    player: Player,
    /// Часы идут.
    running: bool,
    speed: f32,
    /// Щелчок ЛКМ — выстрел.
    shoot: bool,
    /// Камера летит за выбранным узлом.
    follow: bool,
    /// За каким узлом и где он был в прошлом кадре.
    follow_at: Option<(usize, [f32; 3])>,
    last_tick: Option<Instant>,
    /// Узлы, которые двигаются (анимация по ключам или скелетная), и подписи для списка.
    animated: Vec<(usize, String)>,
    /// Сколько из них по ключам и сколько скелетных.
    keyframed: usize,
    skeletal: usize,
    /// В сцене есть что запускать или ломать (иначе панель не нужна).
    useful: bool,
    marks: Vec<ShotMark>,
}

/// Метка выстрела поверх 3D.
struct ShotMark {
    at: Instant,
    /// Точка попадания в мире (None — мимо).
    point: Option<[f32; 3]>,
    /// Где щёлкнули на экране.
    screen: egui::Pos2,
    text: String,
    color: Color32,
}

const MARK_LIFE: f32 = 1.8;

impl PlayState {
    fn new(scene: &LoadedScene) -> PlayState {
        let (m, sc) = (&scene.model, &scene.scenario);
        // Когда анимацию запускает начало боя.
        let mut start: Vec<Option<f32>> = vec![None; m.nodes.len()];
        // Каким действием запускают: скорость и «остановить после N повторов»
        // (действие от начала боя важнее остальных).
        let mut launch: Vec<Option<(f32, i32)>> = vec![None; m.nodes.len()];
        for e in &sc.entities {
            for a in &e.actions {
                if a.kind != kind::ANIMATION_START {
                    continue;
                }
                let Some(t) = a.target_entity.filter(|&t| t < m.nodes.len()) else { continue };
                let speed = if a.motion_speed > 0.0 && a.motion_speed.is_finite() { a.motion_speed } else { 1.0 };
                if a.event == event::ADDED_TO_SCENE {
                    start[t] = Some(start[t].map_or(a.delay, |d| d.min(a.delay)));
                    launch[t] = Some((speed, a.stop_after_repeats));
                } else if launch[t].is_none() {
                    launch[t] = Some((speed, a.stop_after_repeats));
                }
            }
        }
        let when = |i: usize| match start[i] {
            Some(s) if s > 0.0 => format!(", через {s:.0} с после начала"),
            Some(_) => ", с начала боя".to_string(),
            None => ", по событию".to_string(),
        };
        // Скорость и сколько раз — как при запуске в сценарии.
        let how = |i: usize, own_repeats: u32| {
            let (speed, stop) = launch[i].unwrap_or((1.0, -1));
            (speed, play::repeats_text(if stop > 0 { stop as u32 } else { own_repeats }))
        };
        let mut animated: Vec<(f32, usize, String)> = Vec::new();
        let (mut keyframed, mut skeletal) = (0, 0);
        for (i, e) in sc.entities.iter().enumerate().take(m.nodes.len()) {
            if let Some(d) = e.animation.and_then(|a| sc.animations.get(&a.data).map(|d| (a, d))) {
                let (a, d) = d;
                let (speed, round) = how(i, a.repeats);
                let len = d.duration / (a.time_scale.max(1e-3) * speed);
                let when = if launch[i].is_some() { when(i) } else { String::new() };
                animated.push((start[i].unwrap_or(f32::MAX), i, format!("{} — {len:.0} с{round}{when}", m.nodes[i].name)));
                keyframed += 1;
                continue;
            }
            // Скелетная — только если её запускает сценарий и кости правда двигаются
            // (есть скелет и файл .anim).
            let (Some(mo), Some(sk)) = (&e.motion, &e.skeleton) else { continue };
            let Some(clip) = mo.clip.as_ref().filter(|_| launch[i].is_some()) else { continue };
            if sk.bind_clip(clip).iter().all(|b| b.is_none()) {
                continue;
            }
            let (speed, round) = how(i, mo.repeats);
            let len = clip.duration / ((if mo.rate > 0.0 { mo.rate } else { 1.0 }) * speed);
            // У состояний разрушаемых объектов имя «State1» — впереди имя самого объекта.
            let name = &m.nodes[i].name;
            let name = match m.nodes[i].parent.filter(|_| name.to_lowercase().starts_with("state")) {
                Some(p) => format!("{} / {name}", m.nodes[p].name),
                None => name.clone(),
            };
            // Имя файла .anim подсказывает, что это («worm_main» — червь).
            let file = mo.file.rsplit(['/', '\\']).next().unwrap_or(&mo.file);
            animated.push((start[i].unwrap_or(f32::MAX), i, format!("{name} — скелетная «{file}», {len:.1} с{round}{}", when(i))));
            skeletal += 1;
        }
        // По порядку появления в бою; без запуска от начала боя — в конце.
        animated.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
        let animated: Vec<(usize, String)> = animated.into_iter().map(|(_, i, s)| (i, s)).collect();
        let player = Player::new(m, sc);
        let (sw, trees, poles) = player.breakables(sc);
        let actions = sc.entities.iter().any(|e| e.actions.iter().any(|a| matches!(a.kind, kind::ANIMATION_START | kind::SWITCH_STATE)));
        let useful = !animated.is_empty() || sw + trees + poles > 0 || actions;
        PlayState { player, running: false, speed: 1.0, shoot: false, follow: false, follow_at: None, last_tick: None, animated, keyframed, skeletal, useful, marks: Vec::new() }
    }
}

/// «1:05.3» — время от начала боя.
fn clock(t: f32) -> String {
    let t = t.max(0.0);
    format!("{}:{:04.1}", (t / 60.0).floor() as u32, t % 60.0)
}

fn speed_text(s: f32) -> String {
    if s < 1.0 {
        format!("×{s}")
    } else {
        format!("×{s:.0}")
    }
}

/// Точка мира на экране (None — позади камеры).
fn project(vp: &[f32; 16], p: [f32; 3], rect: Rect) -> Option<egui::Pos2> {
    let x = vp[0] * p[0] + vp[4] * p[1] + vp[8] * p[2] + vp[12];
    let y = vp[1] * p[0] + vp[5] * p[1] + vp[9] * p[2] + vp[13];
    let w = vp[3] * p[0] + vp[7] * p[1] + vp[11] * p[2] + vp[15];
    if w <= 1e-6 {
        return None;
    }
    Some(egui::pos2(rect.min.x + (x / w + 1.0) * 0.5 * rect.width(), rect.min.y + (1.0 - y / w) * 0.5 * rect.height()))
}

/// Откуда загружать сцену (для повторной загрузки с другой раскраской).
struct Source {
    name: String,
    data: Arc<Vec<u8>>,
    resolver: Arc<dyn Resolver>,
    renderer: Arc<Renderer>,
}

/// Картинка 3D внутри egui; при удалении освобождает свой номер текстуры.
struct ViewTarget {
    target: Target,
    id: egui::TextureId,
    rs: egui_wgpu::RenderState,
}

impl Drop for ViewTarget {
    fn drop(&mut self) {
        self.rs.renderer.write().free_texture(&self.id);
    }
}

pub struct ModelView {
    source: Option<Source>,
    config: usize,
    job: Option<Job<Ready>>,
    progress: Arc<Mutex<String>>,
    ready: Option<Ready>,
    error: Option<String>,
    cam: Camera,
    lod: i32,
    switch: i32,
    has_switch: bool,
    textures: bool,
    lighting: bool,
    fill: bool,
    wire: bool,
    normals: bool,
    bboxes: bool,
    grid: bool,
    show_hidden: bool,
    node_vis: Vec<bool>,
    default_vis: Vec<bool>,
    expanded: Vec<bool>,
    selected: Option<usize>,
    filter: String,
    rows: Vec<(usize, u16)>,
    rows_dirty: bool,
    rows_filter: String,
    scroll_to_sel: u8,
    target: Option<ViewTarget>,
    dirty: bool,
    lists_dirty: bool,
    opaque: Vec<usize>,
    blended: Vec<usize>,
    /// Какие части сейчас рисуются (по номеру части): скелеты считаются только у них.
    visible_mask: Vec<bool>,
    bounds: Option<([f32; 3], [f32; 3])>,
    tris: u64,
    draws: u32,
    normals_cut: bool,
    export_job: Option<Job<String>>,
    framed: bool,
    first_frame: bool,
    frame_node: Option<usize>,
    /// Полёт на WASD/QE: мышь поворачивает взгляд на месте, колесо — шаг вперёд-назад.
    /// Включается первым шагом, выключается по F (показать всё).
    fly: bool,
    /// Когда сменили скорость полёта — для подсказки поверх 3D.
    speed_flash: Option<Instant>,
    /// Сценарий сцены (если в ней есть что запускать или ломать).
    play: Option<PlayState>,
    /// Перерисовать только линии (рамка выбранного узла поехала вместе с ним).
    lines_dirty: bool,
}

/// Клавиши уровней скорости полёта.
const FLY_KEYS: [egui::Key; 9] = [
    egui::Key::Num1,
    egui::Key::Num2,
    egui::Key::Num3,
    egui::Key::Num4,
    egui::Key::Num5,
    egui::Key::Num6,
    egui::Key::Num7,
    egui::Key::Num8,
    egui::Key::Num9,
];

/// «≈ 2.2 м/с», «≈ 35 см/с», «≈ 4.4 км/с».
fn human_speed(v: f32) -> String {
    if v >= 1000.0 {
        format!("≈ {:.1} км/с", v / 1000.0)
    } else if v >= 10.0 {
        format!("≈ {v:.0} м/с")
    } else if v >= 1.0 {
        format!("≈ {v:.1} м/с")
    } else if v >= 0.01 {
        format!("≈ {:.0} см/с", v * 100.0)
    } else {
        format!("≈ {:.1} мм/с", v * 1000.0)
    }
}

/// Число с пробелами между разрядами: 1 100 922.
fn group(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push('\u{202F}');
        }
        out.push(c);
    }
    out
}

fn vec3(v: [f32; 3]) -> String {
    format!("{:.3}, {:.3}, {:.3}", v[0], v[1], v[2])
}

fn make_resolver(doc: &Document, shared: &Shared) -> Arc<dyn Resolver> {
    let mut chain: Vec<Box<dyn Resolver>> = Vec::new();
    if let (Some(vfs), Some(dir)) = (&shared.vfs, &doc.logical_dir) {
        chain.push(Box::new(scene3d::VfsResolver { vfs: vfs.clone(), dir: dir.clone() }));
    }
    if let Some(dir) = doc.disk_path.parent() {
        chain.push(Box::new(scene3d::DiskResolver { dir: dir.to_path_buf() }));
    }
    Arc::new(scene3d::ChainResolver(chain))
}

/// Треугольник-раскрывашка в списке узлов.
fn expander(ui: &mut egui::Ui, open: bool, h: f32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(14.0, h), Sense::click());
    let c = rect.center();
    let col = if resp.hovered() { Color32::WHITE } else { Color32::from_gray(170) };
    let pts = if open {
        vec![c + Vec2::new(-4.0, -2.0), c + Vec2::new(4.0, -2.0), c + Vec2::new(0.0, 3.0)]
    } else {
        vec![c + Vec2::new(-2.0, -4.0), c + Vec2::new(3.0, 0.0), c + Vec2::new(-2.0, 4.0)]
    };
    ui.painter().add(egui::Shape::convex_polygon(pts, col, egui::Stroke::NONE));
    resp
}

pub fn show(doc: &mut Document, ui: &mut egui::Ui, shared: &mut Shared) {
    if doc.model.is_none() {
        doc.model = Some(ModelView::start(doc, ui.ctx(), shared));
    }
    let title = doc.title.clone();
    if let Some(mv) = doc.model.as_mut() {
        mv.ui(ui, shared, &title);
    }
}

impl ModelView {
    fn empty() -> ModelView {
        ModelView {
            source: None,
            config: 0,
            job: None,
            progress: Arc::new(Mutex::new(String::new())),
            ready: None,
            error: None,
            cam: Camera::default(),
            lod: 0,
            switch: 0,
            has_switch: false,
            textures: true,
            lighting: true,
            fill: true,
            wire: false,
            normals: false,
            bboxes: false,
            grid: true,
            show_hidden: false,
            node_vis: Vec::new(),
            default_vis: Vec::new(),
            expanded: Vec::new(),
            selected: None,
            filter: String::new(),
            rows: Vec::new(),
            rows_dirty: true,
            rows_filter: String::new(),
            scroll_to_sel: 0,
            target: None,
            dirty: true,
            lists_dirty: true,
            opaque: Vec::new(),
            blended: Vec::new(),
            visible_mask: Vec::new(),
            bounds: None,
            tris: 0,
            draws: 0,
            normals_cut: false,
            export_job: None,
            framed: false,
            first_frame: true,
            frame_node: None,
            fly: false,
            speed_flash: None,
            play: None,
            lines_dirty: false,
        }
    }

    /// Размер сцены для скорости полёта: у карты — поле боя, иначе — видимые части.
    fn fly_scale(&self, m: &Model) -> f32 {
        let bb = m.landscape.as_ref().map(|l| (l.bbox_min, l.bbox_max)).or(self.bounds);
        bb.map(|(mn, mx)| (0..3).map(|i| (mx[i] - mn[i]) * 0.5).map(|x| x * x).sum::<f32>().sqrt())
            .filter(|r| r.is_finite() && *r > 0.0)
            .unwrap_or(5.0)
            .max(0.05)
    }

    fn start_fly(&mut self, scale: f32) {
        self.fly = true;
        // Глубина обратная и плавающая — близкая плоскость может быть маленькой даже на картах.
        self.cam.near_override = Some((scale * 0.0002).clamp(0.002, 0.5));
    }

    fn stop_fly(&mut self) {
        self.fly = false;
        self.cam.near_override = None;
    }

    fn start(doc: &Document, ctx: &egui::Context, shared: &mut Shared) -> ModelView {
        let mut v = ModelView::empty();
        let renderer = match shared.renderer3d() {
            Ok(r) => r,
            Err(e) => {
                v.error = Some(e);
                return v;
            }
        };
        v.source = Some(Source { name: doc.title.clone(), data: doc.data.clone(), resolver: make_resolver(doc, shared), renderer });
        v.spawn_load(ctx, 0);
        v
    }

    /// Загрузить сцену в фоне с выбранной раскраской.
    fn spawn_load(&mut self, ctx: &egui::Context, config: usize) {
        let Some(s) = &self.source else { return };
        let (name, data, resolver, renderer) = (s.name.clone(), s.data.clone(), s.resolver.clone(), s.renderer.clone());
        let progress = self.progress.clone();
        *progress.lock().unwrap() = String::new();
        self.job = Some(Job::spawn("Загрузка 3D", ctx, move || {
            let set = |s: &str| *progress.lock().unwrap() = s.to_string();
            let mut scene = scene3d::load_scene(&name, &data, &*resolver, &set, config)?;
            set("передача на видеокарту");
            let gpu = GpuScene::upload(&renderer, &scene)?;
            // Пиксели уже на видеокарте — копию в памяти не держим.
            scene.textures = Vec::new();
            Ok(Ready { scene: Arc::new(scene), gpu, resolver, renderer })
        }));
    }

    fn on_ready(&mut self, mut r: Ready) {
        // Сцена (и её копия на видеокарте) новая — сценарий тоже с начала.
        self.play = (!r.scene.scenario.is_empty()).then(|| PlayState::new(&r.scene));
        let m = &r.scene.model;
        let new_default = scene3d::default_scene_visibility(&r.scene);
        let reload = self.ready.is_some() && self.node_vis.len() == m.nodes.len();
        if reload {
            // Другая раскраска той же сцены: камера, выбор и ручные флажки остаются.
            for i in 0..m.nodes.len() {
                if self.node_vis[i] == self.default_vis[i] {
                    self.node_vis[i] = new_default[i];
                }
            }
            if let Some(sel) = self.selected {
                for &pi in &m.nodes[sel].parts {
                    r.gpu.set_highlight(&r.renderer, pi, true);
                }
            }
            self.default_vis = new_default;
        } else {
            self.default_vis = new_default;
            self.node_vis = self.default_vis.clone();
            self.expanded = vec![false; m.nodes.len()];
            if m.roots.len() <= 8 {
                for &root in &m.roots {
                    self.expanded[root] = true;
                }
            }
            self.has_switch = m.parts.iter().any(|p| p.switch >= 0);
            if m.landscape.is_some() {
                self.cam.yaw = -90f32.to_radians();
                self.cam.pitch = 50f32.to_radians();
                self.grid = false;
            }
            self.selected = None;
            self.framed = false;
        }
        self.config = r.scene.config;
        self.ready = Some(r);
        self.rows_dirty = true;
        self.lists_dirty = true;
        self.dirty = true;
    }

    fn rebuild_lists(&mut self, m: &Model) {
        let Some(r) = self.ready.as_mut() else { return };
        let state_vis = self.play.as_ref().map(|p| p.player.vis.as_slice());
        let (o, b) = render3d::visible_parts(m, &self.node_vis, state_vis, self.lod, self.switch, self.show_hidden);
        self.opaque = o;
        self.blended = b;
        self.tris = r.gpu.triangles(m, &self.opaque) + r.gpu.triangles(m, &self.blended);
        let mut mask = vec![false; m.parts.len()];
        for &i in self.opaque.iter().chain(&self.blended) {
            mask[i] = true;
        }
        self.bounds = m.bounds(|i, _| mask[i]);
        // Скелеты, которые стали видны (другой LOD, показали узел, включилось
        // состояние), — в текущую позу.
        if let Some(pl) = self.play.as_ref() {
            r.gpu.refresh_skins(&r.renderer, m, &pl.player, &mask);
        }
        self.visible_mask = mask;
        self.lists_dirty = false;
        self.rebuild_lines(m);
    }

    /// Мировая матрица части сейчас (во время игры сцены объекты двигаются).
    fn part_world(&self, m: &Model, p: &Part) -> [f32; 16] {
        self.play.as_ref().and_then(|pl| pl.player.world.get(p.node).copied()).unwrap_or_else(|| m.part_world(p))
    }

    /// Линии поверх 3D: сетка, габариты, рамка выбранного узла, нормали.
    fn rebuild_lines(&mut self, m: &Model) {
        let mut lb = LineBatch::default();
        if self.grid {
            if let Some((mn, mx)) = self.bounds {
                render3d::grid_lines(&mut lb, mn, mx);
            }
        }
        // Габариты части: скин-сетка в позе скелета — по костям.
        let part_box = |pi: usize| {
            let md = &m.meshes[m.parts[pi].mesh];
            self.play.as_ref().map(|pl| pl.player.part_bounds(m, pi)).unwrap_or((md.aabb_min, md.aabb_max))
        };
        if self.bboxes {
            for &pi in self.opaque.iter().chain(&self.blended) {
                let (bmn, bmx) = part_box(pi);
                lb.box_lines(&self.part_world(m, &m.parts[pi]), bmn, bmx, [0.15, 0.75, 0.3, 0.9]);
            }
        }
        if let Some(sel) = self.selected {
            for &pi in &m.nodes[sel].parts {
                let p = &m.parts[pi];
                if m.part_active(p, self.lod, self.switch) {
                    let (bmn, bmx) = part_box(pi);
                    lb.box_lines(&self.part_world(m, p), bmn, bmx, [1.0, 0.75, 0.1, 1.0]);
                }
            }
        }
        let Some(r) = self.ready.as_mut() else { return };
        self.normals_cut = false;
        if self.normals {
            if let Some((mn, mx)) = self.bounds {
                let size = (0..3).map(|i| mx[i] - mn[i]).fold(0f32, f32::max);
                let len = (size * 0.012).max(0.005);
                self.normals_cut = !render3d::normal_lines(&mut lb, m, &self.opaque, len, 300_000);
            }
        }
        r.gpu.set_lines(&r.renderer, &lb);
        self.lines_dirty = false;
        self.dirty = true;
    }

    fn select(&mut self, m: &Model, node: Option<usize>, reveal: bool) {
        if self.selected == node {
            return;
        }
        let Some(r) = self.ready.as_mut() else { return };
        if let Some(old) = self.selected {
            for &pi in &m.nodes[old].parts {
                r.gpu.set_highlight(&r.renderer, pi, false);
            }
        }
        if let Some(n) = node {
            for &pi in &m.nodes[n].parts {
                r.gpu.set_highlight(&r.renderer, pi, true);
            }
            if reveal {
                let mut cur = m.nodes[n].parent;
                while let Some(c) = cur {
                    self.expanded[c] = true;
                    cur = m.nodes[c].parent;
                }
                self.rows_dirty = true;
                self.scroll_to_sel = 3;
            }
        }
        self.selected = node;
        self.lines_dirty = true;
    }

    /// Габариты узла и его потомков (только активные части).
    fn node_bounds(&self, m: &Model, node: usize) -> Option<([f32; 3], [f32; 3])> {
        let mut inside = vec![false; m.nodes.len()];
        inside[node] = true;
        for i in node + 1..m.nodes.len() {
            if let Some(p) = m.nodes[i].parent {
                if inside[p] {
                    inside[i] = true;
                }
            }
        }
        m.bounds(|_, p| inside[p.node] && m.part_active(p, self.lod, self.switch))
    }

    fn rebuild_rows(&mut self, m: &Model) {
        self.rows.clear();
        let f = self.filter.trim().to_lowercase();
        if !f.is_empty() {
            for (i, n) in m.nodes.iter().enumerate() {
                if n.name.to_lowercase().contains(&f) {
                    self.rows.push((i, 0));
                }
            }
        } else {
            let mut stack: Vec<(usize, u16)> = m.roots.iter().rev().map(|&r| (r, 0)).collect();
            while let Some((n, d)) = stack.pop() {
                self.rows.push((n, d));
                if self.expanded[n] {
                    for &c in m.nodes[n].children.iter().rev() {
                        stack.push((c, d + 1));
                    }
                }
            }
        }
        self.rows_filter = self.filter.clone();
        self.rows_dirty = false;
    }

    fn ui(&mut self, ui: &mut egui::Ui, shared: &mut Shared, title: &str) {
        if let Some(j) = &mut self.job {
            match j.poll() {
                Some(Ok(r)) => {
                    self.job = None;
                    self.on_ready(r);
                }
                Some(Err(e)) => {
                    self.job = None;
                    if self.ready.is_some() {
                        shared.error(format!("Не удалось загрузить раскраску: {e}"));
                    } else {
                        self.error = Some(e);
                    }
                }
                None => {}
            }
        }
        if let Some(j) = &mut self.export_job {
            if let Some(res) = j.poll() {
                self.export_job = None;
                match res {
                    Ok(msg) => shared.info(msg),
                    Err(e) => shared.error(format!("Экспорт не удался: {e}")),
                }
            }
        }
        if let Some(e) = &self.error {
            ui.colored_label(Color32::from_rgb(240, 120, 100), format!("Не удалось показать модель: {e}"));
            ui.label("Содержимое файла доступно на вкладках «Сводка», «KeyedArchive» и «Hex».");
            return;
        }
        let Some(scene) = self.ready.as_ref().map(|r| r.scene.clone()) else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label(format!("Загрузка 3D: {}…", self.progress.lock().unwrap()));
            });
            ui.ctx().request_repaint_after(Duration::from_millis(100));
            return;
        };
        let m = &scene.model;
        self.toolbar(ui, shared, &scene, title);
        if self.play.as_ref().is_some_and(|p| p.useful) {
            self.play_bar(ui, &scene);
        }
        self.tick(ui.ctx(), &scene);
        let level = shared.settings.fly_level();
        let fly_text = format!("полёт: скорость {level} из 9, {}", human_speed(render3d::fly_speed(self.fly_scale(m), level)));
        egui::Panel::bottom("m3d_status").exact_size(22.0).show(ui, |ui| self.status_ui(ui, &scene, &fly_text));
        egui::Panel::left("m3d_nodes").resizable(true).default_size(250.0).min_size(150.0).show(ui, |ui| self.tree_ui(ui, m));
        egui::CentralPanel::default().frame(egui::Frame::NONE).show(ui, |ui| self.viewport(ui, shared, &scene));
    }

    /// Панель сценария: начать бой, пауза, скорость, время, ломать щелчком, следить.
    fn play_bar(&mut self, ui: &mut egui::Ui, scene: &LoadedScene) {
        let (m, sc) = (&scene.model, &scene.scenario);
        let selected = self.selected;
        let Some(pl) = self.play.as_mut() else { return };
        let (mut start, mut reset, mut skip, mut go_to) = (false, false, false, None);
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Сценарий").strong()).on_hover_text("События карты: что происходит в начале боя, анимации, разрушаемые объекты");
            let start_text = if pl.player.battle { "⏮ Бой заново" } else { "▶ Начать бой" };
            if ui
                .button(start_text)
                .on_hover_text("Всё на места, часы с нуля, затем события начала боя: пролёты самолётов, техника, мигалки")
                .clicked()
            {
                start = true;
            }
            let pause = if pl.running { "⏸ Пауза" } else { "▶ Дальше" };
            if ui.add_enabled(pl.player.battle || pl.player.time > 0.0, egui::Button::new(pause)).clicked() {
                pl.running = !pl.running;
            }
            if ui.add_enabled(pl.player.battle, egui::Button::new("⏩ +10 с")).on_hover_text("Перемотать на 10 секунд вперёд").clicked() {
                skip = true;
            }
            if ui.button("⏹ Как в файле").on_hover_text("Остановить часы и вернуть всё как в файле: объекты целые, деревья стоят").clicked() {
                reset = true;
            }
            ui.label("Скорость");
            egui::ComboBox::from_id_salt("m3d_play_speed").width(52.0).selected_text(speed_text(pl.speed)).show_ui(ui, |ui| {
                for s in [0.25, 0.5, 1.0, 2.0, 4.0] {
                    ui.selectable_value(&mut pl.speed, s, speed_text(s));
                }
            });
            ui.label(RichText::new(clock(pl.player.time)).monospace()).on_hover_text("Время от начала боя");
            ui.separator();
            ui.toggle_value(&mut pl.shoot, "💥 Ломать щелчком").on_hover_text(
                "Щелчок по объекту — выстрел, как из танка: заборы, ящики, машины и сараи разрушаются, деревья и столбы падают. Перетаскивание по-прежнему вращает камеру.",
            );
            if ui.checkbox(&mut pl.follow, "Следить").on_hover_text("Камера летит за выбранным узлом — например, за самолётом").changed() {
                pl.follow_at = None;
            }
            if !pl.animated.is_empty() {
                egui::ComboBox::from_id_salt("m3d_play_anim")
                    .width(150.0)
                    .selected_text(format!("Анимации: {}", pl.animated.len()))
                    .show_ui(ui, |ui| {
                        for (n, label) in &pl.animated {
                            if ui.selectable_label(selected == Some(*n), label).clicked() {
                                go_to = Some(*n);
                            }
                        }
                    })
                    .response
                    .on_hover_text("Выбрать объект с анимацией: камера покажет его и будет следить");
            }
            ui.separator();
            let p = &pl.player;
            ui.label(RichText::new(format!("разрушено {} · упало {} · анимаций идёт {}", p.destroyed, p.toppled, p.running_animations())).small());
            ui.label(RichText::new("без частиц и звука").small().weak()).on_hover_text(format!(
                "Сценарий запускает ещё эффекты частиц (дым, огонь, пыль) и звуки — их просмотрщик не воспроизводит, только считает: эффектов {}, звуков {}.",
                p.effects_started, p.sounds_started
            ));
        });
        if start {
            pl.player.start_battle(m, sc);
            pl.running = true;
            pl.last_tick = None;
            pl.marks.clear();
        }
        if reset {
            pl.player.reset(m, sc);
            pl.running = false;
            pl.marks.clear();
        }
        if skip {
            for _ in 0..300 {
                pl.player.update(1.0 / 30.0, m, sc);
            }
        }
        if let Some(n) = go_to {
            pl.follow = true;
            pl.follow_at = None;
            self.select(m, Some(n), true);
            self.frame_node = Some(n);
        }
    }

    /// Шаг часов сценария и перенос сдвинувшихся объектов на видеокарту.
    fn tick(&mut self, ctx: &egui::Context, scene: &LoadedScene) {
        let m = &scene.model;
        let (Some(pl), Some(r)) = (self.play.as_mut(), self.ready.as_mut()) else { return };
        if pl.running {
            let now = Instant::now();
            // После долгого кадра (окно свернули) — не больше десятой секунды за раз.
            let dt = pl.last_tick.map(|t| now.duration_since(t).as_secs_f32()).unwrap_or(0.0).min(0.1);
            pl.last_tick = Some(now);
            pl.player.update(dt * pl.speed, m, &scene.scenario);
            ctx.request_repaint();
        } else {
            pl.last_tick = None;
        }
        let changed = pl.player.take_changed();
        if !changed.is_empty() {
            r.gpu.set_node_worlds(&r.renderer, m, &pl.player.world, &changed);
            self.dirty = true;
            if self.bboxes || self.selected.is_some_and(|s| changed.contains(&s)) {
                self.lines_dirty = true;
            }
        }
        let skins = pl.player.take_skin_changed();
        if !skins.is_empty() {
            r.gpu.set_skins(&r.renderer, m, &pl.player, &skins, Some(&self.visible_mask));
            self.dirty = true;
            if self.bboxes || self.selected.is_some_and(|s| skins.contains(&s)) {
                self.lines_dirty = true;
            }
        }
        if pl.player.vis_dirty {
            pl.player.vis_dirty = false;
            self.lists_dirty = true;
        }
        match (pl.follow, self.selected) {
            (true, Some(n)) => {
                if let Some((mn, mx)) = pl.player.subtree_bounds(m, n) {
                    let c = [(mn[0] + mx[0]) * 0.5, (mn[1] + mx[1]) * 0.5, (mn[2] + mx[2]) * 0.5];
                    if let Some((prev_node, prev)) = pl.follow_at {
                        let d = [c[0] - prev[0], c[1] - prev[1], c[2] - prev[2]];
                        if prev_node == n && d != [0.0; 3] {
                            self.cam.translate(d);
                            self.dirty = true;
                        }
                    }
                    pl.follow_at = Some((n, c));
                }
            }
            _ => pl.follow_at = None,
        }
    }

    fn toolbar(&mut self, ui: &mut egui::Ui, shared: &mut Shared, scene: &LoadedScene, title: &str) {
        let m = &scene.model;
        let mut export_glb = None;
        let mut load_config = None;
        ui.horizontal_wrapped(|ui| {
            if scene.config_names.len() > 1 {
                ui.label("Раскраска").on_hover_text("Вариант материалов из файла: обычный и камуфляжи (configArchive)");
                let cur = scene.config_names.get(self.config).cloned().unwrap_or_default();
                ui.add_enabled_ui(self.job.is_none(), |ui| {
                    egui::ComboBox::from_id_salt("m3d_config").selected_text(cur).show_ui(ui, |ui| {
                        for (i, n) in scene.config_names.iter().enumerate() {
                            if ui.selectable_label(i == self.config, n).clicked() && i != self.config {
                                load_config = Some(i);
                            }
                        }
                    });
                });
                if self.job.is_some() {
                    ui.spinner();
                }
                ui.separator();
            }
            if m.max_lod > 0 {
                ui.label("LOD");
                egui::ComboBox::from_id_salt("m3d_lod").width(44.0).selected_text(self.lod.to_string()).show_ui(ui, |ui| {
                    for l in 0..=m.max_lod {
                        if ui.selectable_value(&mut self.lod, l, l.to_string()).changed() {
                            self.lists_dirty = true;
                        }
                    }
                });
            }
            if self.has_switch {
                ui.label("Состояние").on_hover_text("Переключатель объекта (switch): например, целый и разрушенный вариант");
                egui::ComboBox::from_id_salt("m3d_switch").width(44.0).selected_text(self.switch.to_string()).show_ui(ui, |ui| {
                    for s in 0..=m.max_switch.max(0) {
                        if ui.selectable_value(&mut self.switch, s, s.to_string()).changed() {
                            self.lists_dirty = true;
                        }
                    }
                });
            }
            ui.separator();
            let mut redraw = false;
            redraw |= ui.checkbox(&mut self.textures, "Текстуры").changed();
            redraw |= ui.checkbox(&mut self.lighting, "Свет").changed();
            redraw |= ui.checkbox(&mut self.fill, "Заливка").changed();
            redraw |= ui.checkbox(&mut self.wire, "Каркас").changed();
            if redraw {
                self.dirty = true;
            }
            let mut relist = false;
            relist |= ui.checkbox(&mut self.normals, "Нормали").changed();
            relist |= ui.checkbox(&mut self.bboxes, "Габариты").changed();
            relist |= ui.checkbox(&mut self.grid, "Сетка").changed();
            relist |= ui.checkbox(&mut self.show_hidden, "Скрытые в файле").on_hover_text("Показать объекты, выключенные флагами в самой сцене").changed();
            if relist {
                self.lists_dirty = true;
            }
            ui.separator();
            if ui.button("Показать всё (F)").clicked() {
                self.framed = false;
            }
            ui.menu_button("Экспорт", |ui| {
                ui.label(RichText::new("Видимые части, текущий LOD").weak());
                if ui.button("glTF (.glb)…").clicked() {
                    export_glb = Some(true);
                    ui.close();
                }
                if ui.button("OBJ + MTL + PNG…").clicked() {
                    export_glb = Some(false);
                    ui.close();
                }
            });
            if self.export_job.is_some() {
                ui.spinner();
                ui.label("экспорт…");
            }
        });
        if let Some(glb) = export_glb {
            self.start_export(ui.ctx(), shared, glb, title);
        }
        if let Some(k) = load_config {
            self.spawn_load(ui.ctx(), k);
        }
    }

    fn status_ui(&self, ui: &mut egui::Ui, scene: &LoadedScene, fly_text: &str) {
        let m = &scene.model;
        ui.horizontal(|ui| {
            ui.label(
                RichText::new(format!(
                    "Видно частей: {} из {} · треугольников: {} · вызовов отрисовки: {}",
                    group((self.opaque.len() + self.blended.len()) as u64),
                    group(m.parts.len() as u64),
                    group(self.tris),
                    group(self.draws as u64)
                ))
                .small(),
            );
            ui.label(RichText::new(format!("· {fly_text}")).small())
                .on_hover_text("WASD — полёт вперёд, влево, назад, вправо; Q/E — вниз и вверх; 1–9 — скорость");
            if self.normals_cut {
                ui.label(RichText::new("нормали показаны не все — их слишком много").small().color(Color32::from_rgb(230, 170, 80)));
            }
            if !scene.warnings.is_empty() {
                ui.label(RichText::new(format!("⚠ предупреждений: {}", scene.warnings.len())).small().color(Color32::from_rgb(230, 170, 80))).on_hover_ui(|ui| {
                    for w in scene.warnings.iter().take(30) {
                        ui.label(w);
                    }
                });
            }
        });
    }

    fn tree_ui(&mut self, ui: &mut egui::Ui, m: &Model) {
        let w = ui.available_width();
        ui.allocate_ui_with_layout(Vec2::new(w, 24.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("✖").on_hover_text("Очистить поиск").clicked() {
                self.filter.clear();
            }
            ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("Поиск узла…").desired_width(ui.available_width()));
        });
        if self.filter != self.rows_filter {
            self.rows_dirty = true;
        }
        ui.horizontal_wrapped(|ui| {
            if ui.small_button("Все").on_hover_text("Показать все узлы").clicked() {
                self.node_vis.fill(true);
                self.lists_dirty = true;
            }
            if ui.small_button("Ничего").on_hover_text("Скрыть все узлы").clicked() {
                self.node_vis.fill(false);
                self.lists_dirty = true;
            }
            if ui
                .small_button("Как при открытии")
                .on_hover_text("Скрыты точки крепления HP_*, «_crash», туман, небо, рамка карты и запасные пушки и башни")
                .clicked()
            {
                self.node_vis = self.default_vis.clone();
                self.lists_dirty = true;
            }
            if ui.small_button("Свернуть").clicked() {
                self.expanded.fill(false);
                self.rows_dirty = true;
            }
        });
        ui.separator();
        if self.rows_dirty {
            self.rebuild_rows(m);
        }
        let row_h = ui.spacing().interact_size.y;
        let mut sa = egui::ScrollArea::vertical().id_salt("m3d_nodes_scroll").auto_shrink([false, false]);
        if self.scroll_to_sel > 0 {
            if let Some(pos) = self.selected.and_then(|s| self.rows.iter().position(|r| r.0 == s)) {
                let y = pos as f32 * (row_h + ui.spacing().item_spacing.y);
                sa = sa.vertical_scroll_offset((y - 120.0).max(0.0));
            }
            self.scroll_to_sel -= 1;
            ui.ctx().request_repaint();
        }
        let rows = std::mem::take(&mut self.rows);
        let mut clicked = None;
        let mut framed = None;
        let filtering = !self.filter.trim().is_empty();
        sa.show_rows(ui, row_h, rows.len(), |ui, range| {
            for &(n, depth) in &rows[range] {
                let node = &m.nodes[n];
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    ui.add_space(depth as f32 * 12.0);
                    if !node.children.is_empty() && !filtering {
                        if expander(ui, self.expanded[n], row_h).clicked() {
                            self.expanded[n] = !self.expanded[n];
                            self.rows_dirty = true;
                        }
                    } else {
                        ui.add_space(14.0);
                    }
                    let mut v = self.node_vis[n];
                    if ui.checkbox(&mut v, "").on_hover_text("Показать или скрыть узел вместе с дочерними").changed() {
                        self.node_vis[n] = v;
                        self.lists_dirty = true;
                    }
                    let name = if node.name.is_empty() { "(без имени)" } else { node.name.as_str() };
                    let text = if v { RichText::new(name) } else { RichText::new(name).weak() };
                    let resp = ui.selectable_label(self.selected == Some(n), text);
                    if !node.parts.is_empty() {
                        ui.label(RichText::new(node.parts.len().to_string()).small().weak()).on_hover_text("Частей (батчей) у узла");
                    }
                    if resp.clicked() {
                        clicked = Some(n);
                    }
                    if resp.double_clicked() {
                        framed = Some(n);
                    }
                    resp.on_hover_text("Щелчок — выбрать, двойной щелчок — приблизить");
                });
            }
        });
        self.rows = rows;
        if let Some(n) = clicked {
            self.select(m, Some(n), false);
        }
        if let Some(n) = framed {
            self.frame_node = Some(n);
        }
    }

    fn viewport(&mut self, ui: &mut egui::Ui, shared: &mut Shared, scene: &LoadedScene) {
        let m = &scene.model;
        let rect = ui.available_rect_before_wrap();
        if rect.width() < 8.0 || rect.height() < 8.0 {
            return;
        }
        let resp = ui.allocate_rect(rect, Sense::click_and_drag());
        let aspect = rect.width() / rect.height();
        if self.lists_dirty {
            self.rebuild_lists(m);
        } else if self.lines_dirty {
            self.rebuild_lines(m);
        }
        if !self.framed {
            // Карта при открытии: в кадре поле боя; F — всё видимое.
            let land = if self.first_frame { m.landscape.as_ref().map(|l| (l.bbox_min, l.bbox_max)) } else { None };
            if let Some((mn, mx)) = land.or(self.bounds) {
                self.cam.frame(mn, mx, aspect);
            }
            self.stop_fly();
            self.first_frame = false;
            self.framed = true;
            self.dirty = true;
        }
        if let Some(n) = self.frame_node.take() {
            // Во время игры сцены объект может быть уже не там, где в файле.
            let b = match &self.play {
                Some(pl) => pl.player.subtree_bounds(m, n),
                None => self.node_bounds(m, n),
            };
            if let Some((mn, mx)) = b {
                self.cam.frame(mn, mx, aspect);
                self.stop_fly();
                self.dirty = true;
            }
        }
        // Полёт: WASD — вперёд/влево/назад/вправо, Q/E — вниз/вверх, 1–9 — скорость.
        // Буквы берутся по месту на клавиатуре, так что работают и в русской раскладке.
        let scale = self.fly_scale(m);
        let mut level = shared.settings.fly_level();
        if !ui.ctx().egui_wants_keyboard_input() {
            let (axes, digit, dt) = ui.input(|i| {
                let plain = !(i.modifiers.ctrl || i.modifiers.alt || i.modifiers.command);
                let down = |k: egui::Key| plain && i.key_down(k);
                let axis = |pos: egui::Key, neg: egui::Key| down(pos) as i32 as f32 - down(neg) as i32 as f32;
                let digit = FLY_KEYS.iter().position(|&k| plain && i.key_pressed(k)).map(|p| p as u8 + 1);
                ([axis(egui::Key::W, egui::Key::S), axis(egui::Key::D, egui::Key::A), axis(egui::Key::E, egui::Key::Q)], digit, i.stable_dt.clamp(0.0, 0.1))
            });
            if let Some(l) = digit {
                if l != level {
                    level = l;
                    shared.settings.fly_speed = l;
                    shared.settings.save();
                }
                self.speed_flash = Some(Instant::now());
            }
            if axes != [0.0; 3] {
                if !self.fly {
                    self.start_fly(scale);
                }
                let v = self.cam.fly_dir(axes[0], axes[1], axes[2]);
                let step = render3d::fly_speed(scale, level) * dt;
                self.cam.translate([v[0] * step, v[1] * step, v[2] * step]);
                self.dirty = true;
                // Пока клавиша нажата — кадр за кадром.
                ui.ctx().request_repaint();
            }
        }
        let speed = render3d::fly_speed(scale, level);
        // Мышь: ЛКМ — вращать (в полёте — осмотреться на месте), ПКМ/СКМ — сдвигать,
        // колесо — масштаб (в полёте — шаг вперёд-назад).
        if resp.dragged_by(egui::PointerButton::Primary) {
            let d = resp.drag_delta();
            if self.fly {
                self.cam.look(-d.x * 0.006, d.y * 0.006);
            } else {
                self.cam.yaw -= d.x * 0.008;
                self.cam.pitch = (self.cam.pitch + d.y * 0.008).clamp(-1.55, 1.55);
            }
            self.dirty = true;
        }
        if resp.dragged_by(egui::PointerButton::Secondary) || resp.dragged_by(egui::PointerButton::Middle) {
            let d = resp.drag_delta();
            if self.fly {
                // Сотая доля секунды полёта на точку экрана.
                self.cam.pan_scaled(d.x, d.y, speed * 0.01);
            } else {
                self.cam.pan(d.x, d.y, rect.height());
            }
            self.dirty = true;
        }
        if resp.hovered() {
            let (scroll, zoom) = ui.input(|i| (i.smooth_scroll_delta().y, i.zoom_delta()));
            if self.fly {
                // Деление колеса (≈ 50 точек) — полсекунды полёта вперёд или назад.
                let amount = scroll + zoom.max(1e-3).ln() / 0.0025;
                if amount.abs() > 1e-3 {
                    let f = self.cam.fly_dir(1.0, 0.0, 0.0);
                    let step = amount * speed * 0.01;
                    self.cam.translate([f[0] * step, f[1] * step, f[2] * step]);
                    self.dirty = true;
                }
            } else {
                let mut k = 1.0 / zoom.max(1e-3);
                if scroll != 0.0 {
                    k *= (-scroll * 0.0025).exp();
                }
                if (k - 1.0).abs() > 1e-4 {
                    self.cam.dist = (self.cam.dist * k).clamp(0.01, 200_000.0);
                    self.dirty = true;
                }
            }
        }
        if ui.input(|i| i.key_pressed(egui::Key::F) && i.modifiers.is_none()) && !ui.ctx().egui_wants_keyboard_input() {
            self.framed = false;
            ui.ctx().request_repaint();
        }
        let shooting = self.play.as_ref().is_some_and(|p| p.shoot);
        if shooting && resp.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        if resp.clicked() {
            if let Some(p) = resp.interact_pointer_pos() {
                let x = (p.x - rect.min.x) / rect.width() * 2.0 - 1.0;
                let y = 1.0 - (p.y - rect.min.y) / rect.height() * 2.0;
                let (o, d) = self.cam.ray(x, y, aspect);
                let all: Vec<usize> = self.opaque.iter().chain(&self.blended).copied().collect();
                let hit = scene3d::pick_hit(m, &all, o, d, self.play.as_ref().map(|pl| &pl.player));
                if let Some(pl) = self.play.as_mut().filter(|pl| pl.shoot) {
                    let point = hit.map(|(_, t)| [o[0] + d[0] * t, o[1] + d[1] * t, o[2] + d[2] * t]);
                    let res = hit.map(|(pi, _)| pl.player.shoot(m, &scene.scenario, m.parts[pi].node, d));
                    let broke = matches!(res, Some(Shot::Destroyed(_) | Shot::Toppled(_)));
                    let (text, color) = match res {
                        Some(Shot::Destroyed(n)) => (format!("Разрушен: {}", m.nodes[n].name), Color32::from_rgb(255, 140, 70)),
                        Some(Shot::Toppled(n)) => (format!("Падает: {}", m.nodes[n].name), Color32::from_rgb(250, 210, 90)),
                        Some(Shot::AlreadyDone(n)) => (format!("Уже сломан: {}", m.nodes[n].name), Color32::from_gray(190)),
                        Some(Shot::Solid(n)) => (format!("Не ломается: {}", m.nodes[n].name), Color32::from_rgb(150, 180, 220)),
                        None => ("Мимо".to_string(), Color32::from_gray(170)),
                    };
                    if broke && !pl.running {
                        // Падение и цепочки событий идут по часам.
                        pl.running = true;
                        pl.last_tick = None;
                    }
                    pl.marks.push(ShotMark { at: Instant::now(), point, screen: p, text, color });
                    ui.ctx().request_repaint();
                } else {
                    self.select(m, hit.map(|(pi, _)| m.parts[pi].node), true);
                    if self.lines_dirty {
                        self.rebuild_lines(m);
                    }
                }
            }
        }
        // Цель отрисовки под размер области в физических пикселях.
        let ppp = ui.ctx().pixels_per_point();
        let (w, h) = ((rect.width() * ppp).round() as u32, (rect.height() * ppp).round() as u32);
        let Some(rs) = shared.wgpu.clone() else { return };
        let Some(r) = self.ready.as_mut() else { return };
        if self.target.as_ref().is_none_or(|t| t.target.width != w || t.target.height != h) {
            let t = Target::new(&r.renderer.device, w, h);
            match &mut self.target {
                Some(vt) => {
                    rs.renderer.write().update_egui_texture_from_wgpu_texture(&rs.device, &t.view_unorm, wgpu::FilterMode::Linear, vt.id);
                    vt.target = t;
                }
                None => {
                    let id = rs.renderer.write().register_native_texture(&rs.device, &t.view_unorm, wgpu::FilterMode::Linear);
                    self.target = Some(ViewTarget { target: t, id, rs: rs.clone() });
                }
            }
            self.dirty = true;
        }
        let Some(vt) = self.target.as_ref() else { return };
        if self.dirty {
            let mut blended = self.blended.clone();
            render3d::sort_back_to_front(m, &mut blended, self.cam.eye());
            self.draws = r.gpu.render(
                &r.renderer,
                m,
                &vt.target,
                &FrameParams {
                    view_proj: self.cam.view_proj(aspect),
                    cam_pos: self.cam.eye(),
                    cam_right: self.cam.basis().1,
                    cam_up: self.cam.basis().2,
                    light_dir: self.cam.light_dir(),
                    textures: self.textures,
                    lighting: self.lighting,
                    fill: self.fill,
                    wire: self.wire,
                    opaque: &self.opaque,
                    blended: &blended,
                    clear: [0.021, 0.024, 0.03],
                },
            );
            self.dirty = false;
        }
        let painter = ui.painter_at(rect);
        painter.image(vt.id, rect, Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
        let hint = if shooting {
            format!("Щелчок — выстрел: ломает заборы, ящики, машины, сараи, валит деревья и столбы · ЛКМ с перетаскиванием — вращать · ПКМ/СКМ — сдвигать · колесо — масштаб · WASD, Q/E — полёт ({level})")
        } else if self.fly {
            format!("Полёт: WASD — вперёд, влево, назад, вправо · Q/E — вниз, вверх · ЛКМ — осмотреться · ПКМ/СКМ — сдвиг · колесо — шаг · 1–9 — скорость ({level}) · F — обратно к орбите")
        } else {
            format!("ЛКМ — вращать · ПКМ/СКМ — сдвигать · колесо — масштаб · щелчок — выбрать узел · F — показать всё · WASD, Q/E — полёт · 1–9 — скорость ({level})")
        };
        let hint_color = Color32::from_gray(140);
        let galley = painter.layout(hint, FontId::proportional(12.0), hint_color, (rect.width() - 16.0).max(60.0));
        let pos = rect.left_bottom() + Vec2::new(8.0, -6.0 - galley.size().y);
        // Тёмная подложка, чтобы подсказку было видно и поверх светлой модели.
        painter.rect_filled(Rect::from_min_size(pos, galley.size()).expand2(Vec2::new(5.0, 2.0)), 4.0, Color32::from_black_alpha(120));
        painter.galley(pos, galley, hint_color);
        if let Some(t) = self.speed_flash {
            let age = t.elapsed().as_secs_f32();
            if age < 1.6 {
                // Видна полторы секунды, последние 0.4 — гаснет.
                let a = ((1.6 - age) / 0.4).min(1.0);
                let text = format!("Скорость полёта: {level} из 9 · {}", human_speed(speed));
                let galley = painter.layout_no_wrap(text, FontId::proportional(16.0), Color32::from_white_alpha((255.0 * a) as u8));
                let pos = rect.center_top() + Vec2::new(-galley.size().x * 0.5, 16.0);
                painter.rect_filled(Rect::from_min_size(pos, galley.size()).expand2(Vec2::new(12.0, 6.0)), 6.0, Color32::from_black_alpha((180.0 * a) as u8));
                painter.galley(pos, galley, Color32::WHITE);
                ui.ctx().request_repaint();
            } else {
                self.speed_flash = None;
            }
        }
        if self.opaque.is_empty() && self.blended.is_empty() {
            painter.text(rect.center(), Align2::CENTER_CENTER, "Нет видимых частей: включите узлы в списке слева", FontId::proportional(15.0), Color32::from_gray(170));
        }
        let vp = self.cam.view_proj(aspect);
        if let Some(pl) = self.play.as_mut() {
            // Журнал последних событий (за 8 секунд игры) — слева сверху.
            let now = pl.player.time;
            let recent: Vec<&play::LogLine> = pl.player.log.iter().rev().take_while(|l| now - l.time < 8.0).take(6).collect();
            let mut y = rect.min.y + 8.0;
            for l in recent.into_iter().rev() {
                let text = match m.nodes.get(l.node) {
                    Some(n) => format!("{}  {} — {}", clock(l.time), n.name, l.text),
                    None => format!("{}  {}", clock(l.time), l.text),
                };
                let g = painter.layout(text, FontId::proportional(13.0), Color32::from_gray(230), (rect.width() * 0.6).max(120.0));
                let pos = egui::pos2(rect.min.x + 10.0, y);
                painter.rect_filled(Rect::from_min_size(pos, g.size()).expand2(Vec2::new(6.0, 2.0)), 3.0, Color32::from_black_alpha(150));
                y += g.size().y + 6.0;
                painter.galley(pos, g, Color32::WHITE);
            }
            // Выстрелы: трассер из-под камеры, вспышка в точке попадания и что случилось.
            pl.marks.retain(|mk| mk.at.elapsed().as_secs_f32() < MARK_LIFE);
            let gun = egui::pos2(rect.center().x, rect.max.y);
            for mk in &pl.marks {
                let age = mk.at.elapsed().as_secs_f32();
                let a = (1.0 - age / MARK_LIFE).clamp(0.0, 1.0);
                let pos = mk.point.and_then(|p| project(&vp, p, rect)).unwrap_or(mk.screen);
                if age < 0.2 && mk.point.is_some() {
                    painter.line_segment([gun, pos], Stroke::new(2.5, Color32::from_rgb(255, 225, 140).gamma_multiply(1.0 - age / 0.2)));
                }
                painter.circle_stroke(pos, 5.0 + age * 26.0, Stroke::new(2.0, mk.color.gamma_multiply(a)));
                let g = painter.layout_no_wrap(mk.text.clone(), FontId::proportional(14.0), mk.color.gamma_multiply(a));
                let tp = pos + Vec2::new(-g.size().x * 0.5, -30.0 - g.size().y);
                painter.rect_filled(Rect::from_min_size(tp, g.size()).expand2(Vec2::new(6.0, 3.0)), 4.0, Color32::from_black_alpha((170.0 * a) as u8));
                painter.galley(tp, g, Color32::WHITE);
            }
            if !pl.marks.is_empty() {
                ui.ctx().request_repaint();
            }
        }
    }

    fn start_export(&mut self, ctx: &egui::Context, shared: &mut Shared, glb: bool, title: &str) {
        let Some(r) = &self.ready else { return };
        let parts: Vec<usize> = self.opaque.iter().chain(&self.blended).copied().collect();
        if parts.is_empty() {
            shared.error("Нечего экспортировать: нет видимых частей.");
            return;
        }
        let base = scene3d::bare_name(title);
        let stem = base.strip_suffix(".sc2").unwrap_or(&base).to_string();
        let path = if glb {
            shared.save_dialog("Экспорт модели в glTF", &format!("{stem}.glb"), ("glTF (двоичный)", &["glb"]))
        } else {
            shared.save_dialog("Экспорт модели в OBJ", &format!("{stem}.obj"), ("Wavefront OBJ", &["obj"]))
        };
        let Some(path) = path else { return };
        let prot = shared.protected();
        let scene = r.scene.clone();
        let res = r.resolver.clone();
        self.export_job = Some(Job::spawn("Экспорт модели", ctx, move || scene3d::export_model(&scene, &parts, &*res, &path, &prot)));
    }

    /// Выбрать узел по имени и показать его крупно (для автоснимков BLITZ_NODE).
    /// false — сцена ещё грузится или узла с геометрией нет.
    pub fn focus_named(&mut self, name: &str) -> bool {
        let Some(scene) = self.ready.as_ref().map(|r| r.scene.clone()) else { return false };
        let m = &scene.model;
        let low = name.to_lowercase();
        let has_geometry = |n: usize| match &self.play {
            Some(pl) => pl.player.subtree_bounds(m, n).is_some(),
            None => self.node_bounds(m, n).is_some(),
        };
        let Some(n) = (0..m.nodes.len()).find(|&i| m.nodes[i].name.to_lowercase().contains(&low) && has_geometry(i)) else { return false };
        self.select(m, Some(n), true);
        self.frame_node = Some(n);
        true
    }

    /// Сценарий выбранного узла и его ближайших родителей: анимация, состояния,
    /// разрушаемость, действия.
    fn script_ui(&self, ui: &mut egui::Ui, scene: &LoadedScene, pl: &PlayState, n: usize) {
        use super::doc::row;
        let (m, sc) = (&scene.model, &scene.scenario);
        ui.separator();
        ui.heading("Сценарий");
        let mut any = false;
        if let Some(b) = pl.player.breakable_at(m, sc, n) {
            let what = if sc.entities.get(b).and_then(|e| e.collision).is_some_and(|c| blitz_formats::scenario::falls(c.kind)) { "падает" } else { "разрушается" };
            ui.label(RichText::new(format!("От выстрела {what}: «{}»", m.nodes[b].name)).color(Color32::from_rgb(250, 190, 100)));
            any = true;
        }
        let mut cur = Some(n);
        let mut depth = 0;
        while let (Some(c), true) = (cur, depth < 5) {
            let Some(e) = sc.entities.get(c) else { break };
            let mut items: Vec<(&str, String)> = Vec::new();
            if let Some(a) = e.animation {
                if let Some(d) = sc.animations.get(&a.data) {
                    let rep = play::repeats_word(a.repeats);
                    items.push(("Анимация", format!("{:.1} с, {rep}, ключей {}", d.duration / a.time_scale.max(1e-3), d.keys.len())));
                }
            }
            if let Some(mo) = &e.motion {
                let bones = e.skeleton.as_ref().map(|s| s.joints.len()).unwrap_or(0);
                let info = match (&mo.clip, bones) {
                    (_, 0) => format!("{} (у объекта нет скелета — не двигается)", mo.file),
                    (None, _) => format!("{} (файл не найден — не двигается)", mo.file),
                    (Some(c), _) => {
                        let rep = play::repeats_word(mo.repeats);
                        format!("{}: {:.1} с, {rep}, костей {bones}", mo.file, c.duration / mo.rate.max(1e-3))
                    }
                };
                items.push(("Скелетная анимация", info));
            }
            if let Some(s) = &e.switcher {
                let now = pl.player.state.get(c).copied().unwrap_or(-1);
                let names: Vec<String> = s.states.iter().enumerate().map(|(i, st)| format!("{i} «{st}»")).collect();
                items.push(("Состояния", format!("{}; сейчас {now}", names.join(", "))));
            }
            if let Some(col) = e.collision {
                items.push(("Столкновения", format!("{}, прочность {}", play::collision_name(col.kind), col.health)));
            }
            if let Some(p) = &e.particles {
                items.push(("Эффект частиц", format!("излучателей {} (не показывается)", p.emitters)));
            }
            if !e.sounds.is_empty() {
                items.push(("Звук", e.sounds.join(", ")));
            }
            for a in e.actions.iter().take(12) {
                let target = a.target_entity.and_then(|t| m.nodes.get(t)).map(|t| t.name.as_str());
                items.push(("Действие", play::describe_action(a, target)));
            }
            if e.actions.len() > 12 {
                items.push(("", format!("… и ещё действий: {}", e.actions.len() - 12)));
            }
            if !items.is_empty() {
                if c != n {
                    ui.label(RichText::new(format!("У родителя «{}»:", m.nodes[c].name)).weak());
                }
                egui::Grid::new(("m3d_script", c)).num_columns(2).spacing([10.0, 4.0]).striped(true).show(ui, |ui| {
                    for (k, v) in items {
                        row(ui, k, v);
                    }
                });
                any = true;
            }
            cur = m.nodes[c].parent;
            depth += 1;
        }
        if !any {
            ui.add(egui::Label::new(RichText::new("У узла и его ближайших родителей нет анимаций, действий и разрушения.").weak()).wrap());
        }
    }

    /// Свойства выбранного узла и сцены (правая панель). Длинные значения переносятся.
    pub fn selection_ui(&self, ui: &mut egui::Ui) {
        use super::doc::row;
        let Some(r) = &self.ready else { return };
        let m = &r.scene.model;
        ui.add_space(6.0);
        ui.heading("Выбранный узел");
        match self.selected {
            None => {
                ui.add(egui::Label::new(RichText::new("Щёлкните по модели или выберите узел в списке слева.").weak()).wrap());
            }
            Some(n) => {
                let node = &m.nodes[n];
                let mut path = vec![node.name.clone()];
                let mut cur = node.parent;
                while let Some(c) = cur {
                    path.push(m.nodes[c].name.clone());
                    cur = m.nodes[c].parent;
                }
                path.reverse();
                egui::Grid::new("m3d_sel").num_columns(2).spacing([10.0, 4.0]).striped(true).show(ui, |ui| {
                    row(ui, "Имя", node.name.clone());
                    row(ui, "Путь", path.join(" / "));
                    row(ui, "Дочерних", node.children.len().to_string());
                    row(ui, "Положение", vec3([node.local[12], node.local[13], node.local[14]]));
                    row(ui, "В мире", vec3([node.world[12], node.world[13], node.world[14]]));
                    if let Some(w) = self.play.as_ref().and_then(|pl| pl.player.world.get(n)).filter(|w| **w != node.world) {
                        row(ui, "Сейчас", vec3([w[12], w[13], w[14]]));
                    }
                    row(ui, "Частей", node.parts.len().to_string());
                });
                for &pi in &node.parts {
                    let p = &m.parts[pi];
                    let md = &m.meshes[p.mesh];
                    let mat = &m.materials[p.material];
                    let active = m.part_active(p, self.lod, self.switch);
                    let lod = if p.lod < 0 { "любой".to_string() } else { p.lod.to_string() };
                    egui::CollapsingHeader::new(format!("Часть {pi}: LOD {lod}{}", if active { "" } else { " (не видна)" }))
                        .id_salt(("m3d_part", pi))
                        .default_open(node.parts.len() <= 2)
                        .show(ui, |ui| {
                            egui::Grid::new(("m3d_part_grid", pi)).num_columns(2).spacing([10.0, 4.0]).striped(true).show(ui, |ui| {
                                row(ui, "Класс", p.class.clone());
                                row(ui, "Сетка", format!("{} вершин, {} треугольников", group(md.positions.len() as u64), group((md.indices.len() / 3) as u64)));
                                if let Some(id) = m.mesh_ids.get(p.mesh).filter(|&&id| id != 0) {
                                    row(ui, "Группа полигонов", format!("{id:016X}"));
                                }
                                row(ui, "Переключатель", if p.switch < 0 { "любой".to_string() } else { p.switch.to_string() });
                                row(ui, "Скрыта в файле", if p.hidden_in_file { "да" } else { "нет" });
                                row(ui, "Материал", mat.name.clone());
                                row(ui, "Шейдер", mat.fx.clone());
                                let alpha = if mat.alpha_blend {
                                    "смешивание".to_string()
                                } else if mat.alpha_test {
                                    format!("отсечение по альфе ({:.2})", mat.alpha_cutoff)
                                } else {
                                    "нет".to_string()
                                };
                                row(ui, "Прозрачность", alpha);
                                if mat.service {
                                    row(ui, "Служебная", "объём тени, в игре не виден");
                                }
                                let size = r.scene.texture_sizes.get(p.material).copied().flatten().map(|(w, h)| format!(" ({w}×{h})")).unwrap_or_default();
                                row(ui, "Цвет", format!("{}{size}", r.scene.texture_notes.get(p.material).cloned().unwrap_or_default()));
                                for (slot, t) in &mat.textures {
                                    row(ui, slot, t.clone());
                                }
                            });
                        });
                }
                if let Some(pl) = &self.play {
                    self.script_ui(ui, &r.scene, pl, n);
                }
            }
        }
        ui.separator();
        ui.heading("Сцена");
        egui::Grid::new("m3d_scene").num_columns(2).spacing([10.0, 4.0]).striped(true).show(ui, |ui| {
            row(ui, "Узлов", group(m.nodes.len() as u64));
            row(ui, "Частей", group(m.parts.len() as u64));
            row(ui, "Сеток", group(m.meshes.len() as u64));
            row(ui, "Материалов", group(m.materials.len() as u64));
            if r.scene.config_names.len() > 1 {
                row(ui, "Раскрасок", format!("{} (сейчас «{}»)", r.scene.config_names.len(), r.scene.config_names[r.scene.config]));
            }
            row(
                ui,
                "Текстур на видеокарте",
                format!("{} ({:.1} МБ, до {} пикс.)", r.gpu.texture_count, r.gpu.texture_bytes as f64 / 1048576.0, r.scene.texture_limit),
            );
            if r.gpu.skipped_meshes > 0 {
                row(ui, "Сеток без треугольников", format!("{} (линии или меньше трёх индексов)", r.gpu.skipped_meshes));
            }
            row(ui, "Уровней LOD", format!("{}", m.max_lod + 1));
            if let Some(g) = &r.scene.scg_name {
                row(ui, "Геометрия", g.clone());
            }
            if let Some(l) = &m.landscape {
                let size = [l.bbox_max[0] - l.bbox_min[0], l.bbox_max[1] - l.bbox_min[1], l.bbox_max[2] - l.bbox_min[2]];
                row(ui, "Ландшафт", format!("{}, {:.0} × {:.0} м, перепад {:.0} м", l.heightmap, size[0], size[1], size[2]));
            }
            if let Some(pl) = self.play.as_ref().filter(|p| p.useful) {
                let (sw, trees, poles) = pl.player.breakables(&r.scene.scenario);
                row(ui, "Анимаций по ключам", pl.keyframed.to_string());
                row(ui, "Скелетных анимаций", pl.skeletal.to_string());
                row(ui, "Разрушаемых объектов", group(sw as u64));
                row(ui, "Деревьев и кустов", group(trees as u64));
                row(ui, "Столбов и фонарей", group(poles as u64));
            }
            row(ui, "Видеокарта", r.renderer.adapter_name.clone());
        });
        if !r.scene.warnings.is_empty() {
            egui::CollapsingHeader::new(format!("Предупреждения ({})", r.scene.warnings.len())).id_salt("m3d_warn").show(ui, |ui| {
                for w in &r.scene.warnings {
                    ui.add(egui::Label::new(RichText::new(w).color(Color32::from_rgb(230, 170, 80))).wrap());
                }
            });
        }
    }
}
