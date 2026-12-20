//! Просмотр картинок: DDS, PVR, WebP, PNG, JPEG, TGA, карты высот, ссылки .tex.
//! Масштаб к курсору 1–3200 %, сдвиг, «Вписать»/«1:1», сетка пикселей, каналы,
//! шахматка под прозрачностью, цвет пикселя под курсором, экспорт в PNG.

use std::sync::Arc;

use blitz_formats::dump::Kind;
use blitz_formats::picture::{self, RgbaImage};
use blitz_formats::texture::{self, TextureInfo};
use blitz_formats::vfs;
use eframe::egui::{self, Color32, Pos2, Rect, Sense, Stroke, TextureHandle, TextureOptions, Vec2};

use super::doc::Document;
use super::Shared;
use crate::jobs::Job;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Channel {
    Rgba,
    Rgb,
    R,
    G,
    B,
    A,
}

impl Channel {
    const LIST: [Channel; 6] = [Channel::Rgba, Channel::Rgb, Channel::R, Channel::G, Channel::B, Channel::A];
    fn label(self) -> &'static str {
        match self {
            Channel::Rgba => "RGBA",
            Channel::Rgb => "RGB",
            Channel::R => "R",
            Channel::G => "G",
            Channel::B => "B",
            Channel::A => "A",
        }
    }
}

/// Картинка с масштабом и сдвигом; общая для просмотра картинок и атласов.
pub struct ImageCanvas {
    pub zoom: f32,
    pan: Vec2,
    fit_pending: bool,
    texture: Option<TextureHandle>,
    checker: Option<TextureHandle>,
    pub size: [u32; 2],
    pub grid: bool,
    pub show_checker: bool,
    pub hover: Option<(u32, u32)>,
    /// Показать этот прямоугольник картинки (x, y, w, h) при следующей отрисовке.
    focus_pending: Option<[f32; 4]>,
}

impl Default for ImageCanvas {
    fn default() -> Self {
        ImageCanvas { zoom: 1.0, pan: Vec2::ZERO, fit_pending: true, texture: None, checker: None, size: [0, 0], grid: true, show_checker: true, hover: None, focus_pending: None }
    }
}

/// Отображение координат картинки на экран.
pub struct CanvasXf {
    pub origin: Pos2,
    pub scale: f32,
}

impl CanvasXf {
    pub fn to_screen(&self, x: f32, y: f32) -> Pos2 {
        Pos2::new(self.origin.x + x * self.scale, self.origin.y + y * self.scale)
    }
}

impl ImageCanvas {
    pub fn set_image(&mut self, ctx: &egui::Context, name: &str, img: &RgbaImage, keep_view: bool) {
        let max = ctx.input(|i| i.max_texture_side) as u32;
        let mut shown = std::borrow::Cow::Borrowed(img);
        while shown.width > max || shown.height > max {
            shown = std::borrow::Cow::Owned(shown.half());
        }
        let ci = egui::ColorImage::from_rgba_unmultiplied([shown.width as usize, shown.height as usize], &shown.pixels);
        let opts = TextureOptions {
            magnification: egui::TextureFilter::Nearest,
            minification: egui::TextureFilter::Linear,
            wrap_mode: egui::TextureWrapMode::ClampToEdge,
            mipmap_mode: Some(egui::TextureFilter::Linear),
        };
        self.texture = Some(ctx.load_texture(name, ci, opts));
        let new_size = [img.width, img.height];
        if !keep_view || new_size != self.size {
            self.fit_pending = true;
        }
        self.size = new_size;
    }

    pub fn fit(&mut self) {
        self.fit_pending = true;
    }

    /// Приблизить к прямоугольнику картинки (в пикселях), с полями вокруг.
    pub fn focus(&mut self, r: [f32; 4]) {
        self.focus_pending = Some(r);
    }

    pub fn one_to_one(&mut self, ui: &egui::Ui) {
        let ppp = ui.ctx().pixels_per_point();
        let view = ui.available_rect_before_wrap();
        self.zoom = 1.0;
        let sz = Vec2::new(self.size[0] as f32, self.size[1] as f32) / ppp;
        self.pan = (view.size() - sz) / 2.0;
    }

