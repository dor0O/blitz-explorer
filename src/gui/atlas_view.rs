//! Атласы UI (Data/Gfx): описание спрайта .txt поверх его текстуры.
//!
//! Проверено на 11.22: обычно .txt описывает один спрайт (часто один кадр), а общая
//! текстура папки (texture0.packed.webp, texture0@2x.packed.webp) хранит кадры многих
//! спрайтов той же папки. Поэтому показываются все спрайты с той же текстурой,
//! открытый выделен. Экспорт — текстура целиком или кадры по отдельности в PNG.

use std::path::PathBuf;
use std::sync::Arc;

use blitz_formats::dump::{self, Kind};
use blitz_formats::picture::{self, RgbaImage};
use blitz_formats::sprite::{self, SpriteSheet};
use blitz_formats::vfs::{self, Vfs};
use blitz_formats::{export, texture};
use eframe::egui::{self, Color32, FontId, Rect, RichText, Stroke, Vec2};

use super::doc::{Document, Loc};
use super::image_view::ImageCanvas;
use super::Shared;
use crate::jobs::Job;

struct Sprite {
    /// Имя спрайта (файл .txt без расширения).
    name: String,
    sheet: SpriteSheet,
    /// Открытый спрайт.
    current: bool,
    /// Номер текстуры описания → номер в общем списке текстур атласа.
    tex_map: Vec<Option<usize>>,
}

struct AtlasTex {
    /// Имя из описания (например, texture0.packed.webp).
    name: String,
    /// Где найдена (путь в игре или на диске).
    path: Option<String>,
    image: Result<RgbaImage, String>,
}

struct Loaded {
    textures: Vec<AtlasTex>,
    sprites: Vec<Sprite>,
    warnings: Vec<String>,
}

enum Place {
    Vfs(Arc<Vfs>, String),
    Disk(PathBuf),
}

pub struct AtlasView {
    load: Option<Job<Loaded>>,
    data: Option<Loaded>,
    error: Option<String>,
    tex: usize,
    shown_tex: Option<usize>,
    canvas: ImageCanvas,
    show_all: bool,
    show_names: bool,
    filter: String,
    /// (спрайт, кадр).
    selected: Option<(usize, usize)>,
    hovered: Option<(usize, usize)>,
    focus_current: bool,
    export: Option<Job<String>>,
}

fn strip_txt(n: &str) -> String {
    let n = n.strip_suffix(".dvpl").unwrap_or(n);
    n.strip_suffix(".txt").unwrap_or(n).to_string()
}

fn decode_picture(name: &str, data: &[u8]) -> Result<RgbaImage, String> {
    match dump::detect(name, data) {
        Kind::Texture => {
            let info = texture::parse(data).map_err(|e| e.to_string())?;
            let s = info.surfaces.iter().filter(|s| s.face == 0).min_by_key(|s| s.mip).ok_or("в текстуре нет поверхностей")?;
            picture::decode_surface(data, &info, s).map_err(|e| e.to_string())
        }
        _ => picture::decode_image(data, &vfs::ext_of(name)).map(|x| x.0).map_err(|e| e.to_string()),
    }
}

