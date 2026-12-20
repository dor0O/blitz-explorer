//! Дерево ключ/значение для KeyedArchive (.ka и данные внутри .sc2/.scg).

use std::collections::HashSet;

use blitz_formats::ka::{KeyedArchive, Value};
use blitz_formats::sc2::Sc2File;
use eframe::egui::{self, text::LayoutJob, Color32, FontId, Sense, TextFormat, Vec2};

pub enum KaRoot {
    Archive(KeyedArchive),
    Scene(Box<Sc2File>),
}

#[derive(Clone, Copy)]
enum Node<'a> {
    Archive(&'a KeyedArchive),
    Value(&'a Value),
    List(&'a [KeyedArchive]),
    Values(&'a [(String, Value)]),
    Leaf,
}

struct Child<'a> {
    key: String,
    type_name: &'static str,
    text: String,
    node: Node<'a>,
}

fn archive_hint(a: &KeyedArchive) -> String {
    let class = a.get_str("##name");
    let name = a.get_str("name").or_else(|| a.get_str("materialName")).or_else(|| a.get_str("comp.typename"));
    match (class, name) {
        (Some(c), Some(n)) => format!("{c} «{n}»"),
        (Some(c), None) => c.to_string(),
        (None, Some(n)) => format!("«{n}»"),
        (None, None) => format!("{} ключей", a.entries.len()),
    }
}

fn value_child<'a>(key: String, v: &'a Value) -> Child<'a> {
    match v {
        Value::Archive(a) => Child { key, type_name: "archive", text: archive_hint(a), node: Node::Archive(a) },
        Value::Vector(items) => Child { key, type_name: "vector", text: format!("{} значений", items.len()), node: Node::Value(v) },
        Value::Matrix4(_) | Value::Matrix3(_) => Child { key, type_name: v.type_name(), text: v.short(), node: Node::Value(v) },
        _ => Child { key, type_name: v.type_name(), text: v.short(), node: Node::Leaf },
    }
}

fn child_count(n: Node) -> usize {
    match n {
        Node::Archive(a) => a.entries.len(),
        Node::Value(Value::Vector(v)) => v.len(),
        Node::Value(Value::Matrix4(_)) => 4,
        Node::Value(Value::Matrix3(_)) => 3,
        Node::List(l) => l.len(),
        Node::Values(v) => v.len(),
        _ => 0,
    }
}

