//! Вкладка «Звук»: список звуков из .bnk / .pck / .wem с исходными именами,
//! прослушивание, форма волны и экспорт. Разбор и экспорт — в crate::sounds.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use blitz_formats::dump::Kind;
use eframe::egui::{self, Color32, FontId, RichText, Sense, Vec2};

use super::doc::{Document, Loc};
use super::Shared;
use crate::jobs::Job;
use crate::sound_out;
use crate::sounds::{self, human_time, Decoded, Fmt, Listing, Row};

pub struct AudioView {
    load: Option<Job<Listing>>,
    listing: Option<Arc<Listing>>,
    error: Option<String>,
    filter: String,
    rows_filter: Option<String>,
    /// Строки после фильтра (номера в listing.rows).
    rows: Vec<usize>,
    selected: Option<usize>,
    decode: Option<(usize, bool, Job<Decoded>)>,
    decoded: Option<(usize, Result<Arc<Decoded>, String>)>,
    playing: Option<(usize, Instant, f64)>,
    export: Option<Job<String>>,
    format: Fmt,
    autoplay: bool,
    scroll_to_sel: bool,
    /// Служебное: выбрать звук с этим номером после разбора (переменная BLITZ_SELECT, для автоснимков).
    pending_select: Option<u64>,
}

impl AudioView {
    pub fn stop(&mut self) {
        if self.playing.take().is_some() {
            sound_out::stop();
        }
    }
}

impl Drop for AudioView {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Цвет имени звука, который взят целиком из соседнего пакета .pck.
const FULL_COLOR: Color32 = Color32::from_rgb(140, 195, 250);

/// Где искать SoundbanksInfo.json: рядом с файлом на диске и в дереве игры (все копии:
/// сначала действующая из packs, затем из Data). Номера звуков от версии к версии
/// не меняются, поэтому имена из старой копии дополняют новую.
fn find_names_files(doc: &Document, shared: &Shared) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if matches!(doc.loc, Loc::Disk(_)) {
        out = sounds::names_files_near(&doc.disk_path);
    }
    if let Some(vfs) = &shared.vfs {
        let mut best: Option<(usize, usize)> = None;
        let dir = doc.logical_dir.clone().unwrap_or_default().to_lowercase();
        for (i, e) in vfs.entries.iter().enumerate() {
            let l = e.logical.to_lowercase();
            if l.ends_with("soundbanksinfo.json") {
                // Чем больше общая часть пути с файлом, тем лучше.
                let common = l.chars().zip(dir.chars()).take_while(|(a, b)| a == b).count();
                if best.is_none_or(|(_, c)| common > c) {
                    best = Some((i, common));
                }
            }
        }
        if let Some((i, _)) = best {
            sounds::push_unique(&mut out, vfs.entries[i].sources.iter().map(|s| s.path.clone()));
        }
    }
    out
}

/// Соседний пакет для банка: X.bnk → X.pck (в дереве игры — с учётом packs).
fn sibling_pck(doc: &Document, shared: &Shared) -> Option<PathBuf> {
    if doc.kind != Kind::Bnk {
        return None;
    }
    if let (Some(vfs), Loc::Vfs(_)) = (&shared.vfs, &doc.loc) {
        let lower = doc.title.to_lowercase();
        let stem = lower.strip_suffix(".bnk")?;
        let i = vfs.find(&format!("{stem}.pck"))?;
        return Some(vfs.entries[i].sources[0].path.clone());
    }
    sounds::sibling_pck_on_disk(&doc.disk_path)
}