    fn checker_tex(&mut self, ctx: &egui::Context) -> egui::TextureId {
        let t = self.checker.get_or_insert_with(|| {
            let (a, b) = ([60u8, 60, 60, 255], [90u8, 90, 90, 255]);
            let px = [a, b, b, a].concat();
            let ci = egui::ColorImage::from_rgba_unmultiplied([2, 2], &px);
            ctx.load_texture(
                "checker",
                ci,
                TextureOptions { magnification: egui::TextureFilter::Nearest, minification: egui::TextureFilter::Nearest, wrap_mode: egui::TextureWrapMode::Repeat, mipmap_mode: None },
            )
        });
        t.id()
    }

    /// Нарисовать; `overlay` получает отображение координат картинки на экран.
    pub fn ui(&mut self, ui: &mut egui::Ui, overlay: impl FnOnce(&egui::Painter, &CanvasXf, &egui::Response)) -> egui::Response {
        let (rect, resp) = ui.allocate_exact_size(ui.available_size(), Sense::click_and_drag());
        let painter = ui.painter_at(rect);
        painter.rect_filled(rect, 0.0, Color32::from_gray(24));
        let ppp = ui.ctx().pixels_per_point();
        let img_pts = Vec2::new(self.size[0] as f32, self.size[1] as f32) / ppp;
        if self.size[0] == 0 || self.size[1] == 0 {
            return resp;
        }
        if self.fit_pending && rect.width() > 10.0 {
            let z = ((rect.width() - 20.0) / img_pts.x).min((rect.height() - 20.0) / img_pts.y);
            self.zoom = z.clamp(0.01, 32.0);
            self.pan = (rect.size() - img_pts * self.zoom) / 2.0;
            self.fit_pending = false;
        }
        if let (Some([x, y, w, h]), true) = (self.focus_pending, rect.width() > 10.0) {
            let sz = Vec2::new(w.max(1.0), h.max(1.0)) / ppp;
            let z = ((rect.width() * 0.35) / sz.x).min((rect.height() * 0.35) / sz.y);
            self.zoom = z.clamp(0.01, 32.0);
            let center = Vec2::new(x + w / 2.0, y + h / 2.0) / ppp * self.zoom;
            self.pan = rect.size() / 2.0 - center;
            self.focus_pending = None;
        }
        // Масштаб колесом к курсору.
        if resp.hovered() {
            let (scroll, zoom_delta) = ui.input(|i| (i.smooth_scroll_delta().y, i.zoom_delta()));
            let mut factor = zoom_delta;
            if scroll.abs() > 0.0 {
                factor *= (scroll / 120.0 * 0.6).exp2().clamp(0.25, 4.0);
            }
            if (factor - 1.0).abs() > 1e-4 {
                if let Some(m) = resp.hover_pos() {
                    let new_zoom = (self.zoom * factor).clamp(0.01, 32.0);
                    let local = m - rect.min;
                    self.pan = local - (local - self.pan) * (new_zoom / self.zoom);
                    self.zoom = new_zoom;
                }
            }
        }
        if resp.dragged_by(egui::PointerButton::Primary) || resp.dragged_by(egui::PointerButton::Middle) || resp.dragged_by(egui::PointerButton::Secondary) {
            self.pan += resp.drag_delta();
        }
        if resp.double_clicked() {
            self.fit_pending = true;
        }
        let scale = self.zoom / ppp;
        let origin = rect.min + self.pan;
        let img_rect = Rect::from_min_size(origin, img_pts * self.zoom);
        if self.show_checker {
            let id = self.checker_tex(ui.ctx());
            let cells = img_rect.size() / 16.0;
            painter.image(id, img_rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(cells.x / 2.0, cells.y / 2.0)), Color32::WHITE);
        }
        if let Some(t) = &self.texture {
            painter.image(t.id(), img_rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
        }
        painter.rect_stroke(img_rect, 0.0, Stroke::new(1.0, Color32::from_gray(70)), egui::StrokeKind::Outside);
        // Сетка пикселей при большом увеличении.
        let px_screen = scale;
        if self.grid && px_screen >= 8.0 {
            let vis = img_rect.intersect(rect);
            let x0 = ((vis.left() - origin.x) / px_screen).floor().max(0.0) as i64;
            let x1 = ((vis.right() - origin.x) / px_screen).ceil().min(self.size[0] as f32) as i64;
            let y0 = ((vis.top() - origin.y) / px_screen).floor().max(0.0) as i64;
            let y1 = ((vis.bottom() - origin.y) / px_screen).ceil().min(self.size[1] as f32) as i64;
            let stroke = Stroke::new(1.0, Color32::from_black_alpha(90));
            for x in x0..=x1 {
                let sx = origin.x + x as f32 * px_screen;
                painter.line_segment([Pos2::new(sx, vis.top()), Pos2::new(sx, vis.bottom())], stroke);
            }
            for y in y0..=y1 {
                let sy = origin.y + y as f32 * px_screen;
                painter.line_segment([Pos2::new(vis.left(), sy), Pos2::new(vis.right(), sy)], stroke);
            }
        }
        self.hover = None;
        if let Some(m) = resp.hover_pos() {
            let x = ((m.x - origin.x) / px_screen).floor();
            let y = ((m.y - origin.y) / px_screen).floor();
            if x >= 0.0 && y >= 0.0 && (x as u32) < self.size[0] && (y as u32) < self.size[1] {
                self.hover = Some((x as u32, y as u32));
                if px_screen >= 8.0 {
                    let r = Rect::from_min_size(Pos2::new(origin.x + x * px_screen, origin.y + y * px_screen), Vec2::splat(px_screen));
                    painter.rect_stroke(r, 0.0, Stroke::new(1.5, Color32::YELLOW), egui::StrokeKind::Inside);
                }
            }
        }
        let xf = CanvasXf { origin, scale };
        overlay(&painter, &xf, &resp);
        resp
    }
}