fn child(n: Node<'_>, i: usize) -> Option<Child<'_>> {
    match n {
        Node::Archive(a) => a.entries.get(i).map(|(k, v)| value_child(k.clone(), v)),
        Node::Value(Value::Vector(v)) => v.get(i).map(|x| value_child(format!("[{i}]"), x)),
        Node::Value(Value::Matrix4(m)) if i < 4 => {
            let row = [m[i * 4], m[i * 4 + 1], m[i * 4 + 2], m[i * 4 + 3]];
            Some(Child { key: format!("столбец {i}"), type_name: "", text: format!("{:?}", row), node: Node::Leaf })
        }
        Node::Value(Value::Matrix3(m)) if i < 3 => {
            let row = [m[i * 3], m[i * 3 + 1], m[i * 3 + 2]];
            Some(Child { key: format!("столбец {i}"), type_name: "", text: format!("{:?}", row), node: Node::Leaf })
        }
        Node::List(l) => l.get(i).map(|a| Child { key: format!("[{i}]"), type_name: "archive", text: archive_hint(a), node: Node::Archive(a) }),
        Node::Values(v) => v.get(i).map(|(k, x)| value_child(k.clone(), x)),
        _ => None,
    }
}

pub struct KaView {
    root: KaRoot,
    expanded: HashSet<Vec<u32>>,
    rows: Vec<(Vec<u32>, u16)>,
    dirty: bool,
    search: String,
    found: Vec<Vec<u32>>,
    found_pos: usize,
    status: String,
    scroll_to: Option<usize>,
    scroll_frames: u8,
    selected: Option<Vec<u32>>,
}

impl KaView {
    pub fn new(root: KaRoot) -> KaView {
        let mut v = KaView {
            root,
            expanded: HashSet::new(),
            rows: Vec::new(),
            dirty: true,
            search: String::new(),
            found: Vec::new(),
            found_pos: 0,
            status: String::new(),
            scroll_to: None,
            scroll_frames: 0,
            selected: None,
        };
        // У сцены сразу раскрыть иерархию.
        if let KaRoot::Scene(_) = v.root {
            v.expanded.insert(vec![3]);
        }
        v
    }

    fn top_children(&self) -> Vec<Child<'_>> {
        match &self.root {
            KaRoot::Archive(a) => (0..a.entries.len()).filter_map(|i| child(Node::Archive(a), i)).collect(),
            KaRoot::Scene(f) => {
                let mut v = vec![
                    Child { key: "Заголовок".into(), type_name: "", text: format!("SFV2 версия {}, узлов {}, описатель {} байт", f.version, f.node_count, f.descriptor.len()), node: Node::Leaf },
                    Child { key: "Теги версий".into(), type_name: "archive", text: archive_hint(&f.version_tags), node: Node::Archive(&f.version_tags) },
                    Child { key: "#dataNodes".into(), type_name: "vector", text: format!("{} узлов данных", f.data_nodes.len()), node: Node::List(&f.data_nodes) },
                    Child { key: "#hierarchy".into(), type_name: "vector", text: format!("{} сущностей верхнего уровня", f.hierarchy.len()), node: Node::List(&f.hierarchy) },
                ];
                if !f.extra.is_empty() {
                    v.push(Child { key: "прочие ключи".into(), type_name: "", text: format!("{}", f.extra.len()), node: Node::Values(&f.extra) });
                }
                v
            }
        }
    }

    fn resolve(&self, path: &[u32]) -> Option<Child<'_>> {
        let mut cur = self.top_children().into_iter().nth(*path.first()? as usize)?;
        for &i in &path[1..] {
            cur = child(cur.node, i as usize)?;
        }
        Some(cur)
    }

    fn rebuild(&mut self) {
        let mut rows = Vec::new();
        fn walk(n: Node, path: &mut Vec<u32>, depth: u16, expanded: &HashSet<Vec<u32>>, rows: &mut Vec<(Vec<u32>, u16)>) {
            for i in 0..child_count(n) {
                path.push(i as u32);
                rows.push((path.clone(), depth));
                if expanded.contains(path) {
                    if let Some(c) = child(n, i) {
                        walk(c.node, path, depth + 1, expanded, rows);
                    }
                }
                path.pop();
            }
        }
        for (i, c) in self.top_children().into_iter().enumerate() {
            let mut path = vec![i as u32];
            rows.push((path.clone(), 0));
            if self.expanded.contains(&path) {
                walk(c.node, &mut path, 1, &self.expanded, &mut rows);
            }
        }
        self.rows = rows;
        self.dirty = false;
    }

    fn run_search(&mut self) {
        self.found.clear();
        self.found_pos = 0;
        let q = self.search.to_lowercase();
        if q.is_empty() {
            return;
        }
        fn walk(n: Node, path: &mut Vec<u32>, q: &str, out: &mut Vec<Vec<u32>>) {
            for i in 0..child_count(n) {
                if out.len() >= 100_000 {
                    return;
                }
                let Some(c) = child(n, i) else { continue };
                path.push(i as u32);
                if c.key.to_lowercase().contains(q) || c.text.to_lowercase().contains(q) {
                    out.push(path.clone());
                }
                walk(c.node, path, q, out);
                path.pop();
            }
        }
        let tops = self.top_children();
        let mut out = Vec::new();
        for (i, c) in tops.into_iter().enumerate() {
            let mut path = vec![i as u32];
            if c.key.to_lowercase().contains(&q) || c.text.to_lowercase().contains(&q) {
                out.push(path.clone());
            }
            walk(c.node, &mut path, &q, &mut out);
        }
        self.found = out;
        self.status = if self.found.is_empty() { "не найдено".into() } else { format!("найдено: {}", self.found.len()) };
    }

    fn show_found(&mut self, k: usize) {
        if self.found.is_empty() {
            return;
        }
        self.found_pos = k % self.found.len();
        let p = self.found[self.found_pos].clone();
        for n in 1..p.len() {
            self.expanded.insert(p[..n].to_vec());
        }
        self.rebuild();
        self.scroll_to = self.rows.iter().position(|r| r.0 == p);
        self.scroll_frames = 3;
        self.selected = Some(p);
        self.status = format!("{} из {}", self.found_pos + 1, self.found.len());
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.label("Найти ключ или значение:");
            let r = ui.add(egui::TextEdit::singleline(&mut self.search).desired_width(220.0));
            if r.changed() {
                self.found.clear();
                self.status.clear();
            }
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
            if ui.button("Далее").clicked() || enter {
                if self.found.is_empty() {
                    self.run_search();
                    self.show_found(0);
                } else {
                    let k = self.found_pos + 1;
                    self.show_found(k);
                }
                r.request_focus();
            }
            ui.label(egui::RichText::new(&self.status).weak());
            ui.separator();
            if ui.button("Свернуть всё").clicked() {
                self.expanded.clear();
                self.dirty = true;
            }
        });
        ui.separator();
        if self.dirty {
            self.rebuild();
        }
        let font = FontId::monospace(13.0);
        let row_h = 18.0;
        let mut area = egui::ScrollArea::both().id_salt("ka_scroll").auto_shrink([false, false]);
        if let Some(r) = self.scroll_to {
            let sp = ui.spacing().item_spacing.y;
            area = area.vertical_scroll_offset((r as f32 * (row_h + sp) - 120.0).max(0.0));
            self.scroll_frames = self.scroll_frames.saturating_sub(1);
            if self.scroll_frames == 0 {
                self.scroll_to = None;
            }
            ui.ctx().request_repaint();
        }
        let mut toggle = None;
        let mut select = None;
        area.show_rows(ui, row_h, self.rows.len(), |ui, range| {
            for ri in range {
                let (path, depth) = self.rows[ri].clone();
                let Some(c) = self.resolve(&path) else { continue };
                let has_children = child_count(c.node) > 0;
                let open = self.expanded.contains(&path);
                let mut job = LayoutJob::default();
                let f = |col: Color32| TextFormat { font_id: font.clone(), color: col, ..Default::default() };
                job.append(&"  ".repeat(depth as usize), 0.0, f(Color32::GRAY));
                job.append(if has_children { if open { "▾ " } else { "▸ " } } else { "  " }, 0.0, f(Color32::from_gray(150)));
                job.append(&c.key, 0.0, f(Color32::from_rgb(110, 170, 230)));
                if !c.type_name.is_empty() {
                    job.append(&format!(" : {}", c.type_name), 0.0, f(Color32::from_gray(120)));
                }
                job.append(" = ", 0.0, f(Color32::from_gray(120)));
                let val_col = if has_children { Color32::from_rgb(200, 180, 120) } else { Color32::from_gray(220) };
                let mut text = c.text.clone();
                if text.len() > 3000 {
                    let mut cut = 3000;
                    while !text.is_char_boundary(cut) {
                        cut -= 1;
                    }
                    text.truncate(cut);
                    text.push_str(" …");
                }
                job.append(&text, 0.0, f(val_col));
                let galley = ui.painter().layout_job(job);
                let w = galley.size().x.max(ui.available_width());
                let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, row_h), Sense::click());
                if self.selected.as_ref() == Some(&path) {
                    ui.painter().rect_filled(rect, 2.0, ui.visuals().selection.bg_fill);
                } else if resp.hovered() {
                    ui.painter().rect_filled(rect, 2.0, ui.visuals().widgets.hovered.weak_bg_fill);
                }
                ui.painter().galley(egui::pos2(rect.left() + 2.0, rect.center().y - galley.size().y / 2.0), galley, Color32::WHITE);
                if resp.clicked() {
                    select = Some(path.clone());
                    if has_children {
                        toggle = Some(path.clone());
                    }
                }
                resp.context_menu(|ui| {
                    if ui.button("Копировать значение").clicked() {
                        ui.ctx().copy_text(c.text.clone());
                        ui.close();
                    }
                    if ui.button("Копировать ключ").clicked() {
                        ui.ctx().copy_text(c.key.clone());
                        ui.close();
                    }
                });
            }
        });
        if let Some(s) = select {
            self.selected = Some(s);
        }
        if let Some(t) = toggle {
            if !self.expanded.remove(&t) {
                self.expanded.insert(t);
            }
            self.dirty = true;
        }
    }
}