pub fn show(doc: &mut Document, ui: &mut egui::Ui, shared: &mut Shared) {
    if doc.audio.is_none() {
        let names_files = find_names_files(doc, shared);
        let sibling = sibling_pck(doc, shared);
        let (name, data, kind) = (doc.title.clone(), doc.data.clone(), doc.kind);
        let load = Job::spawn("Разбор звука", ui.ctx(), move || {
            let (names, from) = match sounds::load_names(&names_files) {
                Ok(n) => (Some(n), names_files.iter().map(|p| p.display().to_string()).collect()),
                Err(_) => (None, Vec::new()),
            };
            sounds::build_listing(&name, &data, kind, names, from, sibling)
        });
        doc.audio = Some(AudioView {
            load: Some(load),
            listing: None,
            error: None,
            filter: String::new(),
            rows_filter: None,
            rows: Vec::new(),
            selected: None,
            decode: None,
            decoded: None,
            playing: None,
            export: None,
            format: Fmt::Wav,
            autoplay: false,
            scroll_to_sel: false,
            pending_select: std::env::var("BLITZ_SELECT").ok().and_then(|s| s.parse().ok()),
        });
    }
    let data = doc.data.clone();
    let title = doc.title.clone();
    let Some(v) = doc.audio.as_mut() else { return };
    v.ui(ui, shared, &data, &title);
}

