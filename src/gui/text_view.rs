//! Просмотр текста: подсветка YAML/XML/JSON, поиск, перенос строк. Строки рисуются
//! только видимые, поэтому большие файлы открываются быстро.

use eframe::egui::{self, text::LayoutJob, Color32, FontId, TextFormat};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    Yaml,
    Xml,
    Json,
    Plain,
}

impl Lang {
    pub fn from_ext(ext: &str, text: &str) -> Lang {
        match ext {
            "yaml" | "yml" | "material" | "actions" | "animation" | "sl" | "slh" | "model" => Lang::Yaml,
            "xml" => Lang::Xml,
            "json" => Lang::Json,
            _ => {
                let t = text.trim_start();
                if t.starts_with('<') {
                    Lang::Xml
                } else if t.starts_with('{') || t.starts_with('[') {
                    Lang::Json
                } else {
                    Lang::Plain
                }
            }
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Lang::Yaml => "YAML",
            Lang::Xml => "XML",
            Lang::Json => "JSON",
            Lang::Plain => "текст",
        }
    }
}

const C_KEY: Color32 = Color32::from_rgb(110, 170, 230);
const C_STR: Color32 = Color32::from_rgb(214, 157, 110);
const C_NUM: Color32 = Color32::from_rgb(170, 205, 140);
const C_COMMENT: Color32 = Color32::from_rgb(106, 153, 85);
const C_PUNCT: Color32 = Color32::from_gray(140);
const C_TAG: Color32 = Color32::from_rgb(86, 156, 214);
const C_ATTR: Color32 = Color32::from_rgb(156, 210, 250);

/// Раскраска одной строки: (начало, конец, цвет) в байтах.
fn tokenize(lang: Lang, line: &str, in_comment: bool) -> Vec<(usize, usize, Color32)> {
    let b = line.as_bytes();
    let mut out = Vec::new();
    match lang {
        Lang::Plain => {}
        Lang::Yaml => {
            let mut i = 0;
            while i < b.len() && b[i] == b' ' {
                i += 1;
            }
            if i < b.len() && b[i] == b'#' {
                out.push((i, b.len(), C_COMMENT));
                return out;
            }
            if i + 1 < b.len() && b[i] == b'-' && b[i + 1] == b' ' {
                out.push((i, i + 1, C_PUNCT));
                i += 2;
            }
            // ключ: до «: » вне кавычек
            let rest = &line[i..];
            let mut val_start = i;
            if let Some(p) = find_yaml_colon(rest) {
                out.push((i, i + p, C_KEY));
                out.push((i + p, i + p + 1, C_PUNCT));
                val_start = i + p + 1;
            }
            colorize_value(line, val_start, &mut out, true);
        }
        Lang::Json => {
            let mut i = 0;
            while i < b.len() {
                let c = b[i];
                if c == b'"' {
                    let end = string_end(b, i);
                    // ключ, если дальше «:»
                    let mut j = end;
                    while j < b.len() && b[j] == b' ' {
                        j += 1;
                    }
                    let col = if j < b.len() && b[j] == b':' { C_KEY } else { C_STR };
                    out.push((i, end, col));
                    i = end;
                } else if c.is_ascii_digit() || (c == b'-' && i + 1 < b.len() && b[i + 1].is_ascii_digit()) {
                    let s = i;
                    while i < b.len() && (b[i].is_ascii_alphanumeric() || b".-+".contains(&b[i])) {
                        i += 1;
                    }
                    out.push((s, i, C_NUM));
                } else if c.is_ascii_alphabetic() {
                    let s = i;
                    while i < b.len() && b[i].is_ascii_alphabetic() {
                        i += 1;
                    }
                    out.push((s, i, C_NUM));
                } else {
                    if b"{}[],:".contains(&c) {
                        out.push((i, i + 1, C_PUNCT));
                    }
                    i += 1;
                }
            }
        }
        Lang::Xml => {
            let mut i = 0;
            let mut comment = in_comment;
            while i < b.len() {
                if comment {
                    let end = line[i..].find("-->").map(|p| i + p + 3).unwrap_or(b.len());
                    out.push((i, end, C_COMMENT));
                    i = end;
                    comment = false;
                    continue;
                }
                if line[i..].starts_with("<!--") {
                    comment = true;
                    continue;
                }
                if b[i] == b'<' {
                    let s = i;
                    i += 1;
                    while i < b.len() && !b" >/".contains(&b[i]) || (i == s + 1 && i < b.len() && (b[i] == b'/' || b[i] == b'?')) {
                        i += 1;
                    }
                    out.push((s, i, C_TAG));
                    // атрибуты
                    while i < b.len() && b[i] != b'>' {
                        if b[i] == b'"' || b[i] == b'\'' {
                            let e = string_end(b, i);
                            out.push((i, e, C_STR));
                            i = e;
                        } else if b[i].is_ascii_alphabetic() {
                            let a = i;
                            while i < b.len() && (b[i].is_ascii_alphanumeric() || b"_-:.".contains(&b[i])) {
                                i += 1;
                            }
                            out.push((a, i, C_ATTR));
                        } else {
                            if b[i] == b'/' || b[i] == b'?' || b[i] == b'=' {
                                out.push((i, i + 1, C_TAG));
                            }
                            i += 1;
                        }
                    }
                    if i < b.len() {
                        out.push((i, i + 1, C_TAG));
                        i += 1;
                    }
                } else {
                    let s = i;
                    while i < b.len() && b[i] != b'<' {
                        i += 1;
                    }
                    let t = line[s..i].trim();
                    if !t.is_empty() && (t.parse::<f64>().is_ok() || t == "true" || t == "false") {
                        out.push((s, i, C_NUM));
                    }
                }
            }
        }
    }
    out
}

