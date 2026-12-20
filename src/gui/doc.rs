//! Открытый файл: загрузка в фоне, выбор просмотрщиков, панель свойств.

use std::path::PathBuf;
use std::sync::Arc;

use blitz_formats::dump::{self, Kind};
use blitz_formats::util::human_size;
use blitz_formats::vfs::{self, Vfs};
use blitz_formats::{dvpl, ka, picture, sc2, scg, texture, wwise};
use eframe::egui::{self, Color32};

use super::hex_view::HexView;
use super::ka_view::{KaRoot, KaView};
use super::text_view::TextView;

#[derive(Clone, Debug, PartialEq)]
pub enum Loc {
    Vfs(usize),
    Disk(PathBuf),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum View {
    Model,
    Image,
    Atlas,
    Sound,
    Text,
    Archive,
    Summary,
    Hex,
}

impl View {
    pub fn label(self) -> &'static str {
        match self {
            View::Model => "3D",
            View::Image => "Картинка",
            View::Atlas => "Атлас",
            View::Sound => "Звук",
            View::Text => "Текст",
            View::Archive => "KeyedArchive",
            View::Summary => "Сводка",
            View::Hex => "Hex",
        }
    }
}

pub struct Document {
    pub loc: Loc,
    pub title: String,
    /// Папка внутри Data (для ссылок из файла) — только для файлов из дерева игры.
    pub logical_dir: Option<String>,
    pub disk_path: PathBuf,
    pub sources: Vec<(String, PathBuf, u64)>,
    pub overridden: bool,
    pub only_packs: bool,
    pub data: Arc<Vec<u8>>,
    pub dvpl: Option<dvpl::DvplInfo>,
    pub disk_size: u64,
    pub load_error: Option<String>,
    pub kind: Kind,
    pub ext: String,
    pub views: Vec<View>,
    pub view: View,
    pub summary: String,
    pub props: Vec<(String, String)>,
    pub text: Option<TextView>,
    pub hex: HexView,
    pub ka: Option<KaView>,
    pub ka_error: Option<String>,
    pub image: Option<super::image_view::ImageView>,
    pub model: Option<super::model_view::ModelView>,
    pub audio: Option<super::audio_view::AudioView>,
    pub atlas: Option<super::atlas_view::AtlasView>,
}

pub fn views_for(kind: Kind, looks_text: bool) -> Vec<View> {
    let mut v = match kind {
        Kind::Sc2 => vec![View::Model, View::Archive],
        Kind::Scg => vec![],
        Kind::KeyedArchive => vec![View::Archive],
        Kind::Texture | Kind::Image | Kind::Heightmap => vec![View::Image],
        Kind::Sprite => vec![View::Atlas, View::Text],
        Kind::Text => vec![View::Text],
        Kind::Bnk | Kind::Pck | Kind::Wem => vec![View::Sound],
        Kind::Binary => {
            if looks_text {
                vec![View::Text]
            } else {
                vec![]
            }
        }
    };
    v.push(View::Summary);
    v.push(View::Hex);
    v
}

/// Загрузить файл (вызывается в фоновом потоке).
pub fn load(loc: Loc, vfs: Option<Arc<Vfs>>) -> Result<Document, String> {
    let (title, logical_dir, disk_path, sources, overridden, only_packs) = match &loc {
        Loc::Vfs(i) => {
            let vfs = vfs.as_ref().ok_or("дерево файлов не загружено")?;
            let e = vfs.entries.get(*i).ok_or("нет такого файла")?;
            let sources = e.sources.iter().map(|s| (vfs.root_kind(s).label().to_string(), s.path.clone(), s.disk_size)).collect();
            (e.logical.clone(), Some(vfs::parent_dir(&e.logical).to_string()), e.sources[0].path.clone(), sources, vfs.is_overridden(*i), vfs.is_only_packs(*i))
        }
        Loc::Disk(p) => {
            let size = std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
            (p.display().to_string(), None, p.clone(), vec![("диск".to_string(), p.clone(), size)], false, false)
        }
    };
    let loaded = vfs::load(&disk_path).map_err(|e| format!("{}: {e}", disk_path.display()))?;
    let data = Arc::new(loaded.data);
    let kind = dump::detect(&title, &data);
    let ext = vfs::ext_of(&title);
    let looks_text = blitz_formats::util::looks_like_text(&data);
    let mut views = views_for(kind, looks_text);
    // Описатель текстуры .tex: показать связанную картинку.
    if ext == "tex" && !views.contains(&View::Image) {
        views.insert(0, View::Image);
    }
    let summary = dump::dump_data(&title, &data, &dump::DumpOptions { hex_bytes: 512, depth: 4, max_entries: 200, full_tree: false });
    let mut props: Vec<(String, String)> = Vec::new();
    let mut text = None;
    let mut ka_view = None;
    let mut ka_error = None;
    match kind {
        Kind::Text | Kind::Sprite => {
            text = Some(TextView::new(blitz_formats::util::decode_text(&data), &ext));
        }
        Kind::Binary if looks_text => {
            text = Some(TextView::new(blitz_formats::util::decode_text(&data), &ext));
        }
        Kind::KeyedArchive => match ka::parse(&data) {
            Ok(a) => {
                props.push(("Версия архива".into(), a.version_label()));
                props.push(("Ключей".into(), a.entries.len().to_string()));
                if let Some(e) = &a.error {
                    ka_error = Some(format!("разобрано частично: {e}"));
                }
                ka_view = Some(KaView::new(KaRoot::Archive(a)));
            }
            Err(e) => ka_error = Some(e.to_string()),
        },
        Kind::Sc2 => match sc2::parse(&data) {
            Ok(f) => {
                props.push(("Версия SFV2".into(), f.version.to_string()));
                props.push(("Узлов верхнего уровня".into(), f.node_count.to_string()));
                props.push(("Узлов данных".into(), f.data_nodes.len().to_string()));
                if !f.warnings.is_empty() {
                    ka_error = Some(f.warnings.join("; "));
                }
                ka_view = Some(KaView::new(KaRoot::Scene(Box::new(f))));
            }
            Err(e) => ka_error = Some(e.to_string()),
        },
        Kind::Scg => {
            if let Ok(g) = scg::parse(&data) {
                props.push(("Групп полигонов".into(), g.groups.len().to_string()));
                let v: usize = g.groups.iter().map(|x| x.vertex_count as usize).sum();
                props.push(("Вершин всего".into(), v.to_string()));
            }
        }
        Kind::Texture => {
            if let Ok(t) = texture::parse(&data) {
                props.push(("Контейнер".into(), t.container.into()));
                props.push(("Размер".into(), format!("{} × {}", t.width, t.height)));
                props.push(("Формат".into(), t.format.name()));
                props.push(("Мип-уровней".into(), t.mips.to_string()));
                if t.is_cube {
                    props.push(("Кубическая".into(), format!("{} граней", t.faces)));
                }
                props.push(("sRGB".into(), if t.srgb { "да" } else { "нет" }.into()));
            }
        }
        Kind::Image => {
            if let Some(k) = picture::sniff_image(&data) {
                props.push(("Формат".into(), k.into()));
            }
        }
        Kind::Wem => {
            if let Ok(w) = wwise::parse_wem(&data) {
                props.push(("Звук".into(), dump::describe_wem(&w)));
            }
        }
        _ => {}
    }
    let view = views[0];
    Ok(Document {
        loc,
        title,
        logical_dir,
        disk_path,
        sources,
        overridden,
        only_packs,
        data,
        dvpl: loaded.dvpl,
        disk_size: loaded.disk_size,
        load_error: loaded.error,
        kind,
        ext,
        views,
        view,
        summary,
        props,
        text,
        hex: HexView::default(),
        ka: ka_view,
        ka_error,
        image: None,
        model: None,
        audio: None,
        atlas: None,
    })
}