fn load_atlas(title: String, text: Arc<Vec<u8>>, place: Place) -> Result<Loaded, String> {
    let txt = String::from_utf8_lossy(&text).to_string();
    let sheet = sprite::parse(&txt).map_err(|e| e.to_string())?;
    let mut warnings = sheet.warnings.clone();
    // Текстуры открытого спрайта.
    let mut textures = Vec::new();
    for t in &sheet.textures {
        let found: Option<(String, Vec<u8>)> = match &place {
            Place::Vfs(v, dir) => v.resolve_texture(dir, t).and_then(|i| vfs::load(&v.entries[i].sources[0].path).ok().map(|l| (v.entries[i].logical.clone(), l.data))),
            Place::Disk(dir) => vfs::resolve_on_disk(dir, t, true).and_then(|p| vfs::load(&p).ok().map(|l| (p.display().to_string(), l.data))),
        };
        let (path, image) = match found {
            Some((p, d)) => {
                let img = crate::jobs::guarded(|| decode_picture(&p, &d));
                (Some(p), img)
            }
            None => (None, Err(format!("не найдена текстура «{t}»"))),
        };
        if let Err(e) = &image {
            warnings.push(format!("{t}: {e}"));
        }
        textures.push(AtlasTex { name: t.clone(), path, image });
    }
    // Другие спрайты той же папки с теми же текстурами.
    let own = strip_txt(vfs::file_name(&title)).to_lowercase();
    let siblings: Vec<(String, PathBuf)> = match &place {
        Place::Vfs(v, dir) => match v.dir_index.get(&dir.to_lowercase()) {
            Some(&d) => v.dirs[d]
                .files
                .iter()
                .map(|&i| &v.entries[i])
                .filter(|e| vfs::ext_of(&e.logical) == "txt")
                .map(|e| (vfs::file_name(&e.logical).to_string(), e.sources[0].path.clone()))
                .collect(),
            None => Vec::new(),
        },
        Place::Disk(dir) => match std::fs::read_dir(dir) {
            Ok(rd) => rd
                .flatten()
                .filter_map(|e| {
                    let n = e.file_name().to_string_lossy().to_string();
                    let l = n.to_lowercase();
                    (l.ends_with(".txt") || l.ends_with(".txt.dvpl")).then(|| (n, e.path()))
                })
                .collect(),
            Err(_) => Vec::new(),
        },
    };
    let siblings: Vec<(String, PathBuf)> = siblings.into_iter().filter(|(n, _)| strip_txt(n).to_lowercase() != own).take(5000).collect();
    let wanted: Vec<String> = sheet.textures.iter().map(|t| t.to_lowercase()).collect();
    let parsed = crate::jobs::par_map(siblings, |(n, p)| {
        let l = vfs::load(&p).ok()?;
        let t = String::from_utf8_lossy(&l.data).to_string();
        if !sprite::looks_like_sprite(&t) {
            return None;
        }
        let s = sprite::parse(&t).ok()?;
        s.textures.iter().any(|x| wanted.contains(&x.to_lowercase())).then_some((strip_txt(&n), s))
    });
    let map = |s: &SpriteSheet| s.textures.iter().map(|t| wanted.iter().position(|w| *w == t.to_lowercase())).collect::<Vec<_>>();
    let mut sprites = vec![Sprite { name: strip_txt(vfs::file_name(&title)), tex_map: map(&sheet), sheet, current: true }];
    let mut others: Vec<Sprite> = parsed.into_iter().flatten().map(|(n, s)| Sprite { name: n, tex_map: map(&s), sheet: s, current: false }).collect();
    others.sort_by_key(|s| s.name.to_lowercase());
    sprites.extend(others);
    Ok(Loaded { textures, sprites, warnings })
}

pub fn show(doc: &mut Document, ui: &mut egui::Ui, shared: &mut Shared) {
    if doc.atlas.is_none() {
        let place = match (&doc.loc, &shared.vfs, &doc.logical_dir) {
            (Loc::Vfs(_), Some(v), Some(dir)) => Place::Vfs(v.clone(), dir.clone()),
            _ => Place::Disk(doc.disk_path.parent().map(|p| p.to_path_buf()).unwrap_or_default()),
        };
        let (title, data) = (doc.title.clone(), doc.data.clone());
        doc.atlas = Some(AtlasView {
            load: Some(Job::spawn("Загрузка атласа", ui.ctx(), move || load_atlas(title, data, place))),
            data: None,
            error: None,
            tex: 0,
            shown_tex: None,
            canvas: ImageCanvas::default(),
            show_all: true,
            show_names: true,
            filter: String::new(),
            selected: None,
            hovered: None,
            focus_current: true,
            export: None,
        });
    }
    let name = doc.file_name();
    if let Some(v) = doc.atlas.as_mut() {
        v.ui(ui, shared, &name);
    }
}

/// Кадр в координатах текстуры.
fn frame_rect(f: &sprite::Frame) -> [f32; 4] {
    [f.x as f32, f.y as f32, f.w as f32, f.h as f32]
}