fn find_yaml_colon(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut q: Option<u8> = None;
    for (i, &c) in b.iter().enumerate() {
        match q {
            Some(x) if c == x => q = None,
            Some(_) => {}
            None => {
                if c == b'"' || c == b'\'' {
                    if i == 0 {
                        q = Some(c);
                    } else {
                        return None;
                    }
                } else if c == b':' && (i + 1 == b.len() || b[i + 1] == b' ') {
                    return Some(i);
                } else if c == b'#' || c == b'{' || c == b'[' {
                    return None;
                }
            }
        }
    }
    None
}

fn string_end(b: &[u8], start: usize) -> usize {
    let q = b[start];
    let mut i = start + 1;
    while i < b.len() {
        if b[i] == b'\\' {
            i += 2;
            continue;
        }
        if b[i] == q {
            return i + 1;
        }
        i += 1;
    }
    b.len()
}

fn colorize_value(line: &str, start: usize, out: &mut Vec<(usize, usize, Color32)>, yaml: bool) {
    let b = line.as_bytes();
    let mut i = start;
    while i < b.len() && b[i] == b' ' {
        i += 1;
    }
    if i >= b.len() {
        return;
    }
    if b[i] == b'"' || b[i] == b'\'' {
        let e = string_end(b, i);
        out.push((i, e, C_STR));
        if let Some(p) = line[e..].find(" #") {
            out.push((e + p + 1, b.len(), C_COMMENT));
        }
        return;
    }
    let (val_end, comment) = match line[i..].find(" #") {
        Some(p) if yaml => (i + p, Some(i + p + 1)),
        _ => (b.len(), None),
    };
    let v = line[i..val_end].trim();
    let is_num = v.parse::<f64>().is_ok() || matches!(v, "true" | "false" | "null" | "~" | "yes" | "no");
    let is_list = v.starts_with('[') || v.starts_with('{');
    if is_num {
        out.push((i, val_end, C_NUM));
    } else if is_list {
        // числа внутри списков
        let mut j = i;
        while j < val_end {
            if b[j].is_ascii_digit() || (b[j] == b'-' && j + 1 < val_end && b[j + 1].is_ascii_digit()) {
                let s = j;
                while j < val_end && (b[j].is_ascii_digit() || b".-e".contains(&b[j])) {
                    j += 1;
                }
                out.push((s, j, C_NUM));
            } else {
                if b"[]{},".contains(&b[j]) {
                    out.push((j, j + 1, C_PUNCT));
                }
                j += 1;
            }
        }
    } else if !v.is_empty() {
        out.push((i, val_end, C_STR));
    }
    if let Some(c) = comment {
        out.push((c, b.len(), C_COMMENT));
    }
}

