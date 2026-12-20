//! Определение типа файла и текстовая сводка («dump») для любого формата.

use std::fmt::Write as _;

use crate::util::{hexdump, human_size, looks_like_text};
use crate::{dvpl, ka, picture, sc2, scg, sprite, texture, vfs, wwise};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Sc2,
    Scg,
    KeyedArchive,
    Texture,
    Image,
    Heightmap,
    Sprite,
    Text,
    Bnk,
    Pck,
    Wem,
    Binary,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Sc2 => "Сцена SC2",
            Kind::Scg => "Геометрия SCG",
            Kind::KeyedArchive => "KeyedArchive",
            Kind::Texture => "Текстура",
            Kind::Image => "Картинка",
            Kind::Heightmap => "Карта высот",
            Kind::Sprite => "Спрайт/атлас",
            Kind::Text => "Текст",
            Kind::Bnk => "Банк Wwise",
            Kind::Pck => "Пакет Wwise",
            Kind::Wem => "Звук WEM",
            Kind::Binary => "Двоичный файл",
        }
    }
}

/// Тип по содержимому (в первую очередь) и по расширению.
pub fn detect(name: &str, data: &[u8]) -> Kind {
    let ext = vfs::ext_of(name);
    if sc2::is_sc2(data) {
        Kind::Sc2
    } else if scg::is_scg(data) {
        Kind::Scg
    } else if data.len() >= 4 && &data[..2] == b"KA" && matches!(u16::from_le_bytes([data[2], data[3]]), 1 | 2 | 0x0102 | 0xFF02) {
        Kind::KeyedArchive
    } else if texture::is_dds(data) || texture::is_pvr(data) {
        Kind::Texture
    } else if picture::sniff_image(data).is_some() || (ext == "tga" && data.len() > 18) {
        Kind::Image
    } else if wwise::is_bnk(data) {
        Kind::Bnk
    } else if wwise::is_pck(data) {
        Kind::Pck
    } else if wwise::is_wem(data) {
        Kind::Wem
    } else if ext == "heightmap" && picture::looks_like_heightmap(data) {
        Kind::Heightmap
    } else if looks_like_text(data) {
        let t = crate::util::decode_text(&data[..data.len().min(4096)]);
        if ext == "txt" && sprite::looks_like_sprite(&t) {
            Kind::Sprite
        } else {
            Kind::Text
        }
    } else if matches!(ext.as_str(), "ka" | "lka") {
        Kind::KeyedArchive
    } else {
        Kind::Binary
    }
}

#[derive(Debug, Clone)]
pub struct DumpOptions {
    pub hex_bytes: usize,
    pub depth: usize,
    pub max_entries: usize,
    /// Печатать полное дерево KeyedArchive сцены.
    pub full_tree: bool,
}

impl Default for DumpOptions {
    fn default() -> Self {
        DumpOptions { hex_bytes: 256, depth: 6, max_entries: 80, full_tree: false }
    }
}

pub fn dvpl_summary(info: &dvpl::DvplInfo) -> String {
    let mut s = String::new();
    let f = &info.footer;
    let _ = writeln!(s, "DVPL: сжатие {}", f.compression.name());
    let _ = writeln!(s, "  размер на диске {} ({}), сжатый блок {} ({}), распакованный {} ({})", info.file_size, human_size(info.file_size as u64), f.compressed_size, human_size(f.compressed_size as u64), info.unpacked_size, human_size(info.unpacked_size as u64));
    let _ = writeln!(s, "  CRC32 из файла {:08X}, посчитанный {:08X} — {}", f.crc32, info.actual_crc32, if info.crc_ok() { "совпадает" } else { "НЕ СОВПАДАЕТ" });
    let _ = writeln!(s, "  размеры {}", if info.sizes_ok() { "сходятся" } else { "НЕ СХОДЯТСЯ" });
    for w in &info.warnings {
        let _ = writeln!(s, "  ⚠ {w}");
    }
    s
}

