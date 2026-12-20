//! Hex-просмотр любых данных (после снятия DVPL): переход к смещению и поиск.

use eframe::egui::{self, text::LayoutJob, Color32, FontId, TextFormat};

#[derive(Default)]
pub struct HexView {
    goto: String,
    find: String,
    status: String,
    highlight: Option<(usize, usize)>,
    scroll_to: Option<usize>,
}

fn parse_hex_pattern(s: &str) -> Option<Vec<u8>> {
    let t: String = s.chars().filter(|c| !c.is_whitespace()).collect();
    if t.len() < 2 || t.len() % 2 != 0 || !t.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    (0..t.len()).step_by(2).map(|i| u8::from_str_radix(&t[i..i + 2], 16).ok()).collect()
}

impl HexView {
    pub fn ui(&mut self, ui: &mut egui::Ui, data: &[u8]) {
        let font = FontId::monospace(13.0);
        ui.horizontal(|ui| {
            ui.label("Смещение:");
            let r = ui.add(egui::TextEdit::singleline(&mut self.goto).desired_width(90.0).hint_text("0x1A0"));
            let go = ui.button("Перейти").clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
            if go {
                let t = self.goto.trim().trim_start_matches("0x").trim_start_matches("0X");
                match usize::from_str_radix(t, 16) {
                    Ok(off) if off < data.len().max(1) => {
                        self.scroll_to = Some(off / 16);
                        self.highlight = Some((off, off + 1));
                        self.status.clear();
                    }
                    _ => self.status = "неверное смещение (шестнадцатеричное)".into(),
                }
            }
            ui.separator();
            ui.label("Найти:");
            let r = ui.add(egui::TextEdit::singleline(&mut self.find).desired_width(200.0).hint_text("текст или байты: 4B 41"));
            let find = ui.button("Далее").clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
            if find && !self.find.is_empty() {
                let pat = parse_hex_pattern(&self.find).unwrap_or_else(|| self.find.as_bytes().to_vec());
                let from = self.highlight.map(|h| h.0 + 1).unwrap_or(0);
                let pos = find_bytes(&data[from.min(data.len())..], &pat).map(|p| p + from).or_else(|| find_bytes(data, &pat));
                match pos {
                    Some(p) => {
                        self.highlight = Some((p, p + pat.len()));
                        self.scroll_to = Some(p / 16);
                        self.status = format!("найдено на 0x{p:X}");
                    }
                    None => self.status = "не найдено".into(),
                }
                r.request_focus();
            }
            if !self.status.is_empty() {
                ui.label(egui::RichText::new(&self.status).weak());
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(egui::RichText::new(format!("{} байт", data.len())).weak());
            });
        });
        ui.separator();
        let rows = data.len().div_ceil(16);
        let row_h = ui.ctx().fonts_mut(|f| f.row_height(&font));
        let mut area = egui::ScrollArea::both().id_salt("hex_scroll").auto_shrink([false, false]);
        if let Some(r) = self.scroll_to.take() {
            let sp = ui.spacing().item_spacing.y;
            area = area.vertical_scroll_offset((r as f32 * (row_h + sp) - 100.0).max(0.0));
        }
        let hl = self.highlight;
        area.show_rows(ui, row_h, rows, |ui, range| {
            for r in range {
                let off = r * 16;
                let chunk = &data[off..(off + 16).min(data.len())];
                let mut job = LayoutJob::default();
                let fmt = |c: Color32, bg: Color32| TextFormat { font_id: font.clone(), color: c, background: bg, ..Default::default() };
                job.append(&format!("{off:08X}  "), 0.0, fmt(Color32::from_gray(110), Color32::TRANSPARENT));
                let in_hl = |i: usize| hl.is_some_and(|(a, b)| i >= a && i < b);
                for i in 0..16 {
                    let bg = if in_hl(off + i) { Color32::from_rgb(130, 90, 20) } else { Color32::TRANSPARENT };
                    match chunk.get(i) {
                        Some(b) => {
                            let c = if *b == 0 { Color32::from_gray(100) } else { Color32::from_gray(215) };
                            job.append(&format!("{b:02X}"), 0.0, fmt(c, bg));
                        }
                        None => job.append("  ", 0.0, fmt(Color32::GRAY, Color32::TRANSPARENT)),
                    }
                    job.append(if i == 7 { "  " } else { " " }, 0.0, fmt(Color32::GRAY, Color32::TRANSPARENT));
                }
                job.append(" ", 0.0, fmt(Color32::GRAY, Color32::TRANSPARENT));
                for (i, b) in chunk.iter().enumerate() {
                    let ch = if (0x20..0x7F).contains(b) { *b as char } else { '.' };
                    let bg = if in_hl(off + i) { Color32::from_rgb(130, 90, 20) } else { Color32::TRANSPARENT };
                    let c = if ch == '.' && !(0x20..0x7F).contains(b) { Color32::from_gray(95) } else { Color32::from_rgb(170, 200, 160) };
                    job.append(&ch.to_string(), 0.0, fmt(c, bg));
                }
                ui.add(egui::Label::new(job).wrap_mode(egui::TextWrapMode::Extend));
            }
        });
    }
}

fn find_bytes(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || needle.len() > hay.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}