impl AudioView {
    fn ui(&mut self, ui: &mut egui::Ui, shared: &mut Shared, data: &Arc<Vec<u8>>, title: &str) {
        if let Some(j) = &mut self.load {
            match j.poll() {
                Some(Ok(l)) => {
                    self.load = None;
                    self.listing = Some(Arc::new(l));
                    self.rows_filter = None;
                }
                Some(Err(e)) => {
                    self.load = None;
                    self.error = Some(e);
                }
                None => {}
            }
        }
        if let Some((i, autoplay, j)) = &mut self.decode {
            if let Some(r) = j.poll() {
                let (i, autoplay) = (*i, *autoplay);
                self.decode = None;
                let r = r.map(Arc::new);
                if let (Ok(d), true) = (&r, autoplay) {
                    self.start_playing(i, d.clone(), shared);
                }
                self.decoded = Some((i, r));
            }
        }
        if let Some(j) = &mut self.export {
            if let Some(r) = j.poll() {
                self.export = None;
                match r {
                    Ok(m) => shared.info(m),
                    Err(e) => shared.error(format!("Экспорт звука: {e}")),
                }
            }
        }
        if let Some(e) = &self.error {
            ui.colored_label(Color32::from_rgb(240, 120, 100), format!("Не удалось разобрать звук: {e}"));
            ui.label("Сырые байты — на вкладке «Hex».");
            return;
        }
        let Some(listing) = self.listing.clone() else {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Разбор файла и имён звуков…");
            });
            return;
        };
        // Фильтр.
        if self.rows_filter.as_deref() != Some(self.filter.as_str()) {
            let f = self.filter.trim().to_lowercase();
            self.rows = (0..listing.rows.len())
                .filter(|&i| {
                    let r = &listing.rows[i];
                    f.is_empty() || r.id.to_string().contains(&f) || r.name.as_ref().is_some_and(|n| n.to_lowercase().contains(&f))
                })
                .collect();
            self.rows_filter = Some(self.filter.clone());
        }
        let n_wem = listing.rows.iter().filter(|r| r.kind == "wem").count();
        ui.label(RichText::new(&listing.summary).strong());
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(format!("Звуков: {n_wem}")).weak());
            match listing.names_from.len() {
                0 => ui.label(RichText::new("· файл имён SoundbanksInfo.json не найден — показаны номера").weak()),
                n => {
                    let more = if n > 1 { format!(" (копий: {n})") } else { String::new() };
                    ui.label(RichText::new(format!("· имена из SoundbanksInfo.json{more}")).weak()).on_hover_text(listing.names_from.join("\n"))
                }
            };
            let unnamed = listing.rows.iter().filter(|r| r.kind == "wem" && r.name.is_none()).count();
            if unnamed > 0 && !listing.names_from.is_empty() {
                ui.label(RichText::new(format!("· без имени: {unnamed}")).weak());
            }
            let full = listing.rows.iter().filter(|r| r.full).count();
            if let (true, Some((pck, _))) = (full > 0, &listing.pck) {
                ui.label(RichText::new(format!("· у {full} звуков в банке только начало — они взяты целиком из {pck}")).color(FULL_COLOR));
            }
            if !listing.warnings.is_empty() {
                ui.label(RichText::new(format!("⚠ предупреждений: {}", listing.warnings.len())).color(Color32::from_rgb(230, 170, 80))).on_hover_ui(|ui| {
                    for w in listing.warnings.iter().take(20) {
                        ui.label(w);
                    }
                });
            }
        });
        // Панель управления.
        let sel_row = self.selected.and_then(|i| listing.rows.get(i)).cloned();
        let mut action_play = false;
        let mut action_stop = false;
        let mut export_sel = false;
        let mut export_all = false;
        ui.horizontal_wrapped(|ui| {
            let can_play = sel_row.as_ref().is_some_and(|r| r.kind == "wem");
            if ui.add_enabled(can_play, egui::Button::new("▶ Слушать")).on_hover_text("Пробел — слушать/остановить, двойной щелчок по строке — слушать").clicked() {
                action_play = true;
            }
            if ui.add_enabled(self.playing.is_some(), egui::Button::new("■ Стоп")).clicked() {
                action_stop = true;
            }
            ui.checkbox(&mut self.autoplay, "Слушать при выборе");
            ui.separator();
            ui.label("Формат");
            egui::ComboBox::from_id_salt("snd_fmt").selected_text(self.format.label()).show_ui(ui, |ui| {
                for f in [Fmt::Wav, Fmt::Ogg, Fmt::Wem] {
                    ui.selectable_value(&mut self.format, f, f.label());
                }
            });
            if ui.add_enabled(sel_row.is_some() && self.export.is_none(), egui::Button::new("Сохранить выбранный…")).clicked() {
                export_sel = true;
            }
            let n = self.rows.len();
            if ui.add_enabled(n > 0 && self.export.is_none(), egui::Button::new(format!("Сохранить все в списке ({n})…"))).clicked() {
                export_all = true;
            }
            if self.export.is_some() {
                ui.spinner();
                ui.label("сохранение…");
            }
        });
        // Пробел и стрелки, когда не печатают в поле (и кнопка уже не обработала пробел).
        let typing = ui.ctx().egui_wants_keyboard_input();
        let (space, up, down) = ui.input(|i| (i.key_pressed(egui::Key::Space), i.key_pressed(egui::Key::ArrowUp), i.key_pressed(egui::Key::ArrowDown)));
        let mut new_sel = None;
        let mut want_scroll = false;
        if let Some(id) = self.pending_select.take() {
            new_sel = listing.rows.iter().position(|r| r.id == id);
            want_scroll = true;
        }
        if !typing && !self.rows.is_empty() {
            let pos = self.selected.and_then(|s| self.rows.iter().position(|&r| r == s));
            if down {
                new_sel = Some(self.rows[pos.map(|p| (p + 1).min(self.rows.len() - 1)).unwrap_or(0)]);
                want_scroll = true;
            }
            if up {
                new_sel = Some(self.rows[pos.map(|p| p.saturating_sub(1)).unwrap_or(0)]);
                want_scroll = true;
            }
            if space && !action_play && !action_stop {
                if self.playing.is_some() {
                    action_stop = true;
                } else if sel_row.as_ref().is_some_and(|r| r.kind == "wem") {
                    action_play = true;
                }
            }
        }
        // Волна выбранного звука.
        self.wave_ui(ui, &sel_row, listing.pck.as_ref().map(|p| p.0.as_str()));
        ui.add_space(4.0);
        let w = ui.available_width();
        ui.allocate_ui_with_layout(Vec2::new(w, 24.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("✖").on_hover_text("Очистить").clicked() {
                self.filter.clear();
            }
            ui.add(egui::TextEdit::singleline(&mut self.filter).hint_text("Поиск по номеру или имени…").desired_width(ui.available_width()));
        });
        // Таблица.
        if let Some((i, double)) = self.table_ui(ui, &listing.rows) {
            new_sel = Some(i);
            if double {
                action_play = true;
            }
        }
        if let Some(i) = new_sel {
            if self.selected != Some(i) {
                self.selected = Some(i);
                self.scroll_to_sel = want_scroll;
                let r = &listing.rows[i];
                if r.kind == "wem" {
                    let autoplay = self.autoplay || action_play;
                    self.start_decode(ui.ctx(), i, r, &listing, data, autoplay);
                    action_play = false;
                } else {
                    self.decode = None;
                    self.decoded = None;
                }
            }
        }
        if action_stop {
            self.stop();
        }
        if action_play {
            if let Some(i) = self.selected {
                match &self.decoded {
                    Some((d, Ok(dec))) if *d == i => {
                        let dec = dec.clone();
                        self.start_playing(i, dec, shared);
                    }
                    Some((d, Err(e))) if *d == i => shared.error(format!("Не удалось декодировать: {e}")),
                    _ => {
                        let r = listing.rows[i].clone();
                        self.start_decode(ui.ctx(), i, &r, &listing, data, true);
                    }
                }
            }
        }
        if export_sel || export_all {
            let rows: Vec<Row> = if export_sel {
                sel_row.into_iter().collect()
            } else {
                self.rows.iter().map(|&i| listing.rows[i].clone()).collect()
            };
            let base = crate::scene3d::bare_name(title);
            if let Some(dir) = shared.pick_folder(&format!("Куда сохранить звуки из {base}")) {
                let (prot, data, fmt, l) = (shared.protected(), data.clone(), self.format, listing.clone());
                self.export = Some(Job::spawn("Экспорт звука", ui.ctx(), move || sounds::export_rows(rows, l, data, dir, fmt, prot)));
            }
        }
        // Звук закончился?
        if let Some((_, t0, dur)) = self.playing {
            if t0.elapsed().as_secs_f64() > dur + 0.3 {
                self.playing = None;
            } else {
                ui.ctx().request_repaint_after(Duration::from_millis(30));
            }
        }
    }

    fn start_decode(&mut self, ctx: &egui::Context, i: usize, r: &Row, listing: &Arc<Listing>, data: &Arc<Vec<u8>>, autoplay: bool) {
        let (listing, data, r) = (listing.clone(), data.clone(), r.clone());
        self.decoded = None;
        self.decode = Some((i, autoplay, Job::spawn("Декодирование звука", ctx, move || sounds::decode(listing.body(&data, &r).ok_or("выход за границы файла")?))));
    }

    fn start_playing(&mut self, i: usize, d: Arc<Decoded>, shared: &mut Shared) {
        match sound_out::play(d.wav.clone()) {
            Ok(()) => self.playing = Some((i, Instant::now(), d.duration)),
            Err(e) => {
                self.playing = None;
                shared.error(e);
            }
        }
    }

    fn wave_ui(&mut self, ui: &mut egui::Ui, sel: &Option<Row>, pck_name: Option<&str>) {
        let sel_i = self.selected.unwrap_or(usize::MAX);
        let dec = match &self.decoded {
            Some((i, r)) if *i == sel_i => Some(r),
            _ => None,
        };
        let weak = Color32::from_gray(140);
        // Строка сведений над волной (переносится, не вылезает за край).
        let (line, color) = match (sel, dec) {
            (None, _) => ("Выберите звук: щелчок — выбрать, двойной щелчок или Пробел — слушать, ↑/↓ — соседний звук".to_string(), weak),
            (Some(r), Some(Ok(d))) => {
                let peak = d.env.iter().fold(0f32, |m, (a, b)| m.max(a.abs()).max(b.abs()));
                let db = if peak > 0.0 { format!("{:.1} дБ", 20.0 * peak.log10()) } else { "тишина".into() };
                let note = match (r.prefetch, r.full) {
                    (true, true) => format!(" · в банке только начало, звук взят целиком из {}", pck_name.unwrap_or("пакета .pck")),
                    (true, false) => " · в банке только начало звука, полной версии рядом нет".to_string(),
                    _ => String::new(),
                };
                (
                    format!("{} · {} · {} кан. · {} Гц · пик {db}{note}", r.name.clone().unwrap_or_else(|| format!("звук {}", r.id)), human_time(d.duration), d.channels, d.rate),
                    Color32::from_gray(210),
                )
            }
            (Some(r), Some(Err(e))) => {
                let hint = if r.prefetch { " В банке хранится только начало звука, а полной версии в соседнем пакете .pck нет." } else { "" };
                (format!("Не удалось декодировать: {e}.{hint}"), Color32::from_rgb(235, 150, 110))
            }
            (Some(r), None) => {
                if self.decode.is_some() {
                    ui.ctx().request_repaint_after(Duration::from_millis(50));
                    ("Декодирование…".to_string(), weak)
                } else if r.kind == "bnk" {
                    ("Вложенный банк: его звуки — строками ниже".to_string(), weak)
                } else {
                    (String::new(), weak)
                }
            }
        };
        ui.add(egui::Label::new(RichText::new(line).color(color)).wrap());
        let h = 72.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), h), Sense::hover());
        let p = ui.painter_at(rect);
        p.rect_filled(rect, 4.0, Color32::from_gray(22));
        let mid = rect.center().y;
        p.line_segment([egui::pos2(rect.left(), mid), egui::pos2(rect.right(), mid)], egui::Stroke::new(1.0, Color32::from_gray(50)));
        let Some(Ok(d)) = dec else { return };
        // Масштаб по пику, чтобы тихие звуки тоже было видно.
        let peak = d.env.iter().fold(0f32, |m, (a, b)| m.max(a.abs()).max(b.abs())).max(0.02);
        let k = h * 0.45 / peak;
        let n = d.env.len().max(1);
        let wave = Color32::from_rgb(110, 170, 235);
        let w = (rect.width() / n as f32).max(1.0);
        for (i, (mn, mx)) in d.env.iter().enumerate() {
            let x = rect.left() + (i as f32 + 0.5) / n as f32 * rect.width();
            let (y0, y1) = (mid - mx * k, mid - mn * k);
            p.line_segment([egui::pos2(x, y0), egui::pos2(x, y1.max(y0 + 1.0))], egui::Stroke::new(w, wave));
        }
        let small = FontId::proportional(11.0);
        p.text(rect.left_bottom() + Vec2::new(4.0, -3.0), egui::Align2::LEFT_BOTTOM, "0:00", small.clone(), weak);
        p.text(rect.right_bottom() + Vec2::new(-4.0, -3.0), egui::Align2::RIGHT_BOTTOM, human_time(d.duration), small.clone(), weak);
        if let Some((pi, t0, dur)) = self.playing {
            if pi == sel_i && dur > 0.0 {
                let t = t0.elapsed().as_secs_f64().min(dur);
                let x = rect.left() + (t / dur) as f32 * rect.width();
                let orange = Color32::from_rgb(255, 190, 70);
                p.line_segment([egui::pos2(x, rect.top()), egui::pos2(x, rect.bottom())], egui::Stroke::new(2.0, orange));
                p.text(egui::pos2(x + 4.0, rect.top() + 3.0), egui::Align2::LEFT_TOP, human_time(t), small, orange);
            }
        }
    }

    /// Таблица звуков; возвращает (номер строки, двойной щелчок).
    fn table_ui(&mut self, ui: &mut egui::Ui, rows: &[Row]) -> Option<(usize, bool)> {
        let row_h = 20.0;
        let cols: [(&str, f32); 7] = [("Номер", 96.0), ("Имя", 0.0), ("Кодек", 104.0), ("Кан.", 40.0), ("Гц", 56.0), ("Длит.", 64.0), ("Размер", 72.0)];
        let fixed: f32 = cols.iter().map(|c| c.1).sum();
        let width = ui.available_width();
        let name_w = (width - fixed - 16.0).max(140.0);
        let xs = {
            let mut x = 0.0;
            let mut v = Vec::new();
            for (_, w) in cols {
                v.push(x);
                x += if w == 0.0 { name_w } else { w };
            }
            v
        };
        // Заголовок.
        let (hr, _) = ui.allocate_exact_size(Vec2::new(width, row_h), Sense::hover());
        for (k, (t, _)) in cols.iter().enumerate() {
            ui.painter().text(egui::pos2(hr.left() + xs[k] + 4.0, hr.center().y), egui::Align2::LEFT_CENTER, *t, FontId::proportional(12.5), Color32::from_gray(150));
        }
        let mut clicked = None;
        let mut sa = egui::ScrollArea::vertical().id_salt("snd_rows").auto_shrink([false, false]);
        if self.scroll_to_sel {
            if let Some(pos) = self.selected.and_then(|s| self.rows.iter().position(|&r| r == s)) {
                let y = pos as f32 * row_h;
                let view_h = ui.available_height();
                sa = sa.vertical_scroll_offset((y - view_h * 0.5).max(0.0));
            }
            self.scroll_to_sel = false;
        }
        let playing = self.playing.map(|p| p.0);
        sa.show_rows(ui, row_h, self.rows.len(), |ui, range| {
            ui.spacing_mut().item_spacing.y = 0.0;
            for &ri in &self.rows[range] {
                let r = &rows[ri];
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, row_h), Sense::click());
                if self.selected == Some(ri) {
                    ui.painter().rect_filled(rect, 2.0, Color32::from_rgb(40, 70, 110));
                } else if resp.hovered() {
                    ui.painter().rect_filled(rect, 2.0, Color32::from_gray(38));
                }
                let col = if r.kind == "bnk" {
                    Color32::from_rgb(200, 170, 110)
                } else if r.full {
                    FULL_COLOR
                } else {
                    Color32::from_gray(215)
                };
                let weak = Color32::from_gray(150);
                let font = FontId::proportional(12.5);
                let cell = |k: usize, text: String, c: Color32| {
                    let cw = if cols[k].1 == 0.0 { name_w } else { cols[k].1 };
                    let clip = egui::Rect::from_min_size(egui::pos2(rect.left() + xs[k], rect.top()), Vec2::new(cw - 6.0, row_h));
                    ui.painter().with_clip_rect(clip).text(egui::pos2(clip.left() + 4.0, rect.center().y), egui::Align2::LEFT_CENTER, text, font.clone(), c);
                };
                let marker = if playing == Some(ri) { "▶ " } else { "" };
                let indent = if r.bank.is_some() { "   " } else { "" };
                cell(0, format!("{marker}{}", r.id), col);
                let mut name = r.name.clone().unwrap_or_default();
                if r.kind == "bnk" && name.is_empty() {
                    name = "(вложенный банк)".into();
                }
                if let Some(l) = &r.language {
                    if !l.eq_ignore_ascii_case("sfx") {
                        name = format!("{name} [{l}]");
                    }
                }
                if r.prefetch && !r.full {
                    name.push_str("  (только начало)");
                }
                cell(1, format!("{indent}{name}"), col);
                cell(2, r.codec.clone(), weak);
                cell(3, if r.channels > 0 { r.channels.to_string() } else { String::new() }, weak);
                cell(4, if r.rate > 0 { r.rate.to_string() } else { String::new() }, weak);
                cell(5, r.duration.map(human_time).unwrap_or_default(), weak);
                cell(6, blitz_formats::util::human_size(r.size as u64), weak);
                let tip = if r.full {
                    Some(format!("{}\nВ банке только начало звука (предзагрузка). Полная версия взята из соседнего пакета .pck по тому же номеру.", r.name.clone().unwrap_or_default()))
                } else if r.prefetch {
                    Some("В банке только начало звука, полной версии в соседнем пакете .pck нет.".to_string())
                } else if r.kind == "wem" && r.name.is_none() {
                    Some("Имени этого звука нет в SoundbanksInfo.json — показан номер.".to_string())
                } else {
                    r.name.clone()
                };
                let resp = match tip {
                    Some(t) => resp.on_hover_text(t.trim_start().to_string()),
                    None => resp,
                };
                if resp.double_clicked() {
                    clicked = Some((ri, true));
                } else if resp.clicked() {
                    clicked = Some((ri, false));
                }
            }
        });
        clicked
    }
}