struct Source {
    info: Option<TextureInfo>,
    data: Arc<Vec<u8>>,
    fields: Vec<(String, String)>,
    full: RgbaImage,
    title: String,
}

pub struct ImageView {
    load: Option<Job<Source>>,
    src: Option<Source>,
    error: Option<String>,
    decode: Option<Job<RgbaImage>>,
    face: u32,
    mip: u32,
    channel: Channel,
    shown: Option<(u32, u32, Channel)>,
    pub canvas: ImageCanvas,
}

fn load_source(doc_title: String, data: Arc<Vec<u8>>, kind: Kind, ext: String, linked: Option<(String, Arc<Vec<u8>>)>) -> Result<Source, String> {
    let mut fields = Vec::new();
    let (data, title, kind, ext) = match linked {
        Some((name, d)) => {
            fields.push(("Картинка по ссылке".into(), name.clone()));
            let k = blitz_formats::dump::detect(&name, &d);
            let e = vfs::ext_of(&name);
            (d, name, k, e)
        }
        None => (data, doc_title, kind, ext),
    };
    match kind {
        Kind::Texture => {
            let info = texture::parse(&data).map_err(|e| e.to_string())?;
            let s = info.surfaces.first().ok_or("в текстуре нет поверхностей")?;
            let full = picture::decode_surface(&data, &info, s).map_err(|e| e.to_string())?;
            fields.extend(info.fields.iter().cloned());
            for w in &info.warnings {
                fields.push(("⚠".into(), w.clone()));
            }
            Ok(Source { info: Some(info), data, fields, full, title })
        }
        Kind::Image => {
            let (full, meta) = picture::decode_image(&data, &ext).map_err(|e| e.to_string())?;
            fields.extend(meta.fields);
            Ok(Source { info: None, data, fields, full, title })
        }
        Kind::Heightmap => {
            let h = picture::parse_heightmap(&data).map_err(|e| e.to_string())?;
            let mn = h.heights.iter().min().copied().unwrap_or(0);
            let mx = h.heights.iter().max().copied().unwrap_or(0);
            fields.push(("Карта высот".into(), format!("{0} × {0}, тайл {1}", h.size, h.tile)));
            fields.push(("Высоты".into(), format!("{mn} … {mx} (показаны с растяжкой)")));
            Ok(Source { info: None, data, fields, full: h.to_image(), title })
        }
        other => Err(format!("тип «{}» не картинка", other.label())),
    }
}

/// Для описателя .tex — найти картинку рядом.
fn linked_image(doc: &Document, shared: &Shared) -> Option<(String, Arc<Vec<u8>>)> {
    if doc.ext != "tex" {
        return None;
    }
    let stem = doc.file_name();
    if let (Some(vfs), Some(dir)) = (&shared.vfs, &doc.logical_dir) {
        let i = vfs.resolve_texture(dir, &stem)?;
        let l = vfs::load(&vfs.entries[i].sources[0].path).ok()?;
        return Some((vfs.entries[i].logical.clone(), Arc::new(l.data)));
    }
    let dir = doc.disk_path.parent()?;
    let p = vfs::resolve_on_disk(dir, &stem, true)?;
    let l = vfs::load(&p).ok()?;
    Some((p.display().to_string(), Arc::new(l.data)))
}