/// Полная сводка по файлу (сырые байты с диска; DVPL снимается здесь).
pub fn dump_raw(name: &str, raw: &[u8], opts: &DumpOptions) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "Файл: {name}");
    let data: std::borrow::Cow<[u8]> = if dvpl::has_footer(raw) {
        match dvpl::decode(raw) {
            Ok((d, info)) => {
                out.push_str(&dvpl_summary(&info));
                std::borrow::Cow::Owned(d)
            }
            Err(e) => {
                let _ = writeln!(out, "⚠ DVPL не распакован: {e}; дальше — сырые байты");
                std::borrow::Cow::Borrowed(raw)
            }
        }
    } else {
        std::borrow::Cow::Borrowed(raw)
    };
    out.push_str(&dump_data(name, &data, opts));
    out
}

/// Сводка по уже распакованным данным.
pub fn dump_data(name: &str, data: &[u8], opts: &DumpOptions) -> String {
    let mut out = String::new();
    let kind = detect(name, data);
    let _ = writeln!(out, "Размер данных: {} ({})\nТип: {}", data.len(), human_size(data.len() as u64), kind.label());
    let r = match kind {
        Kind::Sc2 => dump_sc2(data, opts, &mut out),
        Kind::Scg => dump_scg(data, opts, &mut out),
        Kind::KeyedArchive => match ka::parse(data) {
            Ok(a) => {
                let _ = writeln!(out, "Версия: {}, записей: {}", a.version_label(), a.entries.len());
                if let Some(e) = &a.error {
                    let _ = writeln!(out, "⚠ разобрано частично: {e}");
                }
                out.push_str(&a.to_tree_string(opts.depth, opts.max_entries));
                Ok(())
            }
            Err(e) => Err(e.to_string()),
        },
        Kind::Texture => dump_texture(data, &mut out),
        Kind::Image => match picture::decode_image(data, &vfs::ext_of(name)) {
            Ok((_, meta)) => {
                for (k, v) in &meta.fields {
                    let _ = writeln!(out, "{k}: {v}");
                }
                Ok(())
            }
            Err(e) => Err(e.to_string()),
        },
        Kind::Heightmap => match picture::parse_heightmap(data) {
            Ok(h) => {
                let mn = h.heights.iter().min().copied().unwrap_or(0);
                let mx = h.heights.iter().max().copied().unwrap_or(0);
                let _ = writeln!(out, "Карта высот {0} × {0}, тайл {1}, высоты {mn}…{mx}", h.size, h.tile);
                Ok(())
            }
            Err(e) => Err(e.to_string()),
        },
        Kind::Sprite => match sprite::parse(&crate::util::decode_text(data)) {
            Ok(s) => {
                let _ = writeln!(out, "Текстуры: {:?}\nРазмер спрайта: {} × {}\nКадров: {}", s.textures, s.width, s.height, s.frames.len());
                for f in s.frames.iter().take(opts.max_entries) {
                    let _ = writeln!(out, "  {:<20} x={} y={} {}×{} смещение ({}, {}) текстура {}", f.name, f.x, f.y, f.w, f.h, f.off_x, f.off_y, f.texture);
                }
                if s.frames.len() > opts.max_entries {
                    let _ = writeln!(out, "  … ещё {}", s.frames.len() - opts.max_entries);
                }
                for w in &s.warnings {
                    let _ = writeln!(out, "⚠ {w}");
                }
                Ok(())
            }
            Err(e) => Err(e.to_string()),
        },
        Kind::Text => {
            let t = crate::util::decode_text(data);
            let lines = t.lines().count();
            let _ = writeln!(out, "Строк: {lines}\n----");
            for l in t.lines().take(opts.max_entries) {
                let _ = writeln!(out, "{l}");
            }
            if lines > opts.max_entries {
                let _ = writeln!(out, "… ещё {} строк", lines - opts.max_entries);
            }
            Ok(())
        }
        Kind::Bnk => match wwise::parse_bnk(data) {
            Ok(b) => {
                let _ = writeln!(out, "Wwise BKHD версия {} (0x{:X}), id банка {}", b.version, b.version, b.bank_id);
                let _ = writeln!(out, "Секции: {}", b.sections.iter().map(|s| format!("{} ({})", s.tag, s.size)).collect::<Vec<_>>().join(", "));
                let _ = writeln!(out, "Встроенных звуков: {}", b.wems.len());
                for e in b.wems.iter().take(opts.max_entries) {
                    let _ = writeln!(out, "  {}", describe_wem_entry(data, e));
                }
                for (id, n) in b.names.iter().take(opts.max_entries) {
                    let _ = writeln!(out, "  имя банка {id}: {n}");
                }
                for w in &b.warnings {
                    let _ = writeln!(out, "⚠ {w}");
                }
                Ok(())
            }
            Err(e) => Err(e.to_string()),
        },
        Kind::Pck => match wwise::parse_pck(data) {
            Ok(p) => {
                let _ = writeln!(out, "AKPK версия {}, языки: {:?}", p.version, p.languages);
                let _ = writeln!(out, "Файлов: {}", p.entries.len());
                for e in p.entries.iter().take(opts.max_entries) {
                    let _ = writeln!(out, "  {}", describe_wem_entry(data, e));
                }
                for w in &p.warnings {
                    let _ = writeln!(out, "⚠ {w}");
                }
                Ok(())
            }
            Err(e) => Err(e.to_string()),
        },
        Kind::Wem => match wwise::parse_wem(data) {
            Ok(w) => {
                let _ = writeln!(out, "{}", describe_wem(&w));
                let _ = writeln!(out, "Чанки: {}", w.chunks.join(", "));
                Ok(())
            }
            Err(e) => Err(e.to_string()),
        },
        Kind::Binary => Ok(()),
    };
    if let Err(e) = r {
        let _ = writeln!(out, "⚠ не удалось разобрать: {e}");
    }
    if matches!(kind, Kind::Binary) || out.contains("⚠ не удалось разобрать") {
        let _ = writeln!(out, "---- hex (первые {} байт)", opts.hex_bytes.min(data.len()));
        out.push_str(&hexdump(data, 0, opts.hex_bytes));
    }
    out
}

