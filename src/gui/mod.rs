//! Окно программы: меню, обозреватель, просмотрщики, свойства, строка состояния.

pub mod atlas_view;
pub mod audio_view;
pub mod doc;
pub mod hex_view;
pub mod image_view;
pub mod ka_view;
pub mod model_view;
pub mod mods_view;
pub mod text_view;
pub mod tree;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use blitz_formats::vfs::{self, Root, RootKind, Vfs};
use blitz_formats::{dvpl, util};
use eframe::egui::{self, Color32};

use crate::jobs::Job;
use doc::{Document, Loc, View};
use crate::settings::Settings;
use tree::{TreeAction, TreeState};

/// Общие ресурсы для просмотрщиков.
pub struct Shared {
    pub vfs: Option<Arc<Vfs>>,
    pub settings: Settings,
    pub toasts: Vec<(Instant, String, bool)>,
    pub wgpu: Option<eframe::egui_wgpu::RenderState>,
    /// 3D-конвейеры (создаются при первом открытии модели).
    pub r3d: Option<Arc<crate::render3d::Renderer>>,
}

impl Shared {
    pub fn renderer3d(&mut self) -> Result<Arc<crate::render3d::Renderer>, String> {
        if let Some(r) = &self.r3d {
            return Ok(r.clone());
        }
        let rs = self.wgpu.as_ref().ok_or("3D недоступно: окно запущено без wgpu")?;
        let info = rs.adapter.get_info();
        let r = Arc::new(crate::render3d::Renderer::new(rs.device.clone(), rs.queue.clone(), format!("{} ({:?})", info.name, info.backend))?);
        self.r3d = Some(r.clone());
        Ok(r)
    }

    pub fn info(&mut self, msg: impl Into<String>) {
        self.toasts.push((Instant::now(), msg.into(), false));
    }

    pub fn error(&mut self, msg: impl Into<String>) {
        self.toasts.push((Instant::now(), msg.into(), true));
    }

    /// Папки, куда писать нельзя: Data, packs и папки игры над ними.
    pub fn protected(&self) -> Vec<PathBuf> {
        let mut v = self.settings.protected_dirs();
        if let Some(vfs) = &self.vfs {
            v.extend(vfs.roots.iter().map(|r| r.path.clone()));
        }
        v
    }

    pub fn check_target(&self, p: &Path) -> Result<(), String> {
        let prot = self.protected();
        if vfs::is_inside_any(p, prot.iter().map(|x| x.as_path())) {
            Err(format!("Нельзя сохранять в папку игры:\n{}\nВыберите другую папку.", p.display()))
        } else {
            Ok(())
        }
    }

    /// Выбор папки для экспорта (с проверкой, что это не папка игры).
    pub fn pick_folder(&mut self, title: &str) -> Option<PathBuf> {
        let mut d = rfd::FileDialog::new().set_title(title);
        if let Some(dir) = &self.settings.export_dir {
            d = d.set_directory(dir);
        }
        let p = d.pick_folder()?;
        if let Err(e) = self.check_target(&p) {
            self.error(e);
            return None;
        }
        self.settings.export_dir = Some(p.clone());
        self.settings.save();
        Some(p)
    }

    /// Выбор файла для сохранения.
    pub fn save_dialog(&mut self, title: &str, name: &str, filter: (&str, &[&str])) -> Option<PathBuf> {
        let mut d = rfd::FileDialog::new().set_title(title).set_file_name(name).add_filter(filter.0, filter.1);
        if let Some(dir) = &self.settings.export_dir {
            d = d.set_directory(dir);
        }
        let p = d.save_file()?;
        if let Err(e) = self.check_target(&p) {
            self.error(e);
            return None;
        }
        if let Some(dir) = p.parent() {
            self.settings.export_dir = Some(dir.to_path_buf());
            self.settings.save();
        }
        Some(p)
    }

    pub fn write_file(&mut self, p: &Path, bytes: &[u8]) -> bool {
        if let Err(e) = self.check_target(p) {
            self.error(e);
            return false;
        }
        if let Some(d) = p.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        match std::fs::write(p, bytes) {
            Ok(()) => true,
            Err(e) => {
                self.error(format!("Не удалось записать {}: {e}", p.display()));
                false
            }
        }
    }
}

struct Busy {
    job: Job<String>,
    done: Arc<AtomicUsize>,
    total: usize,
    /// Установка или удаление мода: после неё файлы игры другие.
    mods: bool,
}

struct SettingsDialog {
    data: String,
    packs: String,
}

pub struct App {
    shared: Shared,
    tree: TreeState,
    scan: Option<(Job<Vfs>, Arc<AtomicUsize>)>,
    doc: Option<Document>,
    loading: Option<(Job<Document>, Loc)>,
    busy: Option<Busy>,
    show_props: bool,
    settings_dialog: Option<SettingsDialog>,
    show_help: bool,
    show_about: bool,
    mods: mods_view::ModsView,
    pending_open: Option<PathBuf>,
    history: Vec<Loc>,
    autoshot: Option<AutoShot>,
}

/// Служебный автоснимок окна для проверки (переменные окружения BLITZ_SHOT и др.).
struct AutoShot {
    path: PathBuf,
    open: Option<String>,
    view: Option<String>,
    search: Option<String>,
    delay: Duration,
    ready_at: Option<Instant>,
    opened: bool,
    requested: bool,
    done: Arc<std::sync::atomic::AtomicBool>,
    /// Нажатия клавиш и щелчки по времени (мс от открытия файла), BLITZ_KEYS:
    /// «7@2000» — нажать и отпустить, «W+@2500» — нажать, «W-@4000» — отпустить,
    /// «C640x300@3000» — щелчок левой кнопкой в точке окна (640, 300).
    keys: Vec<(u64, ScriptEvent)>,
    next_key: usize,
    /// BLITZ_NODE: в 3D выбрать узел с этим именем и показать его крупно.
    node: Option<String>,
}