fn channel_image(img: &RgbaImage, ch: Channel) -> RgbaImage {
    let mut out = img.clone();
    if ch == Channel::Rgba {
        return out;
    }
    for px in out.pixels.chunks_exact_mut(4) {
        let v = match ch {
            Channel::Rgb => {
                px[3] = 255;
                continue;
            }
            Channel::R => px[0],
            Channel::G => px[1],
            Channel::B => px[2],
            Channel::A => px[3],
            Channel::Rgba => unreachable!(),
        };
        px.copy_from_slice(&[v, v, v, 255]);
    }
    out
}

pub fn show(doc: &mut Document, ui: &mut egui::Ui, shared: &mut Shared) {
    let ctx = ui.ctx().clone();
    if doc.image.is_none() {
        let linked = linked_image(doc, shared);
        if doc.ext == "tex" && linked.is_none() {
            doc.image = Some(ImageView::failed("не найдена картинка для этого .tex".into()));
        } else {
            let (title, data, kind, ext) = (doc.title.clone(), doc.data.clone(), doc.kind, doc.ext.clone());
            let job = Job::spawn("Декодирование картинки", &ctx, move || load_source(title, data, kind, ext, linked));
            doc.image = Some(ImageView::loading(job));
        }
    }
    let name = doc.file_name();
    let view = doc.image.as_mut().unwrap();
    view.ui(ui, shared, &name);
}

impl ImageView {
    fn loading(job: Job<Source>) -> ImageView {
        ImageView { load: Some(job), src: None, error: None, decode: None, face: 0, mip: 0, channel: Channel::Rgba, shown: None, canvas: ImageCanvas::default() }
    }

    fn failed(e: String) -> ImageView {
        let mut v = ImageView::loading_none();
        v.error = Some(e);
        v
    }

    fn loading_none() -> ImageView {
        ImageView { load: None, src: None, error: None, decode: None, face: 0, mip: 0, channel: Channel::Rgba, shown: None, canvas: ImageCanvas::default() }
    }

    /// Текущее изображение с учётом канала (для экспорта).
    fn current_image(&self) -> Option<RgbaImage> {
        let src = self.src.as_ref()?;
        Some(channel_image(&src.full, self.channel))
    }