pub fn describe_wem(w: &wwise::WemInfo) -> String {
    let dur = w.duration().map(|d| format!(", {d:.2} с")).unwrap_or_default();
    format!("{} (0x{:04X}), {} кан., {} Гц{dur}", w.codec_name(), w.codec, w.channels, w.sample_rate)
}

fn describe_wem_entry(data: &[u8], e: &wwise::Entry) -> String {
    let lang = e.language.as_ref().map(|l| format!(" [{l}]")).unwrap_or_default();
    let body = &data[e.offset..e.offset + e.size];
    let detail = if e.kind == "wem" {
        wwise::parse_wem(body).map(|w| describe_wem(&w)).unwrap_or_else(|err| format!("⚠ {err}"))
    } else {
        "банк".into()
    };
    format!("{:>10}.{} @0x{:X} {}{lang}: {detail}", e.id, e.kind, e.offset, human_size(e.size as u64))
}

fn dump_texture(data: &[u8], out: &mut String) -> Result<(), String> {
    let t = texture::parse(data).map_err(|e| e.to_string())?;
    let _ = writeln!(out, "{} {} × {}{}, формат {}, мип-уровней {}, граней {}{}{}", t.container, t.width, t.height, if t.depth > 1 { format!(" × {}", t.depth) } else { String::new() }, t.format.name(), t.mips, t.faces, if t.is_cube { " (кубическая)" } else { "" }, if t.srgb { ", sRGB" } else { "" });
    for (k, v) in &t.fields {
        let _ = writeln!(out, "  {k}: {v}");
    }
    let _ = writeln!(out, "Поверхности: {}", t.surfaces.len());
    for s in t.surfaces.iter().take(16) {
        let _ = writeln!(out, "  грань {} мип {}: {}×{} @0x{:X} {} байт", s.face, s.mip, s.width, s.height, s.offset, s.len);
    }
    for w in &t.warnings {
        let _ = writeln!(out, "⚠ {w}");
    }
    Ok(())
}