#[derive(Debug, Clone, Copy)]
enum ScriptEvent {
    Key(egui::Key, bool),
    Mouse(egui::Pos2, bool),
}

impl AutoShot {
    fn from_env() -> Option<AutoShot> {
        let path = PathBuf::from(std::env::var_os("BLITZ_SHOT")?);
        let var = |k: &str| std::env::var(k).ok().filter(|s| !s.is_empty());
        Some(AutoShot {
            path,
            open: var("BLITZ_OPEN"),
            view: var("BLITZ_VIEW"),
            search: var("BLITZ_SEARCH"),
            delay: Duration::from_millis(var("BLITZ_DELAY_MS").and_then(|s| s.parse().ok()).unwrap_or(1500)),
            ready_at: None,
            opened: false,
            requested: false,
            done: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            keys: var("BLITZ_KEYS").map(|s| parse_key_script(&s)).unwrap_or_default(),
            next_key: 0,
            node: var("BLITZ_NODE"),
        })
    }

    /// Подмешать в ввод кадра нажатия, время которых пришло.
    fn inject_keys(&mut self, raw: &mut egui::RawInput) {
        let Some(ready) = self.ready_at else { return };
        let ms = ready.elapsed().as_millis() as u64;
        while let Some(&(t, ev)) = self.keys.get(self.next_key) {
            if t > ms {
                break;
            }
            match ev {
                ScriptEvent::Key(key, pressed) => {
                    raw.events.push(egui::Event::Key { key, physical_key: Some(key), pressed, repeat: false, modifiers: egui::Modifiers::NONE })
                }
                ScriptEvent::Mouse(pos, pressed) => {
                    raw.events.push(egui::Event::PointerMoved(pos));
                    raw.events.push(egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: egui::Modifiers::NONE });
                }
            }
            self.next_key += 1;
        }
    }
}

fn parse_key_script(s: &str) -> Vec<(u64, ScriptEvent)> {
    let mut v = Vec::new();
    for tok in s.split(',') {
        let Some((k, t)) = tok.trim().split_once('@') else { continue };
        let Ok(ms) = t.trim().parse::<u64>() else { continue };
        // Щелчок: нажать и через 80 мс отпустить (в разных кадрах, как рукой).
        if let Some((x, y)) = k.trim().strip_prefix('C').and_then(|c| c.split_once('x')) {
            if let (Ok(x), Ok(y)) = (x.parse::<f32>(), y.parse::<f32>()) {
                let p = egui::pos2(x, y);
                v.push((ms, ScriptEvent::Mouse(p, true)));
                v.push((ms + 80, ScriptEvent::Mouse(p, false)));
                continue;
            }
        }
        let (name, mode) = if let Some(n) = k.strip_suffix('+') {
            (n, Some(true))
        } else if let Some(n) = k.strip_suffix('-') {
            (n, Some(false))
        } else {
            (k, None)
        };
        let Some(key) = egui::Key::from_name(name.trim()) else { continue };
        match mode {
            Some(pressed) => v.push((ms, ScriptEvent::Key(key, pressed))),
            None => {
                v.push((ms, ScriptEvent::Key(key, true)));
                v.push((ms, ScriptEvent::Key(key, false)));
            }
        }
    }
    // Устойчивая сортировка: нажатие остаётся перед отпусканием.
    v.sort_by_key(|x| x.0);
    v
}

pub fn run(file: Option<PathBuf>) -> Result<(), String> {
    let icon = make_icon();
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Blitz Explorer")
            .with_inner_size([1480.0, 920.0])
            .with_min_inner_size([900.0, 560.0])
            .with_drag_and_drop(true)
            .with_icon(Arc::new(icon)),
        renderer: eframe::Renderer::Wgpu,
        depth_buffer: 0,
        ..Default::default()
    };
    eframe::run_native("Blitz Explorer", options, Box::new(move |cc| Ok(Box::new(App::new(cc, file)))))
        .map_err(|e| format!("Не удалось открыть окно: {e}"))
}

fn make_icon() -> egui::IconData {
    let n = 64u32;
    let mut rgba = vec![0u8; (n * n * 4) as usize];
    for y in 0..n {
        for x in 0..n {
            let i = ((y * n + x) * 4) as usize;
            let (fx, fy) = (x as f32 / n as f32, y as f32 / n as f32);
            // скруглённый квадрат
            let dx = (fx - 0.5).abs() - 0.38;
            let dy = (fy - 0.5).abs() - 0.38;
            let d = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt() - 0.1;
            if d < 0.0 {
                let t = fy;
                let (r, g, b) = (230.0 - 60.0 * t, 140.0 - 50.0 * t, 40.0);
                // силуэт: корпус, башня, ствол
                let body = (0.22..0.78).contains(&fx) && (0.55..0.72).contains(&fy);
                let turret = (0.36..0.6).contains(&fx) && (0.4..0.56).contains(&fy);
                let gun = (0.58..0.84).contains(&fx) && (0.45..0.5).contains(&fy);
                if body || turret || gun {
                    rgba[i..i + 4].copy_from_slice(&[30, 30, 34, 255]);
                } else {
                    rgba[i..i + 4].copy_from_slice(&[r as u8, g as u8, b as u8, 255]);
                }
            }
        }
    }
    egui::IconData { rgba, width: n, height: n }
}