    fn ui(&mut self, ui: &mut egui::Ui, shared: &mut Shared, file_name: &str) {
        let ctx = ui.ctx().clone();
        if let Some(j) = &mut self.load {
            match j.poll() {
                Some(Ok(s)) => {
                    self.src = Some(s);
                    self.load = None;
                }
                Some(Err(e)) => {
                    self.error = Some(e);
                    self.load = None;
                }
                None => {}
            }
        }
        if let Some(j) = &mut self.decode {
            match j.poll() {
                Some(Ok(img)) => {
                    if let Some(s) = &mut self.src {
                        s.full = img;
                    }
                    self.decode = None;
                    self.shown = None;
                }
                Some(Err(e)) => {
                    self.error = Some(e);
                    self.decode = None;
                }
                None => {}
            }
        }
        if let Some(e) = &self.error {
            ui.colored_label(Color32::from_rgb(240, 120, 100), format!("Не удалось показать картинку: {e}"));
            ui.label("Содержимое доступно на вкладке Hex.");
            return;
        }
        let Some(src) = &self.src else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Декодирование…");
            });
            return;
        };
        // Панель инструментов.
        let mut want_fit = false;
        let mut want_1to1 = false;
        let mut sel_changed = false;
        let mut export = false;
        ui.horizontal_wrapped(|ui| {
            if ui.button("Вписать").clicked() {
                want_fit = true;
            }
            if ui.button("1:1").clicked() {
                want_1to1 = true;
            }
            ui.label(format!("{:.0} %", self.canvas.zoom * 100.0));
            ui.separator();
            for c in Channel::LIST {
                if ui.selectable_label(self.channel == c, c.label()).clicked() {
                    self.channel = c;
                }
            }
            ui.separator();
            ui.checkbox(&mut self.canvas.grid, "Сетка");
            ui.checkbox(&mut self.canvas.show_checker, "Шахматка");
            if let Some(info) = &src.info {
                ui.separator();
                if info.faces > 1 {
                    let names = ["+X", "−X", "+Y", "−Y", "+Z", "−Z"];
                    egui::ComboBox::from_id_salt("face").selected_text(format!("Грань {}", names.get(self.face as usize).unwrap_or(&"?"))).show_ui(ui, |ui| {
                        for f in 0..info.faces {
                            if ui.selectable_value(&mut self.face, f, format!("Грань {}", names.get(f as usize).unwrap_or(&"?"))).changed() {
                                sel_changed = true;
                            }
                        }
                    });
                }
                if info.mips > 1 {
                    let (w, h) = ((info.width >> self.mip).max(1), (info.height >> self.mip).max(1));
                    egui::ComboBox::from_id_salt("mip").selected_text(format!("Мип {} ({w}×{h})", self.mip)).show_ui(ui, |ui| {
                        for m in 0..info.mips {
                            let (w, h) = ((info.width >> m).max(1), (info.height >> m).max(1));
                            if ui.selectable_value(&mut self.mip, m, format!("Мип {m} ({w}×{h})")).changed() {
                                sel_changed = true;
                            }
                        }
                    });
                }
            }
            ui.separator();
            if ui.button("Экспорт PNG…").clicked() {
                export = true;
            }
            if self.decode.is_some() {
                ui.spinner();
            }
        });
        if sel_changed {
            if let Some(info) = &src.info {
                if let Some(s) = info.surfaces.iter().find(|s| s.face == self.face && s.mip == self.mip).cloned() {
                    let (data, info) = (src.data.clone(), info.clone());
                    self.decode = Some(Job::spawn("Декодирование", &ctx, move || picture::decode_surface(&data, &info, &s).map_err(|e| e.to_string())));
                }
            }
        }
        let key = (self.face, self.mip, self.channel);
        if self.shown != Some(key) && self.decode.is_none() {
            let img = channel_image(&src.full, self.channel);
            let keep = self.shown.is_some_and(|s| s.0 == key.0 && s.1 == key.1);
            self.canvas.set_image(&ctx, &src.title, &img, keep);
            self.shown = Some(key);
        }
        if export {
            if let Some(img) = self.current_image() {
                let stem = file_name.rsplit_once('.').map(|x| x.0).unwrap_or(file_name);
                let suffix = match (self.mip, self.face, self.channel) {
                    (0, 0, Channel::Rgba) => String::new(),
                    (m, f, c) => format!("_mip{m}_face{f}_{}", c.label()),
                };
                if let Some(p) = shared.save_dialog("Экспорт в PNG", &format!("{stem}{suffix}.png"), ("PNG", &["png"])) {
                    match img.to_png() {
                        Ok(png) => {
                            if shared.write_file(&p, &png) {
                                shared.info(format!("Сохранено: {}", p.display()));
                            }
                        }
                        Err(e) => shared.error(e),
                    }
                }
            }
        }
        if want_fit {
            self.canvas.fit();
        }
        if want_1to1 {
            self.canvas.one_to_one(ui);
        }
        // Нижняя строка: пиксель под курсором и поля.
        let bottom_h = 22.0;
        let avail = ui.available_size();
        let full = self.src.as_ref().map(|s| (s.full.width, s.full.height)).unwrap_or((0, 0));
        ui.allocate_ui(Vec2::new(avail.x, (avail.y - bottom_h).max(50.0)), |ui| {
            self.canvas.ui(ui, |_, _, _| {});
        });
        let src = self.src.as_ref().unwrap();
        ui.horizontal(|ui| {
            ui.label(egui::RichText::new(format!("{} × {}", full.0, full.1)).weak());
            if let Some((x, y)) = self.canvas.hover {
                let p = src.full.pixel(x, y);
                let (sw, rect) = (14.0, ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover()).0);
                ui.painter().rect_filled(rect, 2.0, Color32::from_rgba_unmultiplied(p[0], p[1], p[2], 255));
                let _ = sw;
                ui.label(egui::RichText::new(format!("x {x}, y {y}   R {} G {} B {} A {}   #{:02X}{:02X}{:02X}{:02X}", p[0], p[1], p[2], p[3], p[0], p[1], p[2], p[3])).monospace());
            }
            let fields: Vec<String> = src.fields.iter().filter(|(k, _)| matches!(k.as_str(), "Формат" | "Контейнер" | "Картинка по ссылке" | "Карта высот" | "Высоты")).map(|(k, v)| format!("{k}: {v}")).collect();
            if !fields.is_empty() {
                ui.separator();
                ui.label(egui::RichText::new(fields.join("  ·  ")).weak());
            }
        });
    }
}