pub struct TextView {
    text: String,
    line_starts: Vec<usize>,
    /// Начинается ли строка внутри многострочного XML-комментария.
    comment_state: Vec<bool>,
    pub lang: Lang,
    pub wrap: bool,
    wrap_cols: usize,
    rows: Vec<(u32, u32, u32)>,
    search: String,
    case_sensitive: bool,
    matches: Vec<(usize, usize)>,
    current: usize,
    scroll_to_row: Option<usize>,
    scroll_frames: u8,
    search_dirty: bool,
}

const MAX_NOWRAP: usize = 4000;

impl TextView {
    pub fn new(raw: String, ext: &str) -> TextView {
        let lang = Lang::from_ext(ext, &raw[..raw.len().min(512)]);
        let mut text = String::with_capacity(raw.len());
        for line in raw.split('\n') {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.contains('\t') {
                text.push_str(&line.replace('\t', "    "));
            } else {
                text.push_str(line);
            }
            text.push('\n');
        }
        if !raw.ends_with('\n') {
            text.pop();
        }
        let mut line_starts = vec![0];
        for (i, c) in text.bytes().enumerate() {
            if c == b'\n' {
                line_starts.push(i + 1);
            }
        }
        if line_starts.len() > 1 && *line_starts.last().unwrap() == text.len() {
            line_starts.pop();
        }
        let mut comment_state = Vec::with_capacity(line_starts.len());
        let mut inside = false;
        for (li, &s) in line_starts.iter().enumerate() {
            comment_state.push(inside);
            if lang == Lang::Xml {
                let e = line_starts.get(li + 1).copied().unwrap_or(text.len());
                let l = &text[s..e];
                let mut pos = 0;
                loop {
                    if inside {
                        match l[pos..].find("-->") {
                            Some(p) => {
                                inside = false;
                                pos += p + 3;
                            }
                            None => break,
                        }
                    } else {
                        match l[pos..].find("<!--") {
                            Some(p) => {
                                inside = true;
                                pos += p + 4;
                            }
                            None => break,
                        }
                    }
                }
            }
        }
        TextView {
            text,
            line_starts,
            comment_state,
            lang,
            wrap: false,
            wrap_cols: 0,
            rows: Vec::new(),
            search: String::new(),
            case_sensitive: false,
            matches: Vec::new(),
            current: 0,
            scroll_to_row: None,
            scroll_frames: 0,
            search_dirty: false,
        }
    }

    fn line_range(&self, li: usize) -> (usize, usize) {
        let s = self.line_starts[li];
        let mut e = self.line_starts.get(li + 1).copied().unwrap_or(self.text.len());
        if e > s && self.text.as_bytes()[e - 1] == b'\n' {
            e -= 1;
        }
        (s, e)
    }

    fn rebuild_rows(&mut self, cols: usize) {
        self.rows.clear();
        self.wrap_cols = cols;
        for li in 0..self.line_starts.len() {
            let (s, e) = self.line_range(li);
            if !self.wrap || e - s <= cols {
                self.rows.push((li as u32, s as u32, e as u32));
                continue;
            }
            // Перенос по символам (шрифт моноширинный).
            let line = &self.text[s..e];
            let mut start = 0;
            let mut count = 0;
            for (bi, _) in line.char_indices() {
                if count == cols {
                    self.rows.push((li as u32, (s + start) as u32, (s + bi) as u32));
                    start = bi;
                    count = 0;
                }
                count += 1;
            }
            self.rows.push((li as u32, (s + start) as u32, e as u32));
        }
    }

