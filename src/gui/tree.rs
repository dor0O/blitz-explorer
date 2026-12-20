//! Обозреватель: единое дерево Data + packs, поиск по имени и фильтр по типу.

use std::collections::HashSet;
use std::sync::Arc;

use blitz_formats::vfs::{ext_of, Vfs};
use eframe::egui::{self, Color32, Pos2, Rect, Sense, Stroke, Vec2};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TypeFilter {
    All,
    Models,
    Images,
    Text,
    Archives,
    Sound,
    Other,
}

impl TypeFilter {
    pub const LIST: [TypeFilter; 7] = [
        TypeFilter::All,
        TypeFilter::Models,
        TypeFilter::Images,
        TypeFilter::Text,
        TypeFilter::Archives,
        TypeFilter::Sound,
        TypeFilter::Other,
    ];

    pub fn label(self) -> &'static str {
        match self {
            TypeFilter::All => "Все типы",
            TypeFilter::Models => "Модели (.sc2, .scg)",
            TypeFilter::Images => "Картинки и текстуры",
            TypeFilter::Text => "Текст (yaml, xml, json…)",
            TypeFilter::Archives => "KeyedArchive (.ka, .lka)",
            TypeFilter::Sound => "Звук (.bnk, .pck, .wem)",
            TypeFilter::Other => "Прочее",
        }
    }

    pub fn of_ext(ext: &str) -> TypeFilter {
        match ext {
            "sc2" | "scg" => TypeFilter::Models,
            "dds" | "pvr" | "webp" | "png" | "jpg" | "jpeg" | "tga" | "bmp" | "tex" | "heightmap" => TypeFilter::Images,
            "yaml" | "yml" | "xml" | "json" | "txt" | "csv" | "tab" | "material" | "actions" | "animation" | "sl" | "slh" | "model" | "ini" | "cfg" | "lua" | "atlas" => TypeFilter::Text,
            "ka" | "lka" => TypeFilter::Archives,
            "bnk" | "pck" | "wem" => TypeFilter::Sound,
            _ => TypeFilter::Other,
        }
    }
}

/// Цвет и короткая подпись типа файла.
pub fn type_badge(ext: &str) -> (Color32, String) {
    let c = match TypeFilter::of_ext(ext) {
        TypeFilter::Models => Color32::from_rgb(86, 156, 214),
        TypeFilter::Images => Color32::from_rgb(78, 175, 120),
        TypeFilter::Text => Color32::from_rgb(200, 170, 90),
        TypeFilter::Archives => Color32::from_rgb(180, 120, 200),
        TypeFilter::Sound => Color32::from_rgb(220, 110, 110),
        _ => Color32::from_gray(130),
    };
    let mut l = ext.to_uppercase();
    l.truncate(4);
    if l.is_empty() {
        l = "?".into();
    }
    (c, l)
}

pub const OVERRIDE_COLOR: Color32 = Color32::from_rgb(240, 160, 60);
pub const PACKS_ONLY_COLOR: Color32 = Color32::from_rgb(110, 200, 110);

#[derive(Clone, Copy)]
enum Row {
    Dir { idx: usize, depth: u16 },
    File { idx: usize, depth: u16 },
}

pub enum TreeAction {
    Open(usize),
    SaveUnpacked(usize),
    UnpackDir(usize),
    Reveal(usize),
    CopyText(String),
}

pub struct TreeState {
    pub vfs: Option<Arc<Vfs>>,
    pub search: String,
    pub filter: TypeFilter,
    pub packs_only: bool,
    expanded: HashSet<usize>,
    rows: Vec<Row>,
    rows_dirty: bool,
    results: Vec<usize>,
    results_key: Option<(String, TypeFilter, bool)>,
    lower: Vec<String>,
    cats: Vec<TypeFilter>,
    pub selected_file: Option<usize>,
    pub selected_dir: Option<usize>,
    scroll_to_selected: bool,
    scroll_frames: u8,
}