fn dump_scg(data: &[u8], opts: &DumpOptions, out: &mut String) -> Result<(), String> {
    let f = scg::parse(data).map_err(|e| e.to_string())?;
    let _ = writeln!(out, "SCPG версия {}, групп полигонов: {} (в заголовке {:?})", f.version, f.groups.len(), f.header_counts);
    let mut tris = 0usize;
    for g in &f.groups {
        tris += g.primitive_count as usize;
    }
    let _ = writeln!(out, "Примитивов всего: {tris}");
    for g in f.groups.iter().take(opts.max_entries) {
        let _ = writeln!(out, "  {:016X}: вершин {}, индексов {}, примитивов {} (тип {}), формат 0x{:X} [{}], шаг {}", g.id, g.vertex_count, g.index_count, g.primitive_count, g.primitive_type, g.vertex_format, scg::format_names(g.vertex_format), scg::vertex_stride(g.vertex_format));
    }
    if f.groups.len() > opts.max_entries {
        let _ = writeln!(out, "  … ещё {}", f.groups.len() - opts.max_entries);
    }
    for w in &f.warnings {
        let _ = writeln!(out, "⚠ {w}");
    }
    Ok(())
}

fn dump_sc2(data: &[u8], opts: &DumpOptions, out: &mut String) -> Result<(), String> {
    let f = sc2::parse(data).map_err(|e| e.to_string())?;
    let _ = writeln!(out, "SFV2 версия {}, узлов {}, тип файла {:?}", f.version, f.node_count, f.descriptor_file_type());
    if !f.version_tags.entries.is_empty() {
        let _ = writeln!(out, "Теги версий: {}", f.version_tags.entries.iter().map(|(k, v)| format!("{k}={}", v.short())).collect::<Vec<_>>().join(", "));
    }
    let scene = sc2::Scene::from_file(&f);
    let _ = writeln!(out, "Материалов: {}, сущностей: {}, прочих узлов данных: {}", scene.materials.len(), scene.entities.len(), scene.other_nodes.len());
    for id in scene.material_order.iter().take(opts.max_entries) {
        let m = &scene.materials[id];
        let tex = scene.material_textures(*id).iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(", ");
        let _ = writeln!(out, "  материал {:016X} «{}» fx={} {}", id, m.name, scene.material_fx(*id).unwrap_or("-"), tex);
    }
    let _ = writeln!(out, "Иерархия:");
    fn walk(s: &sc2::Scene, i: usize, depth: usize, out: &mut String, budget: &mut usize) {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        let e = &s.entities[i];
        let mut extra = String::new();
        if let Some(r) = &e.render {
            let lods: std::collections::BTreeSet<i32> = r.batches.iter().map(|b| b.lod_index).collect();
            let _ = write!(extra, " [{}: батчей {}, LOD {:?}]", r.class, r.batches.len(), lods);
        }
        let comps: Vec<&str> = e.component_names.iter().map(|c| c.as_str()).filter(|c| *c != "TransformComponent").collect();
        let _ = writeln!(out, "{}{}{extra} {{{}}}", "  ".repeat(depth + 1), e.name, comps.join(", "));
        for &c in &e.children {
            walk(s, c, depth + 1, out, budget);
        }
    }
    let mut budget = opts.max_entries * 4;
    for &r in &scene.roots {
        walk(&scene, r, 0, out, &mut budget);
    }
    if budget == 0 {
        let _ = writeln!(out, "  … (обрезано)");
    }
    for w in f.warnings.iter().chain(scene.warnings.iter()) {
        let _ = writeln!(out, "⚠ {w}");
    }
    if opts.full_tree {
        let _ = writeln!(out, "---- узлы данных");
        for n in &f.data_nodes {
            out.push_str(&n.to_tree_string(opts.depth, opts.max_entries));
        }
        let _ = writeln!(out, "---- иерархия (KeyedArchive)");
        for n in &f.hierarchy {
            out.push_str(&n.to_tree_string(opts.depth, opts.max_entries));
        }
    }
    Ok(())
}