    fn run_search(&mut self) {
        self.matches.clear();
        self.current = 0;
        self.search_dirty = false;
        if self.search.is_empty() {
            return;
        }
        if self.case_sensitive {
            let mut from = 0;
            while let Some(p) = self.text[from..].find(&self.search) {
                self.matches.push((from + p, from + p + self.search.len()));
                from += p + self.search.len().max(1);
            }
        } else {
            let hay = self.text.to_lowercase();
            let needle = self.search.to_lowercase();
            // Перевод в нижний регистр может менять длину только для редких символов;
            // если длины совпали — смещения совпадают.
            if hay.len() == self.text.len() {
                let mut from = 0;
                while let Some(p) = hay[from..].find(&needle) {
                    self.matches.push((from + p, from + p + needle.len()));
                    from += p + needle.len().max(1);
                }
            }
        }
    }

    fn goto_match(&mut self, k: usize) {
        if self.matches.is_empty() {
            return;
        }
        self.current = k % self.matches.len();
        let pos = self.matches[self.current].0 as u32;
        let row = self.rows.partition_point(|r| r.2 < pos);
        self.scroll_to_row = Some(row.min(self.rows.len().saturating_sub(1)));
        self.scroll_frames = 2;
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        let font = FontId::monospace(13.0);
        let char_w = ui.ctx().fonts_mut(|f| f.glyph_width(&font, 'M')).max(1.0);
        // Панель инструментов.
        let mut search_changed = false;
        let mut go_next = false;
        let mut go_prev = false;
        ui.horizontal(|ui| {
            ui.label("Найти:");
            let r = ui.add(egui::TextEdit::singleline(&mut self.search).desired_width(220.0).hint_text("текст"));
            if r.changed() {
                search_changed = true;
            }
            if r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                go_next = true;
                r.request_focus();
            }
            if ui.checkbox(&mut self.case_sensitive, "Аа").on_hover_text("Учитывать регистр").changed() {
                search_changed = true;
            }
            if ui.button("▲").on_hover_text("Предыдущее").clicked() {
                go_prev = true;
            }
            if ui.button("▼").on_hover_text("Следующее (Enter)").clicked() {
                go_next = true;
            }
            if !self.search.is_empty() {
                if self.matches.is_empty() {
                    ui.colored_label(Color32::from_rgb(230, 120, 100), "не найдено");
                } else {
                    ui.label(format!("{} из {}", self.current + 1, self.matches.len()));
                }
            }
            ui.separator();
            if ui.checkbox(&mut self.wrap, "Перенос строк").changed() {
                self.wrap_cols = 0;
            }
            ui.separator();
            ui.label(egui::RichText::new(format!("{} · строк {}", self.lang.label(), self.line_starts.len())).weak());
            if ui.button("Копировать всё").clicked() {
                ui.ctx().copy_text(self.text.clone());
            }
        });
        ui.separator();
        if search_changed || self.search_dirty {
            self.run_search();
            if !self.matches.is_empty() {
                go_next = false;
                // перейти к первому совпадению
                let k = 0;
                if self.rows.is_empty() {
                    self.rebuild_rows(usize::MAX);
                }
                self.goto_match(k);
            }
        }
        let gutter_digits = format!("{}", self.line_starts.len()).len().max(3);
        let gutter_w = gutter_digits as f32 * char_w + 12.0;
        let avail = ui.available_width() - gutter_w - 18.0;
        let cols = if self.wrap { ((avail / char_w).floor() as usize).max(20) } else { usize::MAX };
        if self.rows.is_empty() || cols != self.wrap_cols {
            self.rebuild_rows(cols);
            if !self.matches.is_empty() {
                let c = self.current;
                self.goto_match(c);
            }
        }
        if go_next && !self.matches.is_empty() {
            let c = self.current + 1;
            self.goto_match(c);
        }
        if go_prev && !self.matches.is_empty() {
            let c = self.current + self.matches.len() - 1;
            self.goto_match(c);
        }
        let row_h = ui.ctx().fonts_mut(|f| f.row_height(&font));
        let mut area = egui::ScrollArea::both().id_salt("text_scroll").auto_shrink([false, false]);
        if let Some(r) = self.scroll_to_row {
            let sp = ui.spacing().item_spacing.y;
            area = area.vertical_scroll_offset((r as f32 * (row_h + sp) - 100.0).max(0.0));
            self.scroll_frames = self.scroll_frames.saturating_sub(1);
            if self.scroll_frames == 0 {
                self.scroll_to_row = None;
            }
            ui.ctx().request_repaint();
        }
        let cur_match = self.matches.get(self.current).copied();
        area.show_rows(ui, row_h, self.rows.len(), |ui, range| {
            for ri in range {
                let (li, s, e) = self.rows[ri];
                let (li, s, e) = (li as usize, s as usize, e as usize);
                let first = ri == 0 || self.rows[ri - 1].0 as usize != li;
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let num = if first { format!("{:>w$} ", li + 1, w = gutter_digits) } else { " ".repeat(gutter_digits + 1) };
                    ui.add(egui::Label::new(egui::RichText::new(num).font(font.clone()).color(Color32::from_gray(95))).selectable(false));
                    ui.add_space(8.0);
                    let job = self.row_job(li, s, e, &font, cur_match);
                    ui.add(egui::Label::new(job).wrap_mode(egui::TextWrapMode::Extend));
                });
            }
        });
    }

    fn row_job(&self, li: usize, s: usize, e: usize, font: &FontId, cur: Option<(usize, usize)>) -> LayoutJob {
        let (ls, le) = self.line_range(li);
        let mut e = e;
        let mut truncated = false;
        if !self.wrap && e - s > MAX_NOWRAP {
            let mut cut = s + MAX_NOWRAP;
            while !self.text.is_char_boundary(cut) {
                cut -= 1;
            }
            e = cut;
            truncated = true;
        }
        let line = &self.text[ls..le];
        let toks = tokenize(self.lang, line, self.comment_state.get(li).copied().unwrap_or(false));
        // Цвет на каждый байт видимого куска.
        let n = e - s;
        let default = Color32::from_gray(212);
        let mut colors = vec![default; n];
        for (a, b, c) in toks {
            let a = (ls + a).max(s);
            let b = (ls + b).min(e);
            for k in a..b {
                colors[k - s] = c;
            }
        }
        let mut bg = vec![Color32::TRANSPARENT; n];
        if !self.matches.is_empty() {
            let first = self.matches.partition_point(|m| m.1 <= s);
            for m in &self.matches[first..] {
                if m.0 >= e {
                    break;
                }
                let col = if Some(*m) == cur { Color32::from_rgb(160, 110, 20) } else { Color32::from_rgb(80, 70, 30) };
                for k in m.0.max(s)..m.1.min(e) {
                    bg[k - s] = col;
                }
            }
        }
        let mut job = LayoutJob::default();
        let seg = &self.text[s..e];
        let mut start = 0;
        let bytes = seg.as_bytes();
        let mut k = 1;
        while k <= bytes.len() {
            let boundary = k == bytes.len() || (seg.is_char_boundary(k) && (colors[k] != colors[start] || bg[k] != bg[start]));
            if boundary {
                job.append(&seg[start..k], 0.0, TextFormat { font_id: font.clone(), color: colors[start], background: bg[start], ..Default::default() });
                start = k;
            }
            k += 1;
        }
        if truncated {
            job.append(" … (строка обрезана, включите перенос)", 0.0, TextFormat { font_id: font.clone(), color: Color32::from_gray(120), ..Default::default() });
        }
        job
    }
}