impl Default for TreeState {
    fn default() -> Self {
        TreeState {
            vfs: None,
            search: String::new(),
            filter: TypeFilter::All,
            packs_only: false,
            expanded: HashSet::new(),
            rows: Vec::new(),
            rows_dirty: true,
            results: Vec::new(),
            results_key: None,
            lower: Vec::new(),
            cats: Vec::new(),
            selected_file: None,
            selected_dir: None,
            scroll_to_selected: false,
            scroll_frames: 0,
        }
    }
}

impl TreeState {
    pub fn set_vfs(&mut self, vfs: Arc<Vfs>) {
        self.lower = vfs.entries.iter().map(|e| e.logical.to_lowercase()).collect();
        self.cats = vfs.entries.iter().map(|e| TypeFilter::of_ext(&ext_of(&e.logical))).collect();
        self.vfs = Some(vfs);
        self.expanded.clear();
        self.rows_dirty = true;
        self.results_key = None;
        self.selected_file = None;
        self.selected_dir = None;
    }

    /// Выделить файл и раскрыть папки до него.
    pub fn reveal(&mut self, idx: usize) {
        let Some(vfs) = &self.vfs else { return };
        let mut d = Some(vfs.entries[idx].dir);
        while let Some(di) = d {
            self.expanded.insert(di);
            d = vfs.dirs[di].parent;
        }
        self.selected_file = Some(idx);
        self.rows_dirty = true;
        self.scroll_to_selected = true;
        self.scroll_frames = 3;
    }

    fn flat_mode(&self) -> bool {
        !self.search.trim().is_empty() || self.filter != TypeFilter::All || self.packs_only
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        let Some(vfs) = self.vfs.clone() else { return };
        fn walk(vfs: &Vfs, d: usize, depth: u16, expanded: &HashSet<usize>, rows: &mut Vec<Row>) {
            let dir = &vfs.dirs[d];
            for &c in &dir.dirs {
                rows.push(Row::Dir { idx: c, depth });
                if expanded.contains(&c) {
                    walk(vfs, c, depth + 1, expanded, rows);
                }
            }
            for &f in &dir.files {
                rows.push(Row::File { idx: f, depth });
            }
        }
        walk(&vfs, 0, 0, &self.expanded, &mut self.rows);
        self.rows_dirty = false;
    }