fn start_scan(ctx: &egui::Context, settings: &Settings) -> Option<(Job<Vfs>, Arc<AtomicUsize>)> {
    let mut roots = Vec::new();
    if let Some(d) = &settings.data_dir {
        roots.push(Root { kind: RootKind::Data, path: d.clone() });
    }
    if let Some(p) = &settings.packs_dir {
        if p.is_dir() {
            roots.push(Root { kind: RootKind::Packs, path: p.clone() });
        }
    }
    if roots.is_empty() {
        return None;
    }
    let progress = Arc::new(AtomicUsize::new(0));
    let pr = progress.clone();
    let ctx2 = ctx.clone();
    let job = Job::spawn("Сканирование папок игры", ctx, move || {
        let v = Vfs::scan(roots, &|n| {
            pr.store(n, Ordering::Relaxed);
            ctx2.request_repaint();
        });
        Ok(v)
    });
    Some((job, progress))
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>, file: Option<PathBuf>) -> App {
        let ctx = &cc.egui_ctx;
        ctx.set_theme(egui::Theme::Dark);
        ctx.all_styles_mut(|s| {
            use egui::{FontFamily, FontId, TextStyle};
            s.text_styles.insert(TextStyle::Body, FontId::new(14.0, FontFamily::Proportional));
            s.text_styles.insert(TextStyle::Button, FontId::new(14.0, FontFamily::Proportional));
            s.text_styles.insert(TextStyle::Monospace, FontId::new(13.0, FontFamily::Monospace));
            s.text_styles.insert(TextStyle::Small, FontId::new(11.0, FontFamily::Proportional));
            s.text_styles.insert(TextStyle::Heading, FontId::new(19.0, FontFamily::Proportional));
            s.spacing.item_spacing = egui::vec2(8.0, 4.0);
        });
        let settings = Settings::load();
        let scan = start_scan(ctx, &settings);
        App {
            shared: Shared { vfs: None, settings, toasts: Vec::new(), wgpu: cc.wgpu_render_state.clone(), r3d: None },
            tree: TreeState::default(),
            scan,
            doc: None,
            loading: None,
            busy: None,
            show_props: true,
            settings_dialog: None,
            show_help: false,
            show_about: false,
            mods: Default::default(),
            pending_open: file,
            history: Vec::new(),
            autoshot: AutoShot::from_env(),
        }
    }

    fn autoshot_step(&mut self, ctx: &egui::Context) {
        let Some(a) = &mut self.autoshot else { return };
        ctx.request_repaint();
        if a.done.load(Ordering::Relaxed) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }
        if self.scan.is_some() {
            return;
        }
        if !a.opened {
            a.opened = true;
            if let Some(s) = &a.search {
                self.tree.search = s.clone();
            }
            // BLITZ_MODS: открыть менеджер модов и проверить мод из этой папки.
            if let Some(dir) = std::env::var_os("BLITZ_MODS") {
                self.mods.open = true;
                self.mods.choose(ctx, PathBuf::from(dir));
            }
            if let (Some(o), Some(vfs)) = (a.open.clone(), self.shared.vfs.clone()) {
                match vfs.find(&o) {
                    Some(i) => {
                        self.tree.reveal(i);
                        self.open(ctx, Loc::Vfs(i));
                    }
                    None => {
                        let p = PathBuf::from(&o);
                        if p.is_file() {
                            self.open_path(ctx, p);
                        }
                    }
                }
            }
            return;
        }
        if self.loading.is_some() {
            return;
        }
        if let (Some(v), Some(d)) = (&a.view, &mut self.doc) {
            if let Some(view) = d.views.iter().copied().find(|x| x.label().eq_ignore_ascii_case(v)) {
                d.view = view;
            }
        }
        if let Some(name) = a.node.clone() {
            // Пока 3D грузится — ждём, часы снимка не идут.
            let focused = self.doc.as_mut().and_then(|d| d.model.as_mut()).is_some_and(|mv| mv.focus_named(&name));
            if !focused {
                return;
            }
            a.node = None;
        }
        let ready = *a.ready_at.get_or_insert_with(Instant::now);
        if !a.requested && ready.elapsed() >= a.delay {
            a.requested = true;
            let path = a.path.clone();
            let done = a.done.clone();
            let ctx2 = ctx.clone();
            ctx.request_screenshot(move |img| {
                let mut px = Vec::with_capacity(img.pixels().len() * 4);
                for c in img.pixels() {
                    px.extend_from_slice(&c.to_srgba_unmultiplied());
                }
                let rgba = blitz_formats::picture::RgbaImage { width: img.width() as u32, height: img.height() as u32, pixels: px };
                if let Ok(png) = rgba.to_png() {
                    let _ = std::fs::write(&path, png);
                }
                done.store(true, Ordering::Relaxed);
                ctx2.request_repaint();
            });
        }
    }

    fn open(&mut self, ctx: &egui::Context, loc: Loc) {
        if let Some(d) = &mut self.doc {
            if d.loc == loc {
                return;
            }
            if let Some(a) = &mut d.audio {
                a.stop();
            }
        }
        if let Loc::Vfs(i) = &loc {
            self.tree.selected_file = Some(*i);
        }
        let vfs = self.shared.vfs.clone();
        let l = loc.clone();
        self.loading = Some((Job::spawn("Открытие файла", ctx, move || doc::load(l, vfs)), loc));
    }

    /// Открыть файл с диска: если он внутри Data/packs — как файл дерева игры.
    fn open_path(&mut self, ctx: &egui::Context, p: PathBuf) {
        if p.is_dir() {
            self.shared.error(format!("Это папка, а не файл: {}", p.display()));
            return;
        }
        if let Some(vfs) = &self.shared.vfs {
            if let Some(i) = vfs.logical_for_disk_path(&p) {
                // Тот же файл, что использует игра? Иначе (перекрытый) — открыть как файл с диска.
                let same = std::fs::canonicalize(&vfs.entries[i].sources[0].path).ok() == std::fs::canonicalize(&p).ok();
                if same {
                    self.tree.reveal(i);
                    self.open(ctx, Loc::Vfs(i));
                    return;
                }
            }
        }
        self.open(ctx, Loc::Disk(p));
    }

    fn poll_jobs(&mut self, ctx: &egui::Context) {
        if let Some((job, _)) = &mut self.scan {
            if let Some(r) = job.poll() {
                self.scan = None;
                match r {
                    Ok(v) => {
                        let v = Arc::new(v);
                        for e in v.scan_errors.iter().take(3) {
                            self.shared.error(format!("Ошибка чтения папки: {e}"));
                        }
                        self.shared.info(format!(
                            "Загружено файлов: {} (перекрыто из packs: {}, только в packs: {})",
                            v.entries.len(),
                            v.overridden,
                            v.only_packs
                        ));
                        self.tree.set_vfs(v.clone());
                        // О неподходящих модах напоминаем один раз, при запуске.
                        let first = self.shared.vfs.replace(v).is_none();
                        if let Some(w) = self.mods.refresh(&self.shared.settings).filter(|_| first) {
                            self.shared.error(w);
                        }
                        if let Some(p) = self.pending_open.take() {
                            self.open_path(ctx, p);
                        }
                    }
                    Err(e) => self.shared.error(e),
                }
            }
        } else if let Some(p) = self.pending_open.take() {
            self.open_path(ctx, p);
        }
        if let Some((job, _)) = &mut self.loading {
            if let Some(r) = job.poll() {
                let (_, loc) = self.loading.take().unwrap();
                match r {
                    Ok(d) => {
                        if let Some(old) = &self.doc {
                            if self.history.last() != Some(&old.loc) {
                                self.history.push(old.loc.clone());
                            }
                            if self.history.len() > 50 {
                                self.history.remove(0);
                            }
                        }
                        self.doc = Some(d);
                    }
                    Err(e) => {
                        let name = match &loc {
                            Loc::Vfs(i) => self.shared.vfs.as_ref().map(|v| v.entries[*i].logical.clone()).unwrap_or_default(),
                            Loc::Disk(p) => p.display().to_string(),
                        };
                        self.shared.error(format!("Не удалось открыть {name}: {e}"));
                    }
                }
            }
        }
        if let Some(b) = &mut self.busy {
            if let Some(r) = b.job.poll() {
                let mods = b.mods;
                self.busy = None;
                match r {
                    Ok(msg) => self.shared.info(msg),
                    Err(e) => self.shared.error(e),
                }
                if mods {
                    self.mods.refresh(&self.shared.settings);
                    self.scan = start_scan(ctx, &self.shared.settings);
                }
            }
        }
    }

    fn handle_drops(&mut self, ctx: &egui::Context) {
        let dropped: Vec<PathBuf> = ctx.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).filter(|p| !p.as_os_str().is_empty()).collect());
        if let Some(p) = dropped.into_iter().next() {
            self.open_path(ctx, p);
        }
    }

    fn save_unpacked(&mut self, loc: Loc) {
        let (name, data) = match (&self.doc, &loc) {
            (Some(d), l) if &d.loc == l => (d.file_name(), Some(d.data.clone())),
            (_, Loc::Vfs(i)) => {
                let Some(vfs) = &self.shared.vfs else { return };
                (vfs::file_name(&vfs.entries[*i].logical).to_string(), None)
            }
            (_, Loc::Disk(p)) => {
                let n = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                (dvpl::strip_dvpl_suffix(&n).unwrap_or(&n).to_string(), None)
            }
        };
        let data = match data {
            Some(d) => d,
            None => {
                let path = match &loc {
                    Loc::Vfs(i) => self.shared.vfs.as_ref().unwrap().entries[*i].sources[0].path.clone(),
                    Loc::Disk(p) => p.clone(),
                };
                match vfs::load(&path) {
                    Ok(l) => Arc::new(l.data),
                    Err(e) => {
                        self.shared.error(format!("{}: {e}", path.display()));
                        return;
                    }
                }
            }
        };
        let Some(dir) = self.shared.pick_folder("Куда сохранить распакованный файл") else { return };
        let target = dir.join(&name);
        if self.shared.write_file(&target, &data) {
            self.shared.info(format!("Сохранено: {}", target.display()));
        }
    }

    fn unpack_dir(&mut self, ctx: &egui::Context, dir_idx: usize) {
        let Some(vfs) = self.shared.vfs.clone() else { return };
        let dir = vfs.dirs[dir_idx].clone();
        let Some(target) = self.shared.pick_folder(&format!("Куда распаковать папку «{}»", dir.name)) else { return };
        let prefix = if dir.path.is_empty() { String::new() } else { format!("{}/", dir.path.to_lowercase()) };
        let base = vfs::parent_dir(&dir.path).to_string();
        let files: Vec<usize> = (0..vfs.entries.len()).filter(|&i| prefix.is_empty() || vfs.entries[i].logical.to_lowercase().starts_with(&prefix)).collect();
        let total = files.len();
        let done = Arc::new(AtomicUsize::new(0));
        let d2 = done.clone();
        let prot = self.shared.protected();
        let job = Job::spawn("Распаковка папки", ctx, move || {
            let errors = std::sync::Mutex::new(Vec::new());
            crate::jobs::par_for_each(files, |i| {
                let e = &vfs.entries[i];
                let rel = if base.is_empty() { e.logical.clone() } else { e.logical[base.len() + 1..].to_string() };
                let out = target.join(rel.replace('/', "\\"));
                let r = (|| -> Result<(), String> {
                    if vfs::is_inside_any(&out, prot.iter().map(|p| p.as_path())) {
                        return Err(format!("{}: папка игры", out.display()));
                    }
                    let l = vfs::load(&e.sources[0].path).map_err(|x| x.to_string())?;
                    if let Some(p) = out.parent() {
                        std::fs::create_dir_all(p).map_err(|x| x.to_string())?;
                    }
                    std::fs::write(&out, &l.data).map_err(|x| format!("{}: {x}", out.display()))
                })();
                if let Err(x) = r {
                    errors.lock().unwrap().push(x);
                }
                d2.fetch_add(1, Ordering::Relaxed);
            });
            let errors = errors.into_inner().unwrap();
            if errors.is_empty() {
                Ok(format!("Распаковано файлов: {total} → {}", target.display()))
            } else {
                Err(format!("Распаковано с ошибками ({} из {total}). Первая: {}", errors.len(), errors[0]))
            }
        });
        self.busy = Some(Busy { job, done, total, mods: false });
    }

    fn pack_files(&mut self, ctx: &egui::Context, folder_mode: bool) {
        let (sources, base): (Vec<PathBuf>, Option<PathBuf>) = if folder_mode {
            let Some(dir) = rfd::FileDialog::new().set_title("Папка с файлами для упаковки").pick_folder() else { return };
            let mut v = Vec::new();
            crate::cli::collect_files(&dir, "", &mut v);
            v.retain(|p| !p.to_string_lossy().to_lowercase().ends_with(".dvpl"));
            (v, Some(dir))
        } else {
            let Some(v) = rfd::FileDialog::new().set_title("Файлы для упаковки в .dvpl").pick_files() else { return };
            (v, None)
        };
        if sources.is_empty() {
            self.shared.error("Нет файлов для упаковки");
            return;
        }
        let Some(target) = self.shared.pick_folder("Куда положить .dvpl") else { return };
        let total = sources.len();
        let done = Arc::new(AtomicUsize::new(0));
        let d2 = done.clone();
        let prot = self.shared.protected();
        let job = Job::spawn("Упаковка в DVPL", ctx, move || {
            let errors = std::sync::Mutex::new(Vec::new());
            crate::jobs::par_for_each(sources, |p| {
                let rel = match &base {
                    Some(b) => p.strip_prefix(b).map(|r| r.to_path_buf()).unwrap_or_else(|_| PathBuf::from(p.file_name().unwrap_or_default())),
                    None => PathBuf::from(p.file_name().unwrap_or_default()),
                };
                let out = target.join(format!("{}.dvpl", rel.display()));
                let r = (|| -> Result<(), String> {
                    if vfs::is_inside_any(&out, prot.iter().map(|x| x.as_path())) {
                        return Err(format!("{}: папка игры", out.display()));
                    }
                    let data = std::fs::read(&p).map_err(|x| format!("{}: {x}", p.display()))?;
                    let packed = dvpl::encode(&data, dvpl::Compression::Lz4Hc).map_err(|x| x.to_string())?;
                    if let Some(d) = out.parent() {
                        std::fs::create_dir_all(d).map_err(|x| x.to_string())?;
                    }
                    std::fs::write(&out, packed).map_err(|x| format!("{}: {x}", out.display()))
                })();
                if let Err(x) = r {
                    errors.lock().unwrap().push(x);
                }
                d2.fetch_add(1, Ordering::Relaxed);
            });
            let errors = errors.into_inner().unwrap();
            if errors.is_empty() {
                Ok(format!("Упаковано в .dvpl (LZ4HC): {total} → {}", target.display()))
            } else {
                Err(format!("Упаковано с ошибками ({} из {total}). Первая: {}", errors.len(), errors[0]))
            }
        });
        self.busy = Some(Busy { job, done, total, mods: false });
    }

    /// Менеджер модов. Единственное место окна, откуда меняется папка игры (packs).
    fn mods_window(&mut self, ctx: &egui::Context) {
        use mods_view::Action;
        let Some(action) = self.mods.show(ctx, &mut self.shared, self.busy.is_some()) else { return };
        let done = Arc::new(AtomicUsize::new(0));
        let d2 = done.clone();
        let step = move |n: usize| d2.store(n, Ordering::Relaxed);
        let (total, job) = match action {
            Action::Install(game, plan, consent) => (plan.files.len(), Job::spawn("Установка мода", ctx, move || crate::mods::install(&game, &plan, consent, &step))),
            Action::Uninstall(m) => (m.files.len(), Job::spawn("Удаление мода", ctx, move || crate::mods::uninstall(&m, &step))),
        };
        self.busy = Some(Busy { job, done, total, mods: true });
    }

    fn menu_bar(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        egui::MenuBar::new().ui(ui, |ui| {
            ui.menu_button("Файл", |ui| {
                if ui.button("Открыть файл…").clicked() {
                    ui.close();
                    let mut d = rfd::FileDialog::new().set_title("Открыть файл");
                    if let Some(dir) = &self.shared.settings.last_open_dir {
                        d = d.set_directory(dir);
                    }
                    if let Some(p) = d.pick_file() {
                        self.shared.settings.last_open_dir = p.parent().map(|x| x.to_path_buf());
                        self.shared.settings.save();
                        self.open_path(&ctx, p);
                    }
                }
                if ui.button("Папки игры…").clicked() {
                    ui.close();
                    let s = &self.shared.settings;
                    self.settings_dialog = Some(SettingsDialog {
                        data: s.data_dir.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
                        packs: s.packs_dir.as_ref().map(|p| p.display().to_string()).unwrap_or_default(),
                    });
                }
                if ui.button("Пересканировать").clicked() {
                    ui.close();
                    self.scan = start_scan(&ctx, &self.shared.settings);
                }
                ui.separator();
                if ui.button("Выход").clicked() {
                    ui.close();
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            });
            ui.menu_button("DVPL", |ui| {
                let cur = self.doc.as_ref().map(|d| d.loc.clone());
                if ui.add_enabled(cur.is_some(), egui::Button::new("Сохранить распакованным…")).clicked() {
                    ui.close();
                    if let Some(l) = cur {
                        self.save_unpacked(l);
                    }
                }
                let dir = self.tree.selected_dir.or_else(|| match (&self.doc, &self.shared.vfs) {
                    (Some(Document { loc: Loc::Vfs(i), .. }), Some(v)) => Some(v.entries[*i].dir),
                    _ => None,
                });
                let dir_name = match (dir, &self.shared.vfs) {
                    (Some(d), Some(v)) => {
                        let p = &v.dirs[d].path;
                        if p.is_empty() { "Data".to_string() } else { p.clone() }
                    }
                    _ => String::new(),
                };
                let label = if dir_name.is_empty() { "Распаковать папку целиком…".to_string() } else { format!("Распаковать папку целиком: {dir_name}…") };
                if ui.add_enabled(dir.is_some() && self.busy.is_none(), egui::Button::new(label)).clicked() {
                    ui.close();
                    if let Some(d) = dir {
                        self.unpack_dir(&ctx, d);
                    }
                }
                ui.separator();
                if ui.add_enabled(self.busy.is_none(), egui::Button::new("Упаковать файлы в .dvpl (LZ4HC)…")).clicked() {
                    ui.close();
                    self.pack_files(&ctx, false);
                }
                if ui.add_enabled(self.busy.is_none(), egui::Button::new("Упаковать папку в .dvpl (LZ4HC)…")).clicked() {
                    ui.close();
                    self.pack_files(&ctx, true);
                }
            });
            if ui.button("Моды").on_hover_text("Менеджер модов: установить из папки, удалить с возвратом прежних файлов").clicked() {
                self.mods.open = !self.mods.open;
                if self.mods.open && self.busy.is_none() {
                    self.mods.refresh(&self.shared.settings);
                }
            }
            ui.menu_button("Вид", |ui| {
                ui.checkbox(&mut self.show_props, "Панель свойств");
            });
            ui.menu_button("Справка", |ui| {
                if ui.button("Управление").clicked() {
                    ui.close();
                    self.show_help = true;
                }
                if ui.button("О программе").clicked() {
                    ui.close();
                    self.show_about = true;
                }
            });
            if !self.history.is_empty() && ui.button("◀ Назад").on_hover_text("Предыдущий открытый файл").clicked() {
                let l = self.history.pop().unwrap();
                self.open(&ctx, l);
                // не добавлять текущий в историю повторно
                self.history.pop();
            }
        });
    }

    fn status_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if let Some((_, p)) = &self.scan {
                ui.spinner();
                ui.label(format!("Сканирование папок игры… {}", p.load(Ordering::Relaxed)));
            } else if let Some(v) = &self.shared.vfs {
                ui.label(format!("Файлов: {}", v.entries.len()));
                ui.colored_label(tree::OVERRIDE_COLOR, format!("перекрыто из packs: {}", v.overridden));
                ui.colored_label(tree::PACKS_ONLY_COLOR, format!("только в packs: {}", v.only_packs));
            } else {
                ui.label("Папки игры не найдены — укажите их: Файл → Папки игры…");
            }
            if let Some((job, _)) = &self.loading {
                ui.separator();
                ui.spinner();
                ui.label(&job.label);
            }
            if let Some(b) = &self.busy {
                ui.separator();
                ui.spinner();
                let d = b.done.load(Ordering::Relaxed);
                ui.label(format!("{}: {d} из {}", b.job.label, b.total));
                ui.add(egui::ProgressBar::new(d as f32 / b.total.max(1) as f32).desired_width(160.0));
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(egui::RichText::new("Только чтение").color(Color32::from_rgb(120, 190, 120)))
                    .on_hover_text("Файлы игры открываются только на чтение. Меняет их лишь кнопка «Установить мод» в менеджере модов — с копиями и возвратом.");
            });
        });
    }

    fn central(&mut self, ui: &mut egui::Ui) {
        let Some(doc) = &mut self.doc else {
            ui.vertical_centered(|ui| {
                ui.add_space(ui.available_height() * 0.3);
                ui.heading("Blitz Explorer");
                ui.add_space(8.0);
                ui.label("Выберите файл в дереве слева или перетащите файл в окно.");
                ui.label(egui::RichText::new("Файлы .dvpl распаковываются автоматически. Игра не изменяется.").weak());
            });
            return;
        };
        ui.horizontal(|ui| {
            for v in doc.views.clone() {
                ui.selectable_value(&mut doc.view, v, v.label());
            }
            ui.separator();
            // Длинный путь обрезается, иначе он раздвигает центральную панель под панель свойств.
            ui.add(egui::Label::new(egui::RichText::new(&doc.title).weak()).truncate()).on_hover_text(&doc.title);
        });
        ui.separator();
        let shared = &mut self.shared;
        match doc.view {
            View::Summary => {
                egui::ScrollArea::both().id_salt("summary").auto_shrink([false, false]).show(ui, |ui| {
                    ui.add(egui::Label::new(egui::RichText::new(&doc.summary).monospace()).wrap_mode(egui::TextWrapMode::Extend));
                });
            }
            View::Text => match &mut doc.text {
                Some(t) => t.ui(ui),
                None => {
                    ui.label("Текст недоступен");
                }
            },
            View::Hex => {
                let data = doc.data.clone();
                doc.hex.ui(ui, &data);
            }
            View::Archive => {
                if let Some(e) = &doc.ka_error {
                    ui.colored_label(Color32::from_rgb(240, 180, 80), format!("⚠ {e}"));
                }
                match &mut doc.ka {
                    Some(k) => k.ui(ui),
                    None => {
                        ui.label("Не удалось разобрать KeyedArchive — смотрите вкладку Hex.");
                    }
                }
            }
            View::Image => image_view::show(doc, ui, shared),
            View::Model => model_view::show(doc, ui, shared),
            View::Sound => audio_view::show(doc, ui, shared),
            View::Atlas => atlas_view::show(doc, ui, shared),
        }
    }

    fn dialogs(&mut self, ctx: &egui::Context) {
        if let Some(d) = &mut self.settings_dialog {
            let mut open = true;
            let mut apply = false;
            egui::Window::new("Папки игры").open(&mut open).collapsible(false).resizable(false).show(ctx, |ui| {
                ui.label("Основные файлы (Data):");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut d.data).desired_width(460.0));
                    if ui.button("Обзор…").clicked() {
                        if let Some(p) = rfd::FileDialog::new().set_title("Папка Data").pick_folder() {
                            d.data = p.display().to_string();
                        }
                    }
                });
                ui.label("Догружаемые файлы (packs), перекрывают Data:");
                ui.horizontal(|ui| {
                    ui.add(egui::TextEdit::singleline(&mut d.packs).desired_width(460.0));
                    if ui.button("Обзор…").clicked() {
                        if let Some(p) = rfd::FileDialog::new().set_title("Папка packs").pick_folder() {
                            d.packs = p.display().to_string();
                        }
                    }
                });
                ui.add_space(6.0);
                if ui.button("Применить и пересканировать").clicked() {
                    apply = true;
                }
            });
            if apply {
                let p = |s: &str| (!s.trim().is_empty()).then(|| PathBuf::from(s.trim()));
                self.shared.settings.data_dir = p(&d.data);
                self.shared.settings.packs_dir = p(&d.packs);
                self.shared.settings.save();
                self.scan = start_scan(ctx, &self.shared.settings);
                open = false;
            }
            if !open {
                self.settings_dialog = None;
            }
        }
        if self.show_help {
            egui::Window::new("Управление").open(&mut self.show_help).collapsible(false).default_width(520.0).show(ctx, |ui| {
                ui.heading("Обозреватель");
                ui.label("Щелчок по файлу — открыть. Щелчок по папке — раскрыть. Правая кнопка — меню (сохранить распакованным, распаковать папку, показать в Проводнике).");
                ui.label("Поиск: несколько слов через пробел — все должны встретиться в пути. Оранжевые файлы — из packs поверх Data, зелёные — только в packs.");
                ui.label("Перетащите любой файл в окно, чтобы открыть его (в том числе вне папки игры).");
                ui.heading("Картинки");
                ui.label("Колесо — масштаб к курсору (1–3200 %). Перетаскивание левой или средней кнопкой — сдвиг. Кнопки «Вписать» и «1:1». При большом увеличении видна сетка пикселей. Каналы R/G/B/A — по отдельности.");
                ui.heading("3D");
                ui.label("Левая кнопка — вращение, правая или средняя — сдвиг, колесо — приближение. F — показать всё. Щелчок по детали — выделить узел и показать его свойства.");
                ui.label("Полёт: W, A, S, D — вперёд, влево, назад, вправо (по направлению взгляда), Q и E — вниз и вверх. 1–9 — скорость полёта (запоминается). В полёте левая кнопка поворачивает взгляд на месте, колесо — шаг вперёд-назад. F — вернуться к вращению вокруг модели.");
                ui.heading("Сценарий карты");
                ui.label("«Начать бой» — часы боя с нуля: в свои секунды пролетают самолёты и дирижабль, работают зенитки, покачиваются лодки, крутятся мельницы. «+10 с» — перемотка, «Скорость» — ×0,25…×4, «Как в файле» — вернуть карту как в файле.");
                ui.label("«Анимации» — всё, что движется, по порядку появления в бою; выбор строки приближает камеру и включает «Следить».");
                ui.label("«Ломать щелчком» — щелчок становится выстрелом: заборы, ящики, машины, сараи разрушаются как в бою, деревья и столбы валятся в сторону выстрела. Перетаскивание левой кнопкой по-прежнему вращает камеру.");
                ui.label("Объекты со скелетом двигаются на костях: на Эль-Аламейне выстрел по табличке будит червя (через 3 с он выпрыгивает из песка за полем боя), светофор на Форджсити от выстрела падает, в ангарах двигаются персонажи. Многие персонажи ангаров скрыты в файле — включите «Скрытые в файле».");
                ui.heading("Звуки (.bnk, .pck, .wem)");
                ui.label("Пробел — слушать / остановить. ↑ и ↓ — соседний звук. Двойной щелчок по строке — слушать. Синие строки — звуки, у которых в банке только начало: они берутся целиком из .pck рядом.");
                ui.heading("Атласы (спрайты .txt)");
                ui.label("Щелчок по рамке или по строке списка — выбрать кадр, двойной щелчок по строке — приблизить к нему. Колесо и перетаскивание — как у картинок.");
                ui.heading("Моды");
                ui.label("Мод — папка с файлами в структуре игры (3d, Gfx, UI…) и описанием mod.json. Кнопка «Моды» вверху: выберите папку, посмотрите, что изменится, и нажмите «Установить мод». Файлы ставятся в packs, заменённые сохраняются; «Удалить» возвращает всё как было.");
                ui.heading("Текст и Hex");
                ui.label("Enter в поле поиска — следующее совпадение.");
            });
        }
        if self.show_about {
            egui::Window::new("О программе").open(&mut self.show_about).collapsible(false).show(ctx, |ui| {
                ui.heading("Blitz Explorer");
                ui.label(format!("Версия {}", env!("CARGO_PKG_VERSION")));
                ui.label("Просмотрщик файлов World of Tanks Blitz и менеджер модов. Файлы игры только читаются; меняет их лишь установка мода — в папке packs, с копиями и возвратом. К процессу игры программа не обращается, в сеть не ходит.");
            });
        }
    }

    fn toasts(&mut self, ctx: &egui::Context) {
        let now = Instant::now();
        self.shared.toasts.retain(|t| now.duration_since(t.0) < Duration::from_secs(if t.2 { 12 } else { 6 }));
        if self.shared.toasts.is_empty() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(500));
        egui::Area::new(egui::Id::unique("toasts")).anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-14.0, -36.0)).show(ctx, |ui| {
            let mut close = None;
            for (i, (_, msg, err)) in self.shared.toasts.iter().enumerate() {
                let fill = if *err { Color32::from_rgb(90, 36, 32) } else { Color32::from_rgb(34, 58, 40) };
                egui::Frame::popup(ui.style()).fill(fill).show(ui, |ui| {
                    ui.set_max_width(460.0);
                    ui.horizontal(|ui| {
                        ui.add(egui::Label::new(msg).wrap());
                        if ui.small_button("✖").clicked() {
                            close = Some(i);
                        }
                    });
                });
            }
            if let Some(i) = close {
                self.shared.toasts.remove(i);
            }
        });
    }
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        if let Some(a) = &mut self.autoshot {
            a.inject_keys(raw_input);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_jobs(&ctx);
        self.handle_drops(&ctx);
        egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui));
        egui::Panel::bottom("status").exact_size(26.0).show(ui, |ui| self.status_bar(ui));
        let actions = egui::Panel::left("explorer").resizable(true).default_size(360.0).min_size(220.0).show(ui, |ui| self.tree.ui(ui)).inner;
        for a in actions {
            match a {
                TreeAction::Open(i) => self.open(&ctx, Loc::Vfs(i)),
                TreeAction::SaveUnpacked(i) => self.save_unpacked(Loc::Vfs(i)),
                TreeAction::UnpackDir(d) => {
                    if self.busy.is_none() {
                        self.unpack_dir(&ctx, d)
                    }
                }
                TreeAction::Reveal(i) => {
                    if let Some(v) = &self.shared.vfs {
                        let p = v.entries[i].sources[0].path.clone();
                        let _ = std::process::Command::new("explorer").arg(format!("/select,{}", p.display())).spawn();
                    }
                }
                TreeAction::CopyText(t) => ctx.copy_text(t),
            }
        }
        if self.show_props && self.doc.is_some() {
            egui::Panel::right("props").resizable(true).default_size(330.0).min_size(220.0).show(ui, |ui| {
                ui.heading("Свойства");
                ui.separator();
                egui::ScrollArea::vertical().id_salt("props_scroll").auto_shrink([false, false]).show(ui, |ui| {
                    if let Some(d) = &self.doc {
                        d.properties_ui(ui);
                        if d.view == View::Model {
                            if let Some(m) = &d.model {
                                ui.separator();
                                m.selection_ui(ui);
                            }
                        }
                    }
                });
            });
        }
        egui::CentralPanel::default().show(ui, |ui| self.central(ui));
        self.dialogs(&ctx);
        self.mods_window(&ctx);
        self.toasts(&ctx);
        // Подсказка при перетаскивании файла в окно.
        if ctx.input(|i| !i.raw.hovered_files.is_empty()) {
            let screen = ctx.content_rect();
            let painter = ctx.layer_painter(egui::LayerId::new(egui::Order::Foreground, egui::Id::unique("drop")));
            painter.rect_filled(screen, 0.0, Color32::from_black_alpha(160));
            painter.text(screen.center(), egui::Align2::CENTER_CENTER, "Отпустите, чтобы открыть файл", egui::FontId::proportional(26.0), Color32::WHITE);
        }
        let _ = util::human_size(0);
        self.autoshot_step(&ctx);
    }
}