impl AtlasView {
    fn ui(&mut self, ui: &mut egui::Ui, shared: &mut Shared, file_name: &str) {
        let ctx = ui.ctx().clone();
        if let Some(j) = &mut self.load {
            match j.poll() {
                Some(Ok(d)) => {
                    // Показать текстуру первого кадра открытого спрайта.
                    self.tex = d.sprites[0].sheet.frames.first().and_then(|f| d.sprites[0].tex_map.get(f.texture).copied().flatten()).unwrap_or(0);
                    self.data = Some(d);
                    self.load = None;
                }
                Some(Err(e)) => {
                    self.error = Some(e);
                    self.load = None;
                }
                None => {}
            }
        }
        if let Some(j) = &mut self.export {
            if let Some(r) = j.poll() {
                self.export = None;
                match r {
                    Ok(m) => shared.info(m),
                    Err(e) => shared.error(format!("Экспорт: {e}")),
                }
            }
        }
        if let Some(e) = &self.error {
            ui.colored_label(Color32::from_rgb(240, 120, 100), format!("Не удалось разобрать описание спрайта: {e}"));
            ui.label("Текст файла — на вкладке «Текст».");
            return;
        }
        let Some(data) = self.data.as_ref() else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Загрузка текстуры и соседних спрайтов…");
            });
            return;
        };
        // Картинка в холст.
        if self.shown_tex != Some(self.tex) {
            if let Some(Ok(img)) = data.textures.get(self.tex).map(|t| &t.image) {
                self.canvas.set_image(&ctx, &format!("atlas_{}", self.tex), img, false);
                if self.focus_current {
                    // Открытый спрайт маленький — сразу приблизить к нему.
                    let cur = &data.sprites[0];
                    if let Some(f) = cur.sheet.frames.iter().find(|f| cur.tex_map.get(f.texture).copied().flatten() == Some(self.tex)) {
                        let (iw, ih) = (img.width as f32, img.height as f32);
                        if (f.w as f32) < iw * 0.5 || (f.h as f32) < ih * 0.5 {
                            self.canvas.focus(frame_rect(f));
                        }
                        self.selected = Some((0, cur.sheet.frames.iter().position(|x| std::ptr::eq(x, f)).unwrap_or(0)));
                    }
                    self.focus_current = false;
                }
            }
            self.shown_tex = Some(self.tex);
        }
        // Панель инструментов.
        let mut want_fit = false;
        let mut want_1to1 = false;
        let mut export_tex = false;
        let mut export_frame = false;
        let mut export_all = false;
        ui.horizontal_wrapped(|ui| {
            if data.textures.len() > 1 {
                egui::ComboBox::from_id_salt("atlas_tex").selected_text(data.textures.get(self.tex).map(|t| t.name.clone()).unwrap_or_default()).show_ui(ui, |ui| {
                    for (i, t) in data.textures.iter().enumerate() {
                        ui.selectable_value(&mut self.tex, i, &t.name);
                    }
                });
                ui.separator();
            }
            if ui.button("Вписать").clicked() {
                want_fit = true;
            }
            if ui.button("1:1").clicked() {
                want_1to1 = true;
            }
            ui.label(format!("{:.0} %", self.canvas.zoom * 100.0));
            ui.separator();
            ui.checkbox(&mut self.show_all, "Все спрайты текстуры").on_hover_text("Показывать кадры других спрайтов этой папки, лежащие в той же текстуре");
            ui.checkbox(&mut self.show_names, "Подписи");
            ui.checkbox(&mut self.canvas.grid, "Сетка");
            ui.checkbox(&mut self.canvas.show_checker, "Шахматка");
            ui.separator();
            let has_img = data.textures.get(self.tex).is_some_and(|t| t.image.is_ok());
            if ui.add_enabled(has_img, egui::Button::new("Текстура в PNG…")).clicked() {
                export_tex = true;
            }
            if ui.add_enabled(has_img && self.selected.is_some(), egui::Button::new("Кадр в PNG…")).clicked() {
                export_frame = true;
            }
            if ui.add_enabled(has_img && self.export.is_none(), egui::Button::new("Все кадры в PNG…")).on_hover_text("Каждый кадр показанных спрайтов — отдельным PNG в выбранную папку").clicked() {
                export_all = true;
            }
            if self.export.is_some() {
                ui.spinner();
            }
        });
        if want_fit {
            self.canvas.fit();
        }
        if want_1to1 {
            self.canvas.one_to_one(ui);
        }
        // Список спрайтов и кадров слева.
        let mut clicked_item: Option<((usize, usize), bool)> = None;
        egui::Panel::left("atlas_list").resizable(true).default_size(240.0).min_size(160.0).show(ui, |ui| {
            let w = ui.available_width();
            ui.allocate_ui_with_layout(Vec2::new(w, 24.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("✖").on_hover_text("Очистить").clicked() {
                    self.filter.clear();
                }
                ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("Поиск спрайта или кадра…").desired_width(ui.available_width()));
            });
            let f = self.filter.trim().to_lowercase();
            let shown_sprites = if self.show_all { data.sprites.len() } else { 1 };
            ui.label(RichText::new(format!("Спрайтов: {shown_sprites} · кадров: {}", data.sprites.iter().take(shown_sprites).map(|s| s.sheet.frames.len()).sum::<usize>())).weak());
            egui::ScrollArea::vertical().id_salt("atlas_scroll").auto_shrink([false, false]).show(ui, |ui| {
                for (si, s) in data.sprites.iter().enumerate().take(shown_sprites) {
                    let sprite_match = f.is_empty() || s.name.to_lowercase().contains(&f);
                    let frames: Vec<usize> = (0..s.sheet.frames.len()).filter(|&k| sprite_match || s.sheet.frames[k].name.to_lowercase().contains(&f)).collect();
                    if frames.is_empty() {
                        continue;
                    }
                    let head = if s.current { RichText::new(format!("● {}", s.name)).color(Color32::from_rgb(255, 180, 80)).strong() } else { RichText::new(&s.name) };
                    let one = s.sheet.frames.len() == 1;
                    let sel = self.selected.is_some_and(|x| x.0 == si) && one;
                    let r = ui.selectable_label(sel, head).on_hover_text(format!("размер спрайта {} × {}, кадров {}", s.sheet.width, s.sheet.height, s.sheet.frames.len()));
                    if r.clicked() || r.double_clicked() {
                        clicked_item = Some(((si, frames[0]), r.double_clicked()));
                    }
                    if !one {
                        for &k in &frames {
                            let fr = &s.sheet.frames[k];
                            let sel = self.selected == Some((si, k));
                            let r = ui.selectable_label(sel, RichText::new(format!("    {}  {}×{}", fr.name, fr.w, fr.h)).small());
                            if r.clicked() || r.double_clicked() {
                                clicked_item = Some(((si, k), r.double_clicked()));
                            }
                        }
                    }
                }
            });
        });
        if let Some(((si, k), double)) = clicked_item {
            self.selected = Some((si, k));
            let s = &data.sprites[si];
            if let Some(t) = s.sheet.frames.get(k).and_then(|fr| s.tex_map.get(fr.texture).copied().flatten()) {
                if t != self.tex {
                    self.tex = t;
                }
            }
            if double {
                if let Some(fr) = s.sheet.frames.get(k) {
                    self.canvas.focus(frame_rect(fr));
                }
            }
        }
        // Нижняя строка: пиксель, кадр под курсором, выбранный кадр.
        egui::Panel::bottom("atlas_status").exact_size(22.0).show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(Ok(img)) = data.textures.get(self.tex).map(|t| &t.image) {
                    let name = &data.textures[self.tex].name;
                    let r = ui.label(RichText::new(format!("{name}: {} × {}", img.width, img.height)).weak());
                    if let Some(p) = &data.textures[self.tex].path {
                        r.on_hover_text(p);
                    }
                    if let Some((x, y)) = self.canvas.hover {
                        let p = img.pixel(x, y);
                        ui.separator();
                        ui.label(RichText::new(format!("x {x}, y {y}  #{:02X}{:02X}{:02X}{:02X}", p[0], p[1], p[2], p[3])).monospace());
                    }
                }
                let describe = |(si, k): (usize, usize)| {
                    let s = &data.sprites[si];
                    s.sheet.frames.get(k).map(|f| {
                        let n = if s.sheet.frames.len() > 1 { format!("{} / {}", s.name, f.name) } else { s.name.clone() };
                        format!("{n}: x {} y {} · {}×{} · смещение ({}, {})", f.x, f.y, f.w, f.h, f.off_x, f.off_y)
                    })
                };
                if let Some(t) = self.hovered.and_then(describe) {
                    ui.separator();
                    ui.label(RichText::new(t).color(Color32::WHITE));
                } else if let Some(t) = self.selected.and_then(describe) {
                    ui.separator();
                    ui.label(RichText::new(t).color(Color32::from_rgb(255, 220, 90)));
                }
                if !data.warnings.is_empty() {
                    ui.separator();
                    ui.label(RichText::new(format!("⚠ {}", data.warnings.len()))).on_hover_text(data.warnings.join("\n"));
                }
            });
        });
        // Холст с прямоугольниками кадров.
        let tex = self.tex;
        if let Some(Err(e)) = data.textures.get(tex).map(|t| &t.image) {
            ui.colored_label(Color32::from_rgb(240, 150, 100), format!("Текстура «{}»: {e}", data.textures[tex].name));
            return;
        }
        let (show_all, show_names, selected) = (self.show_all, self.show_names, self.selected);
        let mut hovered = None;
        let resp = self.canvas.ui(ui, |painter, xf, resp| {
            // Кадр под курсором — наименьший по площади.
            let hover_px = resp.hover_pos().map(|m| ((m.x - xf.origin.x) / xf.scale, (m.y - xf.origin.y) / xf.scale));
            let mut best: Option<((usize, usize), f32)> = None;
            let n = if show_all { data.sprites.len() } else { 1 };
            for (si, s) in data.sprites.iter().enumerate().take(n) {
                for (k, f) in s.sheet.frames.iter().enumerate() {
                    if s.tex_map.get(f.texture).copied().flatten() != Some(tex) {
                        continue;
                    }
                    if let Some((px, py)) = hover_px {
                        if px >= f.x as f32 && py >= f.y as f32 && px < (f.x + f.w) as f32 && py < (f.y + f.h) as f32 {
                            let area = (f.w * f.h) as f32;
                            if best.is_none_or(|b| area < b.1) {
                                best = Some(((si, k), area));
                            }
                        }
                    }
                }
            }
            hovered = best.map(|b| b.0);
            for (si, s) in data.sprites.iter().enumerate().take(n) {
                for (k, f) in s.sheet.frames.iter().enumerate() {
                    if s.tex_map.get(f.texture).copied().flatten() != Some(tex) {
                        continue;
                    }
                    let r = Rect::from_min_max(xf.to_screen(f.x as f32, f.y as f32), xf.to_screen((f.x + f.w) as f32, (f.y + f.h) as f32));
                    let (stroke, label_col) = if selected == Some((si, k)) {
                        (Stroke::new(2.5, Color32::from_rgb(255, 220, 60)), Color32::from_rgb(255, 230, 120))
                    } else if hovered == Some((si, k)) {
                        (Stroke::new(1.5, Color32::WHITE), Color32::WHITE)
                    } else if s.current {
                        (Stroke::new(1.5, Color32::from_rgb(255, 160, 60)), Color32::from_rgb(255, 190, 110))
                    } else {
                        (Stroke::new(1.0, Color32::from_rgba_unmultiplied(110, 170, 255, 170)), Color32::from_rgba_unmultiplied(170, 205, 255, 220))
                    };
                    painter.rect_stroke(r, 0.0, stroke, egui::StrokeKind::Outside);
                    if show_names && r.width() > 36.0 && r.height() > 12.0 {
                        let text = if s.sheet.frames.len() > 1 { format!("{} {}", s.name, f.name) } else { s.name.clone() };
                        painter.with_clip_rect(r.intersect(painter.clip_rect())).text(r.left_top() + Vec2::new(2.0, 1.0), egui::Align2::LEFT_TOP, text, FontId::proportional(11.0), label_col);
                    }
                }
            }
        });
        self.hovered = hovered;
        if resp.clicked() {
            if let Some(h) = hovered {
                self.selected = Some(h);
            }
        }
        // Экспорт.
        if export_tex || export_frame || export_all {
            let Some(Ok(img)) = data.textures.get(self.tex).map(|t| &t.image) else { return };
            let stem = file_name.trim_end_matches(".txt");
            if export_tex {
                let tname = data.textures[self.tex].name.clone();
                let base = tname.split('.').next().unwrap_or("texture").to_string();
                if let Some(p) = shared.save_dialog("Текстура атласа в PNG", &format!("{base}.png"), ("PNG", &["png"])) {
                    match img.to_png() {
                        Ok(png) => {
                            if shared.write_file(&p, &png) {
                                shared.info(format!("Сохранено: {}", p.display()));
                            }
                        }
                        Err(e) => shared.error(e),
                    }
                }
            } else if export_frame {
                if let Some((si, k)) = self.selected {
                    let s = &data.sprites[si];
                    if let Some(f) = s.sheet.frames.get(k) {
                        match img.crop(f.x as i64, f.y as i64, f.w as i64, f.h as i64) {
                            Some(c) => {
                                let n = if s.sheet.frames.len() > 1 { format!("{}_{}", s.name, f.name) } else { s.name.clone() };
                                if let Some(p) = shared.save_dialog("Кадр в PNG", &format!("{}.png", export::safe_name(&n)), ("PNG", &["png"])) {
                                    match c.to_png() {
                                        Ok(png) => {
                                            if shared.write_file(&p, &png) {
                                                shared.info(format!("Сохранено: {}", p.display()));
                                            }
                                        }
                                        Err(e) => shared.error(e),
                                    }
                                }
                            }
                            None => shared.error("Кадр пустой или за пределами текстуры"),
                        }
                    }
                }
            } else if let Some(dir) = shared.pick_folder(&format!("Куда сохранить кадры атласа {stem}")) {
                // Кадры показанных спрайтов с этой текстуры.
                let n = if self.show_all { data.sprites.len() } else { 1 };
                let mut jobs: Vec<(String, RgbaImage)> = Vec::new();
                for s in data.sprites.iter().take(n) {
                    for f in &s.sheet.frames {
                        if s.tex_map.get(f.texture).copied().flatten() != Some(self.tex) {
                            continue;
                        }
                        if let Some(c) = img.crop(f.x as i64, f.y as i64, f.w as i64, f.h as i64) {
                            let nm = if s.sheet.frames.len() > 1 { format!("{}_{}", s.name, f.name) } else { s.name.clone() };
                            jobs.push((format!("{}.png", export::safe_name(&nm)), c));
                        }
                    }
                }
                let prot = shared.protected();
                self.export = Some(Job::spawn("Экспорт кадров", &ctx, move || {
                    if vfs::is_inside_any(&dir, prot.iter().map(|p| p.as_path())) {
                        return Err(format!("нельзя писать в папку игры: {}", dir.display()));
                    }
                    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
                    let total = jobs.len();
                    let errs: Vec<String> = crate::jobs::par_map(jobs, |(name, c)| -> Result<(), String> {
                        let png = c.to_png()?;
                        std::fs::write(dir.join(&name), png).map_err(|e| format!("{name}: {e}"))
                    })
                    .into_iter()
                    .filter_map(|r| r.err())
                    .collect();
                    if errs.is_empty() {
                        Ok(format!("Сохранено кадров: {total} в {}", dir.display()))
                    } else {
                        Err(format!("ошибок {} из {total}: {}", errs.len(), errs[0]))
                    }
                }));
            }
        }
    }
}