    fn rebuild_results(&mut self) {
        let key = (self.search.trim().to_lowercase(), self.filter, self.packs_only);
        if self.results_key.as_ref() == Some(&key) {
            return;
        }
        self.results.clear();
        if let Some(vfs) = &self.vfs {
            // Несколько слов — все должны встречаться в пути.
            let words: Vec<&str> = key.0.split_whitespace().collect();
            for i in 0..self.lower.len() {
                if key.1 != TypeFilter::All && self.cats[i] != key.1 {
                    continue;
                }
                if key.2 && !(vfs.is_overridden(i) || vfs.is_only_packs(i)) {
                    continue;
                }
                if words.iter().all(|w| self.lower[i].contains(w)) {
                    self.results.push(i);
                }
            }
        }
        self.results_key = Some(key);
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) -> Vec<TreeAction> {
        let mut actions = Vec::new();
        ui.add_space(4.0);
        let w = ui.available_width();
        ui.allocate_ui_with_layout(Vec2::new(w, 24.0), egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("✖").on_hover_text("Очистить поиск").clicked() {
                self.search.clear();
            }
            let r = ui.add(egui::TextEdit::singleline(&mut self.search).hint_text("Поиск по имени или пути…").desired_width(ui.available_width()));
            if r.changed() {
                self.results_key = None;
            }
        });
        ui.horizontal(|ui| {
            egui::ComboBox::from_id_salt("type_filter").width(170.0).selected_text(self.filter.label()).show_ui(ui, |ui| {
                for f in TypeFilter::LIST {
                    ui.selectable_value(&mut self.filter, f, f.label());
                }
            });
            ui.checkbox(&mut self.packs_only, "из packs").on_hover_text("Показать только файлы из packs: перекрывающие Data и новые");
        });
        let Some(vfs) = self.vfs.clone() else {
            ui.add_space(8.0);
            ui.label("Папки игры не загружены.");
            return actions;
        };
        ui.separator();
        let row_h = 18.0;
        let flat = self.flat_mode();
        if flat {
            self.rebuild_results();
            ui.label(egui::RichText::new(format!("Найдено: {}", self.results.len())).weak());
        } else if self.rows_dirty {
            self.rebuild_rows();
        }
        let total = if flat { self.results.len() } else { self.rows.len() };
        let mut scroll = egui::ScrollArea::both().id_salt("tree_scroll").auto_shrink([false, false]);
        if self.scroll_to_selected && !flat {
            if let Some(sel) = self.selected_file {
                if let Some(pos) = self.rows.iter().position(|r| matches!(r, Row::File { idx, .. } if *idx == sel)) {
                    let spacing = ui.spacing().item_spacing.y;
                    scroll = scroll.vertical_scroll_offset((pos as f32 * (row_h + spacing) - 120.0).max(0.0));
                }
            }
            // Высота списка обновится только в следующем кадре — повторить прокрутку.
            self.scroll_frames = self.scroll_frames.saturating_sub(1);
            if self.scroll_frames == 0 {
                self.scroll_to_selected = false;
            }
            ui.ctx().request_repaint();
        }
        let mut toggle: Option<usize> = None;
        scroll.show_rows(ui, row_h, total, |ui, range| {
            let width = ui.available_width().max(260.0);
            for i in range {
                let (row, label_full) = if flat {
                    let idx = self.results[i];
                    (Row::File { idx, depth: 0 }, true)
                } else {
                    (self.rows[i], false)
                };
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(width, row_h), Sense::click());
                let painter = ui.painter_at(rect);
                let selected = match row {
                    Row::Dir { idx, .. } => self.selected_dir == Some(idx) && self.selected_file.is_none(),
                    Row::File { idx, .. } => self.selected_file == Some(idx),
                };
                if selected {
                    painter.rect_filled(rect, 2.0, ui.visuals().selection.bg_fill);
                } else if resp.hovered() {
                    painter.rect_filled(rect, 2.0, ui.visuals().widgets.hovered.weak_bg_fill);
                }
                let text_color = ui.visuals().text_color();
                let font = egui::FontId::proportional(13.0);
                match row {
                    Row::Dir { idx, depth } => {
                        let d = &vfs.dirs[idx];
                        let x = rect.left() + 4.0 + depth as f32 * 14.0;
                        let c = Pos2::new(x + 5.0, rect.center().y);
                        let open = self.expanded.contains(&idx);
                        let tri = if open {
                            vec![c + Vec2::new(-4.0, -2.5), c + Vec2::new(4.0, -2.5), c + Vec2::new(0.0, 3.5)]
                        } else {
                            vec![c + Vec2::new(-2.5, -4.0), c + Vec2::new(3.5, 0.0), c + Vec2::new(-2.5, 4.0)]
                        };
                        painter.add(egui::Shape::convex_polygon(tri, Color32::from_gray(170), Stroke::NONE));
                        // значок папки
                        let fr = Rect::from_min_size(Pos2::new(x + 13.0, rect.center().y - 5.0), Vec2::new(14.0, 10.0));
                        painter.rect_filled(fr, 2.0, Color32::from_rgb(196, 160, 82));
                        painter.text(Pos2::new(x + 32.0, rect.center().y), egui::Align2::LEFT_CENTER, &d.name, font.clone(), text_color);
                        let w = painter.layout_no_wrap(d.name.clone(), font.clone(), text_color).size().x;
                        painter.text(Pos2::new(x + 38.0 + w, rect.center().y), egui::Align2::LEFT_CENTER, format!("{}", d.total_files), egui::FontId::proportional(11.0), Color32::from_gray(120));
                        if resp.clicked() {
                            toggle = Some(idx);
                            self.selected_dir = Some(idx);
                            self.selected_file = None;
                        }
                        resp.context_menu(|ui| {
                            if ui.button("Распаковать папку целиком…").clicked() {
                                actions.push(TreeAction::UnpackDir(idx));
                                ui.close();
                            }
                            if ui.button("Копировать путь").clicked() {
                                actions.push(TreeAction::CopyText(d.path.clone()));
                                ui.close();
                            }
                        });
                    }
                    Row::File { idx, depth } => {
                        let e = &vfs.entries[idx];
                        let x = rect.left() + 4.0 + depth as f32 * 14.0 + if label_full { 0.0 } else { 13.0 };
                        let ext = ext_of(&e.logical);
                        let (bc, bl) = type_badge(&ext);
                        let br = Rect::from_min_size(Pos2::new(x, rect.center().y - 6.5), Vec2::new(30.0, 13.0));
                        painter.rect_filled(br, 3.0, bc.gamma_multiply(0.35));
                        painter.text(br.center(), egui::Align2::CENTER_CENTER, bl, egui::FontId::monospace(9.0), bc);
                        let overridden = vfs.is_overridden(idx);
                        let only_packs = !overridden && vfs.is_only_packs(idx);
                        let color = if overridden {
                            OVERRIDE_COLOR
                        } else if only_packs {
                            PACKS_ONLY_COLOR
                        } else {
                            text_color
                        };
                        let name = blitz_formats::vfs::file_name(&e.logical);
                        let tx = x + 36.0;
                        painter.text(Pos2::new(tx, rect.center().y), egui::Align2::LEFT_CENTER, name, font.clone(), color);
                        let nw = painter.layout_no_wrap(name.to_string(), font.clone(), color).size().x;
                        let mut after = tx + nw + 8.0;
                        if overridden || only_packs {
                            let tag = if overridden { "packs" } else { "+packs" };
                            painter.text(Pos2::new(after, rect.center().y), egui::Align2::LEFT_CENTER, tag, egui::FontId::proportional(10.0), color.gamma_multiply(0.8));
                            after += 40.0;
                        }
                        if label_full {
                            let dir = blitz_formats::vfs::parent_dir(&e.logical);
                            painter.text(Pos2::new(after, rect.center().y), egui::Align2::LEFT_CENTER, dir, egui::FontId::proportional(11.0), Color32::from_gray(115));
                        }
                        if resp.clicked() || resp.double_clicked() {
                            self.selected_file = Some(idx);
                            actions.push(TreeAction::Open(idx));
                        }
                        let resp = resp.on_hover_ui(|ui| {
                            ui.label(&e.logical);
                            for (k, s) in e.sources.iter().enumerate() {
                                let mark = if k == 0 { "используется" } else { "перекрыт" };
                                ui.label(egui::RichText::new(format!("{}: {} ({})", vfs.root_kind(s).label(), s.path.display(), mark)).weak());
                            }
                            if overridden {
                                ui.colored_label(OVERRIDE_COLOR, "Файл из packs перекрывает файл из Data");
                            } else if only_packs {
                                ui.colored_label(PACKS_ONLY_COLOR, "Файл есть только в packs");
                            }
                        });
                        resp.context_menu(|ui| {
                            if ui.button("Открыть").clicked() {
                                actions.push(TreeAction::Open(idx));
                                ui.close();
                            }
                            if ui.button("Сохранить распакованным…").clicked() {
                                actions.push(TreeAction::SaveUnpacked(idx));
                                ui.close();
                            }
                            if ui.button("Показать в Проводнике").clicked() {
                                actions.push(TreeAction::Reveal(idx));
                                ui.close();
                            }
                            if ui.button("Копировать путь").clicked() {
                                actions.push(TreeAction::CopyText(e.logical.clone()));
                                ui.close();
                            }
                        });
                    }
                }
            }
        });
        if let Some(t) = toggle {
            if !self.expanded.remove(&t) {
                self.expanded.insert(t);
            }
            self.rows_dirty = true;
        }
        actions
    }
}