pub(super) fn row(ui: &mut egui::Ui, k: &str, v: impl Into<egui::WidgetText>) {
    ui.label(egui::RichText::new(k).weak());
    ui.add(egui::Label::new(v).wrap());
    ui.end_row();
}

impl Document {
    pub fn file_name(&self) -> String {
        let n = vfs::file_name(&self.title).to_string();
        dvpl::strip_dvpl_suffix(&n).map(|s| s.to_string()).unwrap_or(n)
    }

    pub fn properties_ui(&self, ui: &mut egui::Ui) {
        let ok = Color32::from_rgb(120, 200, 120);
        let bad = Color32::from_rgb(235, 100, 90);
        egui::Grid::new("props").num_columns(2).spacing([10.0, 4.0]).striped(true).show(ui, |ui| {
            row(ui, "Имя", self.file_name());
            if let Loc::Vfs(_) = self.loc {
                row(ui, "Путь в игре", self.title.clone());
            }
            row(ui, "Файл на диске", self.disk_path.display().to_string());
            if self.overridden {
                ui.label(egui::RichText::new("Источник").weak());
                ui.colored_label(super::tree::OVERRIDE_COLOR, "packs (перекрывает Data)");
                ui.end_row();
            } else if self.only_packs {
                ui.label(egui::RichText::new("Источник").weak());
                ui.colored_label(super::tree::PACKS_ONLY_COLOR, "только packs");
                ui.end_row();
            } else if let Some((k, _, _)) = self.sources.first() {
                row(ui, "Источник", k.clone());
            }
            for (k, p, size) in self.sources.iter().skip(1) {
                row(ui, "Перекрытый файл", format!("{k}: {} ({})", p.display(), human_size(*size)));
            }
            row(ui, "Размер на диске", format!("{} ({} байт)", human_size(self.disk_size), self.disk_size));
            match &self.dvpl {
                Some(i) => {
                    row(ui, "Сжатие", i.footer.compression.name());
                    row(ui, "Сжатый размер", format!("{} ({} байт)", human_size(i.footer.compressed_size as u64), i.footer.compressed_size));
                    row(ui, "Распакованный", format!("{} ({} байт)", human_size(self.data.len() as u64), self.data.len()));
                    ui.label(egui::RichText::new("CRC32").weak());
                    if i.crc_ok() {
                        ui.colored_label(ok, format!("{:08X} — верный", i.footer.crc32));
                    } else {
                        ui.colored_label(bad, format!("в файле {:08X}, посчитан {:08X} — НЕ совпадает", i.footer.crc32, i.actual_crc32));
                    }
                    ui.end_row();
                    ui.label(egui::RichText::new("Размеры").weak());
                    if i.sizes_ok() {
                        ui.colored_label(ok, "сходятся");
                    } else {
                        ui.colored_label(bad, "НЕ сходятся");
                    }
                    ui.end_row();
                }
                None => row(ui, "DVPL", "нет (обычный файл)"),
            }
            row(ui, "Тип", self.kind.label());
            for (k, v) in &self.props {
                row(ui, k, v.clone());
            }
        });
        let mut warns: Vec<String> = Vec::new();
        if let Some(e) = &self.load_error {
            warns.push(e.clone());
        }
        if let Some(i) = &self.dvpl {
            warns.extend(i.warnings.iter().cloned());
        }
        if let Some(e) = &self.ka_error {
            warns.push(e.clone());
        }
        for w in warns {
            ui.add_space(4.0);
            ui.colored_label(Color32::from_rgb(240, 180, 80), format!("⚠ {w}"));
        }
    }
}
