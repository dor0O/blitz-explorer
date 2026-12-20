//! Служебные проверки на всех файлах игры (только чтение). Не для пользователя.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use blitz_formats::{dvpl, model, picture, sc2, scg, texture, vfs, wwise};

use crate::cli::collect_files;
use crate::jobs::par_map;

fn roots() -> Vec<PathBuf> {
    let (d, p) = vfs::default_roots();
    d.into_iter().chain(p).collect()
}

fn files(suffixes: &[&str]) -> Vec<PathBuf> {
    let mut v = Vec::new();
    for r in roots() {
        for s in suffixes {
            collect_files(&r, s, &mut v);
        }
    }
    v
}

fn read_any(p: &Path) -> Vec<u8> {
    vfs::load(p).map(|l| l.data).unwrap_or_default()
}

fn report(stats: Vec<(BTreeMap<String, usize>, Vec<String>)>) {
    let mut total: BTreeMap<String, usize> = BTreeMap::new();
    let mut nw = 0;
    for (c, w) in &stats {
        for (k, v) in c {
            *total.entry(k.clone()).or_default() += v;
        }
        for x in w {
            if nw < 40 {
                println!("W {x}");
            }
            nw += 1;
        }
    }
    println!("предупреждений: {nw}");
    for (k, v) in &total {
        println!("{v:8} {k}");
    }
}

pub fn survey_footers() {
    let fs = files(&[".dvpl"]);
    let res = par_map(fs, |p| {
        use std::io::{Read, Seek, SeekFrom};
        let mut c = BTreeMap::new();
        let mut foot = [0u8; 20];
        let ok = std::fs::File::open(&p).and_then(|mut f| {
            f.seek(SeekFrom::End(-20))?;
            f.read_exact(&mut foot)
        });
        let k = match ok.ok().and_then(|_| dvpl::parse_footer(&foot).ok()) {
            Some(f) => f.compression.name(),
            None => "нет подписи".into(),
        };
        c.insert(k, 1);
        (c, vec![])
    });
    report(res);
}

/// Полностью распаковать каждый .dvpl (Data + packs) в памяти: ошибки и предупреждения.
pub fn survey_dvpl() {
    let fs = files(&[".dvpl"]);
    println!("файлов: {}", fs.len());
    let res = par_map(fs, |p| {
        let mut c = BTreeMap::new();
        let mut w = Vec::new();
        let k = match std::fs::read(&p) {
            Err(e) => {
                w.push(format!("{}: чтение: {e}", p.display()));
                "ошибка чтения".to_string()
            }
            Ok(raw) => match dvpl::decode(&raw) {
                Ok((_, info)) if info.all_ok() => format!("в порядке, {}", info.footer.compression.name()),
                Ok((_, info)) => {
                    w.push(format!("{}: {}", p.display(), info.warnings.join("; ")));
                    "с предупреждениями".into()
                }
                Err(e) => {
                    w.push(format!("{}: {e}", p.display()));
                    "ОШИБКА".into()
                }
            },
        };
        c.insert(k, 1);
        (c, w)
    });
    report(res);
}

pub fn survey_tex() {
    let fs = files(&[".dds.dvpl", ".pvr.dvpl", ".webp.dvpl", ".png.dvpl", ".dds", ".pvr"]);
    println!("файлов: {}", fs.len());
    let res = par_map(fs, |p| {
        let mut c = BTreeMap::new();
        let mut w = Vec::new();
        let d = read_any(&p);
        let name = p.to_string_lossy().to_string();
        let r: Result<(String, picture::RgbaImage), String> = if texture::is_dds(&d) || texture::is_pvr(&d) {
            texture::parse(&d).map_err(|e| e.to_string()).and_then(|t| {
                let s = t.surfaces.first().ok_or("нет поверхностей")?;
                for x in &t.warnings {
                    w.push(format!("{name}: {x}"));
                }
                picture::decode_surface(&d, &t, s).map(|i| (format!("{} {}", t.container, t.format.name()), i)).map_err(|e| format!("{} {}: {e}", t.container, t.format.name()))
            })
        } else {
            picture::decode_image(&d, &vfs::ext_of(&name)).map(|(i, m)| (m.kind.to_string(), i)).map_err(|e| e.to_string())
        };
        match r {
            Ok((k, img)) => {
                // Полностью прозрачная или пустая картинка — подозрительно.
                let all_zero = img.pixels.chunks_exact(4).all(|px| px[3] == 0);
                c.insert(format!("{k}{}", if all_zero { " (полностью прозрачная)" } else { "" }), 1);
            }
            Err(e) => {
                c.insert("ОШИБКА".into(), 1);
                w.push(format!("{name}: {e}"));
            }
        }
        (c, w)
    });
    report(res);
}

/// Сетка уменьшенных картинок для визуальной проверки: contact <out.png> <файлы…>
pub fn contact(args: &[String]) -> Result<(), String> {
    let (out, inputs) = args.split_first().ok_or("contact <out.png> <файлы…>")?;
    let cell = 256u32;
    let cols = 4u32;
    let mut cells: Vec<picture::RgbaImage> = Vec::new();
    for f in inputs {
        let p = Path::new(f);
        let l = vfs::load(p).map_err(|e| format!("{f}: {e}"))?;
        let name = p.to_string_lossy().to_string();
        let imgs: Vec<picture::RgbaImage> = match blitz_formats::dump::detect(&name, &l.data) {
            blitz_formats::dump::Kind::Texture => {
                let t = texture::parse(&l.data).map_err(|e| e.to_string())?;
                t.surfaces.iter().filter(|s| s.mip == 0).map(|s| picture::decode_surface(&l.data, &t, s)).collect::<Result<_, _>>().map_err(|e| format!("{f}: {e}"))?
            }
            blitz_formats::dump::Kind::Heightmap => vec![picture::parse_heightmap(&l.data).map_err(|e| e.to_string())?.to_image()],
            _ => vec![picture::decode_image(&l.data, &vfs::ext_of(&name)).map_err(|e| format!("{f}: {e}"))?.0],
        };
        cells.extend(imgs);
    }
    let rows = (cells.len() as u32).div_ceil(cols);
    let mut sheet = picture::RgbaImage::new(cols * cell, rows * cell);
    for (k, img) in cells.iter().enumerate() {
        let (cx, cy) = ((k as u32 % cols) * cell, (k as u32 / cols) * cell);
        let s = (cell as f32 - 8.0) / img.width.max(img.height) as f32;
        let (w, h) = (((img.width as f32 * s) as u32).max(1), ((img.height as f32 * s) as u32).max(1));
        for y in 0..cell {
            for x in 0..cell {
                let chk = if ((x / 16) + (y / 16)) % 2 == 0 { 70u8 } else { 100 };
                let mut c = [chk as f32, chk as f32, chk as f32];
                if x >= 4 && y >= 4 && x - 4 < w && y - 4 < h {
                    let sx = (((x - 4) as f32 / s) as u32).min(img.width - 1);
                    let sy = (((y - 4) as f32 / s) as u32).min(img.height - 1);
                    let p = img.pixel(sx, sy);
                    let a = p[3] as f32 / 255.0;
                    for i in 0..3 {
                        c[i] = c[i] * (1.0 - a) + p[i] as f32 * a;
                    }
                }
                let o = (((cy + y) * sheet.width + cx + x) * 4) as usize;
                sheet.pixels[o..o + 4].copy_from_slice(&[c[0] as u8, c[1] as u8, c[2] as u8, 255]);
            }
        }
    }
    std::fs::write(out, sheet.to_png()?).map_err(|e| e.to_string())?;
    println!("{} картинок → {out}", cells.len());
    Ok(())
}

/// Файлы карт: Data/3d/Maps/<имя>/<имя>.sc2 (и то же в packs).
pub fn map_scene_files() -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = files(&[".sc2.dvpl", ".sc2"])
        .into_iter()
        .filter(|p| {
            let low = p.to_string_lossy().to_lowercase().replace('/', "\\");
            let file = p.file_name().map(|f| f.to_string_lossy().to_lowercase()).unwrap_or_default();
            let stem = file.trim_end_matches(".dvpl").trim_end_matches(".sc2").to_string();
            let dir = p.parent().and_then(|d| d.file_name()).map(|d| d.to_string_lossy().to_lowercase()).unwrap_or_default();
            low.contains("\\3d\\maps\\") && stem == dir
        })
        .collect();
    out.sort();
    out
}

/// Сценарии карт: какие события и действия встречаются и на что они направлены.
pub fn survey_scenes(args: &[String]) -> Result<(), String> {
    use blitz_formats::scenario::Scenario;
    let only = args.first().map(|s| s.to_lowercase());
    let fs: Vec<PathBuf> = map_scene_files().into_iter().filter(|p| only.as_ref().is_none_or(|o| p.to_string_lossy().to_lowercase().contains(o))).collect();
    println!("карт: {}", fs.len());
    let res = par_map(fs, |p| {
        let mut c: BTreeMap<String, usize> = BTreeMap::new();
        let mut lines: Vec<String> = Vec::new();
        let name = p.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
        let d = read_any(&p);
        let f = match sc2::parse(&d) {
            Ok(f) => f,
            Err(e) => return (c, vec![format!("{name}: {e}")]),
        };
        let scene = sc2::Scene::from_file(&f);
        let sc = Scenario::from_scene(&scene);
        let sig = |i: usize| -> String {
            let e = &sc.entities[i];
            let mut s = Vec::new();
            if e.particles.is_some() {
                s.push("эффект".to_string());
            }
            if !e.sounds.is_empty() {
                s.push("звук".into());
            }
            if e.animation.is_some() {
                s.push("анимация".into());
            }
            if e.motion.is_some() {
                s.push("скелет".into());
            }
            if e.switcher.is_some() {
                s.push("переключатель".into());
            }
            if let Some(col) = e.collision {
                s.push(format!("столкн{}", col.kind));
            }
            if scene.entities[i].render.is_some() {
                s.push("сетка".into());
            }
            if e.speedtree {
                s.push("дерево".into());
            }
            if s.is_empty() {
                "пусто".into()
            } else {
                s.join("+")
            }
        };
        let mut state_of = vec![None; scene.entities.len()];
        for e in &sc.entities {
            if let Some(sw) = &e.switcher {
                for (k, n) in sw.nodes.iter().enumerate() {
                    if let Some(n) = n {
                        state_of[*n] = Some(k);
                    }
                }
            }
        }
        let mut animated = BTreeMap::new();
        for (i, e) in sc.entities.iter().enumerate() {
            for a in &e.actions {
                let tgt = a.target_entity.map(sig).unwrap_or_else(|| "НЕ НАЙДЕНА".into());
                *c.entry(format!("действие: событие {:2} тип {:2} → {tgt}", a.event, a.kind)).or_default() += 1;
                if !a.user_event.is_empty() {
                    *c.entry(format!("действие: событие {:2} тип {:2} userEvent «{}»", a.event, a.kind, a.user_event)).or_default() += 1;
                }
                if !a.event_to_trigger.is_empty() {
                    *c.entry(format!("действие: событие {:2} тип {:2} eventToTrigger «{}»", a.event, a.kind, a.event_to_trigger)).or_default() += 1;
                }
                if a.event == 11 || a.kind == 9 {
                    *c.entry(format!("действие: событие {:2} тип {:2} stateActivated {} switchIndex {}", a.event, a.kind, a.state_activated, a.switch_index)).or_default() += 1;
                }
                if a.target != blitz_formats::scenario::SELF_TARGET {
                    let rel = match a.target_entity {
                        Some(t) if t == i => "сама",
                        Some(t) if scene.entities[i].children.contains(&t) => "ребёнок",
                        Some(t) if scene.entities[i].parent == Some(t) => "родитель",
                        Some(_) => "другая",
                        None => "не найдена",
                    };
                    *c.entry(format!("цель по имени: {rel}")).or_default() += 1;
                }
                if a.event == 1 {
                    *c.entry(format!("задержка при старте: {}", if a.delay == 0.0 { "0".to_string() } else if a.delay < 5.0 { "<5 c".into() } else if a.delay < 30.0 { "5–30 c".into() } else { "≥30 c".into() })).or_default() += 1;
                }
            }
            if let Some(an) = e.animation {
                let data = sc.animations.get(&an.data);
                *c.entry(format!("анимация: повторов {}, масштаб {}, данные {}", an.repeats as i64, an.time_scale, if data.is_some() { "есть" } else { "НЕТ" })).or_default() += 1;
                let base = scene.entities[i].name.trim_end_matches(".sc2").trim_end_matches(|ch: char| ch.is_ascii_digit()).to_string();
                *animated.entry(base).or_insert(0usize) += 1;
                if let Some(dt) = data {
                    *c.entry(format!("анимация: длительность {}", if dt.duration < 5.0 { "<5 c" } else if dt.duration < 30.0 { "5–30 c" } else { "≥30 c" })).or_default() += 1;
                }
            }
            if let Some(sw) = &e.switcher {
                *c.entry(format!("переключатель: состояний {}, активное {}, найдено {}", sw.states.len(), sw.active, sw.nodes.iter().filter(|n| n.is_some()).count())).or_default() += 1;
                for (k, n) in sw.nodes.iter().enumerate() {
                    let what = n.map(|n| sc.entities[n].collision.map(|cl| format!("столкн{} здоровье {}", cl.kind, cl.health)).unwrap_or_else(|| sig(n))).unwrap_or_else(|| "НЕ НАЙДЕНО".into());
                    *c.entry(format!("переключатель: состояние {k}: {what}")).or_default() += 1;
                }
            }
            if let Some(col) = e.collision {
                let st = state_of[i].map(|k| format!(" (состояние {k})")).unwrap_or_default();
                *c.entry(format!("столкновение: тип {:2} падение {}{}{}", col.kind, col.falling, if e.speedtree { " дерево" } else { "" }, st)).or_default() += 1;
                if state_of[i].is_none() && col.kind != 6 && col.kind != 10 {
                    let base = scene.entities[i].name.trim_end_matches(".sc2").trim_end_matches(|ch: char| ch.is_ascii_digit() || ch == '_').to_string();
                    let ev: Vec<&str> = e.actions.iter().filter(|a| !a.user_event.is_empty()).map(|a| a.user_event.as_str()).collect::<std::collections::BTreeSet<_>>().into_iter().collect();
                    *c.entry(format!("пример: тип {:2} падение {} здоровье {:3} — {base} [{}]", col.kind, col.falling, col.health, ev.join(","))).or_default() += 1;
                }
            }
            if let Some(m) = &e.motion {
                *c.entry(format!("скелет: {} (скорость {}, повторов {})", m.file, m.rate, m.repeats)).or_default() += 1;
                let ev: std::collections::BTreeSet<String> = e.actions.iter().map(|a| format!("{}→{}", a.event, a.kind)).collect();
                let started_by: std::collections::BTreeSet<String> = sc
                    .entities
                    .iter()
                    .flat_map(|o| o.actions.iter())
                    .filter(|a| a.target_entity == Some(i) && (a.kind == 6 || a.kind == 7))
                    .map(|a| format!("{}:{}{}", a.event, a.kind, if a.stop_after_repeats >= 0 { format!(" stopAfter {}", a.stop_after_repeats) } else { String::new() }))
                    .collect();
                *c.entry(format!(
                    "скелет-семантика: повторов {}, перемотка {}, свои действия [{}], запуск [{}]",
                    m.repeats,
                    m.rewind,
                    ev.into_iter().collect::<Vec<_>>().join(" "),
                    started_by.into_iter().collect::<Vec<_>>().join(" ")
                ))
                .or_default() += 1;
            }
        }
        let anim_names: Vec<String> = animated.iter().map(|(k, v)| format!("{k}×{v}")).collect();
        lines.push(format!(
            "{name}: действий {}, анимаций {} [{}], переключателей {}, скелетных {}",
            sc.entities.iter().map(|e| e.actions.len()).sum::<usize>(),
            sc.entities.iter().filter(|e| e.animation.is_some()).count(),
            anim_names.join(", "),
            sc.entities.iter().filter(|e| e.switcher.is_some()).count(),
            sc.entities.iter().filter(|e| e.motion.is_some()).count()
        ));
        for w in sc.warnings.iter().take(3) {
            lines.push(format!("  ⚠ {w}"));
        }
        (c, lines)
    });
    let mut total: BTreeMap<String, usize> = BTreeMap::new();
    for (c, lines) in &res {
        for l in lines {
            println!("{l}");
        }
        for (k, v) in c {
            *total.entry(k.clone()).or_default() += v;
        }
    }
    println!();
    for (k, v) in &total {
        println!("{v:7}  {k}");
    }
    Ok(())
}

/// survey-anim [часть имени карты]: все файлы .anim игры — разбираются ли и какие
/// каналы бывают; затем скелеты карт — находит ли каждая кость свою дорожку и
/// совпадает ли поза в начале анимации с позой привязки.
pub fn survey_anim(args: &[String]) -> Result<(), String> {
    use blitz_formats::anim;
    use blitz_formats::scenario::Scenario;
    let fs = files(&[".anim.dvpl", ".anim"]);
    println!("файлов .anim: {}", fs.len());
    let res = par_map(fs, |p| {
        let d = read_any(&p);
        let name = p.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
        match anim::parse(&d) {
            Ok(c) => {
                let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
                for t in &c.tracks {
                    for ch in &t.channels {
                        *kinds.entry(format!("цель {} размерность {} интерполяция {}", ch.target, ch.dim, ch.interp)).or_default() += 1;
                    }
                }
                for (m, _) in &c.markers {
                    *kinds.entry(format!("метка «{m}»")).or_default() += 1;
                }
                let mut warn: Vec<String> = c.warnings.iter().map(|w| format!("{name}: {w}")).collect();
                for t in &c.tracks {
                    for ch in &t.channels {
                        let bad: Vec<(usize, f32)> = ch.values.iter().enumerate().filter(|(_, v)| !v.is_finite()).map(|(i, v)| (i, *v)).take(6).collect();
                        if !bad.is_empty() || ch.times.iter().any(|v| !v.is_finite()) {
                            let nbad = ch.values.iter().filter(|v| !v.is_finite()).count();
                            let key = bad.first().map(|b| b.0 / ch.dim).unwrap_or(0);
                            let vals: Vec<String> = ch.values[key * ch.dim..((key + 2) * ch.dim).min(ch.values.len())].iter().map(|x| format!("{x}")).collect();
                            warn.push(format!(
                                "{name}: кость «{}» цель {} размерность {}: не числа {nbad} из {} (ключ {key} из {}): {}",
                                t.name,
                                ch.target,
                                ch.dim,
                                ch.values.len(),
                                ch.times.len(),
                                vals.join(" ")
                            ));
                        }
                        if let Some(i) = ch.times.windows(2).position(|w| w[1] < w[0]) {
                            let around: Vec<String> = ch.times[i.saturating_sub(3)..(i + 5).min(ch.times.len())].iter().map(|x| format!("{x:.4}")).collect();
                            warn.push(format!(
                                "{name}: кость «{}» цель {}: время назад на ключе {} из {} (длительность {:.3}): {}",
                                t.name,
                                ch.target,
                                i + 1,
                                ch.times.len(),
                                c.duration,
                                around.join(" ")
                            ));
                        }
                    }
                }
                (kinds, warn, c.tracks.len(), c.key_count(), true)
            }
            Err(e) => (BTreeMap::new(), vec![format!("{name}: НЕ РАЗОБРАН: {e}")], 0, 0, false),
        }
    });
    let mut total: BTreeMap<String, usize> = BTreeMap::new();
    let (mut ok, mut tracks, mut keys) = (0, 0, 0);
    for (k, w, t, n, good) in &res {
        for (a, b) in k {
            *total.entry(a.clone()).or_default() += b;
        }
        for x in w.iter().take(3) {
            println!("  ⚠ {x}");
        }
        ok += *good as usize;
        tracks += t;
        keys += n;
    }
    println!("разобрано {ok} из {}, костей {tracks}, ключей {keys}", res.len());
    for (k, v) in &total {
        println!("{v:7}  {k}");
    }
    // Скелеты на картах.
    let only = args.first().map(|s| s.to_lowercase());
    let maps: Vec<PathBuf> = map_scene_files().into_iter().filter(|p| only.as_ref().is_none_or(|o| p.to_string_lossy().to_lowercase().contains(o))).collect();
    let lines = par_map(maps, |p| {
        let mut out = Vec::new();
        let name = p.file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default();
        let Ok(f) = sc2::parse(&read_any(&p)) else { return out };
        let scene = sc2::Scene::from_file(&f);
        let sc = Scenario::from_scene(&scene);
        let res = crate::render3d::disk_resolver_for(&p);
        let mut seen = std::collections::BTreeSet::new();
        for (i, e) in sc.entities.iter().enumerate() {
            let (Some(m), Some(sk)) = (&e.motion, &e.skeleton) else {
                if e.motion.is_some() {
                    out.push(format!("{name}: «{}» — анимация без скелета", scene.entities[i].name));
                }
                continue;
            };
            if !seen.insert((m.file.clone(), sk.joints.len())) {
                continue;
            }
            let Some((_, bytes)) = crate::scene3d::Resolver::load(&res, &m.file, false) else {
                out.push(format!("{name}: {} — файл не найден", m.file));
                continue;
            };
            let Ok(clip) = anim::parse(&bytes) else {
                out.push(format!("{name}: {} — не разобран", m.file));
                continue;
            };
            let bind = sk.bind_clip(&clip);
            let bound = bind.iter().filter(|b| b.is_some()).count();
            let lost: Vec<&str> = sk.joints.iter().zip(&bind).filter(|(_, b)| b.is_none()).map(|(j, _)| j.name.as_str()).take(4).collect();
            let err = |a: &[f32; 16], b: &[f32; 16]| (0..16).map(|k| (a[k] - b[k]).abs()).fold(0f32, f32::max);
            // Как записана поза привязки: в пространстве модели (bind · invBind = I)
            // или относительно родителя (цепочка родителей · invBind = I).
            let e_model = sk.joints.iter().map(|j| err(&sc2::mat_mul(&j.bind, &j.inv_bind), &sc2::IDENTITY)).fold(0f32, f32::max);
            let e_chain = sk.joints.iter().map(|j| err(&sc2::mat_mul(&j.bind_model, &j.inv_bind), &sc2::IDENTITY)).fold(0f32, f32::max);
            let p0 = sk.pose_at(&clip, &bind, 0.0);
            // Насколько кожа в начале анимации отходит от того, как лежит в файле.
            let e_t0 = p0.skin.iter().map(|m| err(m, &sc2::IDENTITY)).fold(0f32, f32::max);
            let mut moved = 0f32;
            for k in 1..=16 {
                let p = sk.pose_at(&clip, &bind, clip.duration * k as f32 / 16.0);
                for (a, b) in p0.joints.iter().zip(&p.joints) {
                    moved = moved.max(((a[12] - b[12]).powi(2) + (a[13] - b[13]).powi(2) + (a[14] - b[14]).powi(2)).sqrt());
                }
            }
            if args.iter().any(|a| a == "--joints") {
                for (j, jt) in sk.joints.iter().enumerate() {
                    let tr = bind[j].and_then(|k| clip.tracks.get(k)).map(|t| t.sample(0.0, &jt.rest));
                    let chans: String = bind[j].and_then(|k| clip.tracks.get(k)).map(|t| t.channels.iter().map(|c| format!("{}:{}", c.target, c.keys())).collect::<Vec<_>>().join(",")).unwrap_or_default();
                    let f3 = |v: [f32; 3]| format!("({:.3}, {:.3}, {:.3})", v[0], v[1], v[2]);
                    let q4 = |q: [f32; 4]| q.map(|x| (x * 1000.0).round() / 1000.0);
                    out.push(format!(
                        "    [{j}] {} родитель {:?}: привязка T {} q {:?} s {}; в модели T {}; дорожка в 0 с T {} q {:?} s {} [{chans}]; поза в 0 с T {}",
                        jt.name,
                        jt.parent,
                        f3(jt.rest.t),
                        q4(jt.rest.q),
                        f3(jt.rest.s),
                        f3([jt.bind_model[12], jt.bind_model[13], jt.bind_model[14]]),
                        tr.map(|t| f3(t.t)).unwrap_or_default(),
                        tr.map(|t| q4(t.q)).unwrap_or_default(),
                        tr.map(|t| f3(t.s)).unwrap_or_default(),
                        f3([p0.joints[j][12], p0.joints[j][13], p0.joints[j][14]])
                    ));
                }
            }
            out.push(format!(
                "{name}: {} — костей {}, с дорожкой {bound}{}, {:.2} с; привязка·обратная: как модель {e_model:.4}, цепочкой {e_chain:.4}; кожа в 0 с отходит до {e_t0:.3}; кости ходят до {moved:.2} м",
                m.file,
                sk.joints.len(),
                if lost.is_empty() { String::new() } else { format!(" (без: {})", lost.join(", ")) },
                clip.duration
            ));
        }
        out
    });
    for l in lines.iter().flatten() {
        println!("{l}");
    }
    Ok(())
}

/// skel-dump <файл.sc2> [часть имени] [--max N]: компоненты узлов со скелетом, скелетной
/// анимацией или скин-сеткой — для разбора формата по настоящим файлам.
pub fn skel_dump(args: &[String]) -> Result<(), String> {
    let path = args.first().ok_or("укажите файл .sc2")?;
    let filter = args.get(1).filter(|s| !s.starts_with("--")).map(|s| s.to_lowercase());
    let max: usize = args.iter().position(|a| a == "--max").and_then(|i| args.get(i + 1)).and_then(|s| s.parse().ok()).unwrap_or(3);
    let depth: usize = args.iter().position(|a| a == "--depth").and_then(|i| args.get(i + 1)).and_then(|s| s.parse().ok()).unwrap_or(6);
    let d = read_any(Path::new(path));
    let f = sc2::parse(&d).map_err(|e| e.to_string())?;
    let scene = sc2::Scene::from_file(&f);
    // Геометрия рядом: <имя>.scg(.dvpl).
    let scg_path = PathBuf::from(path.replace(".sc2.dvpl", ".scg.dvpl").replace(".sc2", ".scg"));
    let geo = scg::parse(&read_any(&scg_path)).ok();
    let mut shown = 0;
    for (i, e) in scene.entities.iter().enumerate() {
        let skinned = e.render.as_ref().is_some_and(|r| r.class.to_lowercase().contains("skin"));
        let interesting = skinned || e.component_names.iter().any(|c| c.contains("Skeleton") || c.contains("Motion"));
        if !interesting || filter.as_ref().is_some_and(|fl| !e.name.to_lowercase().contains(fl)) {
            continue;
        }
        shown += 1;
        if shown > max {
            println!("… дальше не показываю (--max {max})");
            break;
        }
        let path: Vec<String> = {
            let mut v = Vec::new();
            let mut cur = Some(i);
            while let Some(c) = cur {
                v.push(scene.entities[c].name.clone());
                cur = scene.entities[c].parent;
            }
            v.reverse();
            v
        };
        println!("=== #{i} {} | компоненты: {}", path.join(" / "), e.component_names.join(", "));
        if let Some(comps) = e.archive.get_archive("components") {
            for (_, v) in comps.indexed() {
                let Some(c) = v.as_archive() else { continue };
                let tn = c.get_str("comp.typename").unwrap_or("?");
                if tn == "TransformComponent" {
                    continue;
                }
                println!("--- {tn}");
                print!("{}", c.to_tree_string(depth, 48));
            }
        }
        // Вершины скин-сеток: формат и первые значения костей и весов.
        if let (Some(ro), Some(g)) = (&e.render, &geo) {
            for (bi, b) in ro.batches.iter().enumerate() {
                let Some(pg) = g.find(b.datasource) else { continue };
                let fmt = pg.vertex_format;
                println!(
                    "  батч {bi}: группа {:X}, вершин {}, формат 0x{fmt:X} = {}, упаковка {}",
                    b.datasource,
                    pg.vertex_count,
                    scg::format_names(fmt),
                    pg.packing
                );
                let stride = scg::vertex_stride(fmt);
                let lay = scg::layout(fmt);
                for (a, o) in lay.iter().filter(|(a, _)| a.name.to_lowercase().contains("joint")) {
                    let mut vals = Vec::new();
                    let mut seen = std::collections::BTreeMap::new();
                    for vi in 0..(pg.vertex_count as usize).min(pg.vertices.len() / stride.max(1)) {
                        let bytes = &pg.vertices[vi * stride + o..vi * stride + o + a.size];
                        let fl: Vec<String> = bytes.chunks_exact(4).map(|c| format!("{}", f32::from_le_bytes(c.try_into().unwrap()))).collect();
                        let raw: Vec<String> = bytes.iter().map(|x| format!("{x:02X}")).collect();
                        *seen.entry(fl.join(",")).or_insert(0usize) += 1;
                        if vi < 4 {
                            vals.push(format!("    [{vi}] как float: {} | байты: {}", fl.join(", "), raw.join(" ")));
                        }
                    }
                    println!("   {} (+{o}, {} байт):", a.name, a.size);
                    for v in vals {
                        println!("{v}");
                    }
                    let top: Vec<String> = seen.iter().take(8).map(|(k, n)| format!("({k})×{n}")).collect();
                    println!("    разных значений {}: {}", seen.len(), top.join(" "));
                }
            }
        }
    }
    if shown == 0 {
        println!("узлов со скелетом нет");
    }
    Ok(())
}

/// Самые крупные части сцены (для поиска служебных объектов): scene-parts <файл.sc2> [N]
/// pivot-stats <файл.scg>: вершины с опорной точкой (листья SpeedTree) — смещения от опоры и w.
pub fn pivot_stats(args: &[String]) -> Result<(), String> {
    use blitz_formats::scg::{evf, layout, vertex_stride};
    let path = Path::new(args.first().ok_or("pivot-stats <файл.scg>")?);
    let f = scg::parse(&read_any(path)).map_err(|e| e.to_string())?;
    let rd = |b: &[u8], o: usize| f32::from_le_bytes(b[o..o + 4].try_into().unwrap());
    for g in &f.groups {
        let pflag = if g.vertex_format & evf::PIVOT4 != 0 { evf::PIVOT4 } else if g.vertex_format & evf::PIVOT_DEPRECATED != 0 { evf::PIVOT_DEPRECATED } else { continue };
        let stride = vertex_stride(g.vertex_format);
        let lay = layout(g.vertex_format);
        let off = |fl: u32| lay.iter().find(|(a, _)| a.flag == fl).map(|(_, o)| *o).unwrap();
        let (po, pv) = (off(evf::VERTEX), off(pflag));
        let n = (g.vertices.len() / stride).min(g.vertex_count as usize);
        let v = &g.vertices[..];
        let mut mn = [f32::MAX; 3];
        let mut mx = [f32::MIN; 3];
        let mut ws: Vec<f32> = Vec::new();
        for i in 0..n {
            let b = i * stride;
            for k in 0..3 {
                let d = rd(v, b + po + 4 * k) - rd(v, b + pv + 4 * k);
                mn[k] = mn[k].min(d);
                mx[k] = mx[k].max(d);
            }
            if pflag == evf::PIVOT4 {
                let w = rd(v, b + pv + 12);
                if !ws.iter().any(|x| (x - w).abs() < 1e-6) && ws.len() < 8 {
                    ws.push(w);
                }
            }
        }
        println!("{:016X}: вершин {n}, смещение от опоры x {:.2}…{:.2}, y {:.2}…{:.2}, z {:.2}…{:.2}, w {:?}", g.id, mn[0], mx[0], mn[1], mx[1], mn[2], mx[2], ws);
        for i in 0..n.min(4) {
            let b = i * stride;
            let p = [rd(v, b + po), rd(v, b + po + 4), rd(v, b + po + 8)];
            let q = [rd(v, b + pv), rd(v, b + pv + 4), rd(v, b + pv + 8)];
            println!("    позиция ({:.2}, {:.2}, {:.2}), опора ({:.2}, {:.2}, {:.2})", p[0], p[1], p[2], q[0], q[1], q[2]);
        }
    }
    Ok(())
}

pub fn scene_parts(args: &[String]) -> Result<(), String> {
    let path = Path::new(args.first().ok_or("scene-parts <файл.sc2> [N]")?);
    let n: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(25);
    let data = read_any(path);
    let f = sc2::parse(&data).map_err(|e| e.to_string())?;
    let scene = sc2::Scene::from_file(&f);
    let res = crate::render3d::disk_resolver_for(path);
    let stem = crate::scene3d::bare_name(&path.to_string_lossy());
    let stem = stem.trim_end_matches(".sc2");
    use crate::scene3d::Resolver;
    let scg = res.load(&format!("{stem}.scg"), false).and_then(|(_, b)| scg::parse(&b).ok());
    let m = model::Model::build(&scene, scg.as_ref());
    let mut rows: Vec<(f32, usize)> = Vec::new();
    for (i, p) in m.parts.iter().enumerate() {
        if !m.part_active(p, 0, 0) {
            continue;
        }
        let md = &m.meshes[p.mesh];
        let w = m.part_world(p);
        let a = model::transform_point(&w, md.aabb_min);
        let b = model::transform_point(&w, md.aabb_max);
        let d = ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
        rows.push((d, i));
    }
    rows.sort_by(|x, y| y.0.total_cmp(&x.0));
    for (d, i) in rows.into_iter().take(n) {
        let p = &m.parts[i];
        let mat = &m.materials[p.material];
        let mut path_names = vec![m.nodes[p.node].name.clone()];
        let mut cur = m.nodes[p.node].parent;
        while let Some(c) = cur {
            path_names.push(m.nodes[c].name.clone());
            cur = m.nodes[c].parent;
        }
        path_names.reverse();
        println!(
            "{d:8.1} м  {}  класс={} lod={} sw={} скрыт={} мат=«{}» fx={} альбедо={:?} верш={} отсеч={} смеш={}",
            path_names.join("/"),
            p.class,
            p.lod,
            p.switch,
            p.hidden_in_file,
            mat.name,
            mat.fx,
            mat.albedo,
            m.meshes[p.mesh].positions.len(),
            mat.alpha_test,
            mat.alpha_blend
        );
    }
    Ok(())
}

/// Какая ориентация карты высот совпадает с высотами объектов: terrain-fit <карта.sc2>
pub fn terrain_fit(args: &[String]) -> Result<(), String> {
    let path = Path::new(args.first().ok_or("terrain-fit <карта.sc2>")?);
    let data = read_any(path);
    let f = sc2::parse(&data).map_err(|e| e.to_string())?;
    let scene = sc2::Scene::from_file(&f);
    let res = crate::render3d::disk_resolver_for(path);
    use crate::scene3d::Resolver;
    let stem = crate::scene3d::bare_name(&path.to_string_lossy());
    let scg = res.load(&format!("{}.scg", stem.trim_end_matches(".sc2")), false).and_then(|(_, b)| scg::parse(&b).ok());
    let m = model::Model::build(&scene, scg.as_ref());
    let l = m.landscape.clone().ok_or("в сцене нет ландшафта")?;
    let (_, hb) = res.load(&l.heightmap, false).ok_or("нет карты высот")?;
    let hm = picture::parse_heightmap(&hb).map_err(|e| e.to_string())?;
    let s = hm.size as usize;
    let (mn, mx) = (l.bbox_min, l.bbox_max);
    let sample = |u: f32, v: f32| -> f32 {
        let (x, y) = (u.clamp(0.0, 1.0) * (s - 1) as f32, v.clamp(0.0, 1.0) * (s - 1) as f32);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(s - 1), (y0 + 1).min(s - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let h = |a: usize, b: usize| hm.heights[b * s + a] as f32;
        let top = h(x0, y0) * (1.0 - fx) + h(x1, y0) * fx;
        let bot = h(x0, y1) * (1.0 - fx) + h(x1, y1) * fx;
        mn[2] + (top * (1.0 - fy) + bot * fy) / 65535.0 * (mx[2] - mn[2])
    };
    // Точки: начала узлов с геометрией внутри границ ландшафта.
    let mut pts = Vec::new();
    for n in &m.nodes {
        if n.parts.is_empty() || n.name.to_ascii_lowercase().contains("mountain") {
            continue;
        }
        let p = [n.world[12], n.world[13], n.world[14]];
        if p[0] > mn[0] && p[0] < mx[0] && p[1] > mn[1] && p[1] < mx[1] {
            pts.push(p);
        }
    }
    println!("ландшафт {}×{}, габариты {:?}…{:?}, точек {}", s, s, mn, mx, pts.len());
    let names = ["u,v", "u,1-v", "1-u,v", "1-u,1-v", "v,u", "v,1-u", "1-v,u", "1-v,1-u"];
    for (k, name) in names.iter().enumerate() {
        let mut err: Vec<f32> = pts
            .iter()
            .map(|p| {
                let u = (p[0] - mn[0]) / (mx[0] - mn[0]);
                let v = (p[1] - mn[1]) / (mx[1] - mn[1]);
                let (a, b) = match k {
                    0 => (u, v),
                    1 => (u, 1.0 - v),
                    2 => (1.0 - u, v),
                    3 => (1.0 - u, 1.0 - v),
                    4 => (v, u),
                    5 => (v, 1.0 - u),
                    6 => (1.0 - v, u),
                    _ => (1.0 - v, 1.0 - u),
                };
                (p[2] - sample(a, b)).abs()
            })
            .collect();
        err.sort_by(|a, b| a.total_cmp(b));
        let q = |f: f32| err.get(((err.len() as f32 - 1.0) * f) as usize).copied().unwrap_or(f32::NAN);
        println!("{name:>8}: медиана {:.2} м, 25% {:.2} м, 75% {:.2} м", q(0.5), q(0.25), q(0.75));
    }
    Ok(())
}

/// Найти несколько текстур, у которых название формата содержит строку.
pub fn find_tex(pat: &str) {
    let fs = files(&[".dds.dvpl", ".pvr.dvpl"]);
    let pat = pat.to_lowercase();
    let res = par_map(fs, |p| {
        let (head, _) = dvpl::read_prefix(&p, 4096).ok()?;
        let t = texture::parse(&head).ok()?;
        let key = format!("{} {} cube={} {}x{} mips={}", t.container, t.format.name(), t.is_cube, t.width, t.height, t.mips);
        key.to_lowercase().contains(&pat).then(|| format!("{key}  {}", p.display()))
    });
    for r in res.into_iter().flatten().take(8) {
        println!("{r}");
    }
}

pub fn survey_models() {
    let fs = files(&[".sc2.dvpl", ".sc2"]);
    println!("сцен: {}", fs.len());
    let res = par_map(fs, |p| {
        let mut c = BTreeMap::new();
        let mut w = Vec::new();
        let name = p.to_string_lossy().to_string();
        let d = read_any(&p);
        let f = match sc2::parse(&d) {
            Ok(f) => f,
            Err(e) => {
                w.push(format!("{name}: {e}"));
                return (c, w);
            }
        };
        let scene = sc2::Scene::from_file(&f);
        let scg_path = PathBuf::from(name.replace(".sc2", ".scg"));
        let g = scg_path.exists().then(|| scg::parse(&read_any(&scg_path)).ok()).flatten();
        let m = model::Model::build(&scene, g.as_ref());
        for x in &m.warnings {
            w.push(format!("{name}: {x}"));
        }
        c.insert(format!("частей>0: {}", !m.parts.is_empty()), 1);
        c.insert(format!("max LOD {}", m.max_lod), 1);
        let no_albedo = m.materials.iter().filter(|x| x.albedo.is_none()).count();
        if no_albedo > 0 {
            c.insert("материалы без albedo".into(), no_albedo);
            for x in m.materials.iter().filter(|x| x.albedo.is_none()).take(1) {
                c.insert(format!("без albedo: fx={} слоты={:?}", x.fx, x.textures.iter().map(|t| t.0.as_str()).collect::<Vec<_>>()), 1);
            }
        }
        let hidden = m.parts.iter().filter(|x| x.hidden_in_file).count();
        if hidden > 0 {
            c.insert("частей скрыто флагом".into(), hidden);
        }
        (c, w)
    });
    report(res);
}

/// Сколько звуков получают имя из SoundbanksInfo.json и есть ли полная версия
/// «предзагруженных» (обрезанных) звуков банка в соседнем пакете .pck.
pub fn survey_sound_names() {
    let json = files(&["soundbanksinfo.json.dvpl", "soundbanksinfo.json"]);
    let names = json.first().map(|p| wwise::soundbank_names(&read_any(p)).unwrap_or_default()).unwrap_or_default();
    println!("файл имён: {:?}, имён: {}", json.first(), names.len());
    let fs = files(&[".bnk.dvpl", ".pck.dvpl"]);
    let res = par_map(fs, |p| {
        let mut c: BTreeMap<String, usize> = BTreeMap::new();
        let mut w = Vec::new();
        let mut add = |k: &str| *c.entry(k.to_string()).or_default() += 1;
        let d = read_any(&p);
        let name = p.to_string_lossy().to_string();
        if wwise::is_bnk(&d) {
            let Ok(b) = wwise::parse_bnk(&d) else { return (c, w) };
            add(if names.contains_key(&(b.bank_id as u64)) { "банк .bnk: имя найдено" } else { "банк .bnk: имени нет" });
            let pck_path = PathBuf::from(name.replace(".bnk.dvpl", ".pck.dvpl"));
            let pck_ids: std::collections::HashSet<u64> = if pck_path.is_file() {
                wwise::parse_pck(&read_any(&pck_path)).map(|p| p.entries.iter().map(|e| e.id).collect()).unwrap_or_default()
            } else {
                Default::default()
            };
            let mut unnamed = 0;
            for e in &b.wems {
                let info = wwise::parse_wem(&d[e.offset..e.offset + e.size]).ok();
                if names.contains_key(&e.id) {
                    add("звук в .bnk: с именем");
                } else {
                    add("звук в .bnk: без имени");
                    unnamed += 1;
                }
                if info.as_ref().is_some_and(|i| i.truncated) {
                    add("звук в .bnk: только начало");
                    if pck_ids.contains(&e.id) {
                        add("  начало: полный звук есть в соседнем .pck");
                    } else {
                        add("  начало: в соседнем .pck не найден");
                        w.push(format!("{name} #{}: полной версии нет в {}", e.id, pck_path.display()));
                    }
                    if names.get(&e.id).is_some_and(|n| n.prefetch) {
                        add("  начало: и в JSON отмечено PrefetchSize");
                    }
                }
            }
            if unnamed > 0 {
                w.push(format!("{name}: без имени {unnamed} из {}", b.wems.len()));
            }
        } else if wwise::is_pck(&d) {
            let Ok(pk) = wwise::parse_pck(&d) else { return (c, w) };
            for e in &pk.entries {
                if e.kind == "bnk" {
                    add("банк в .pck");
                    if let Ok(b) = wwise::parse_bnk(&d[e.offset..e.offset + e.size]) {
                        for x in &b.wems {
                            add(if names.contains_key(&x.id) { "звук банка в .pck: с именем" } else { "звук банка в .pck: без имени" });
                        }
                    }
                } else {
                    add(if names.contains_key(&e.id) { "поток в .pck: с именем" } else { "поток в .pck: без имени" });
                    if wwise::parse_wem(&d[e.offset..e.offset + e.size]).is_ok_and(|i| i.truncated) {
                        add("поток в .pck: обрезан (!)");
                    }
                }
            }
        }
        (c, w)
    });
    report(res);
}

pub fn survey_audio() {
    let fs = files(&[".bnk.dvpl", ".pck.dvpl", ".bnk", ".pck"]);
    println!("файлов: {}", fs.len());
    let res = par_map(fs, |p| {
        let mut c = BTreeMap::new();
        let mut w = Vec::new();
        let name = p.to_string_lossy().to_string();
        let d = read_any(&p);
        let entries = if wwise::is_bnk(&d) {
            wwise::parse_bnk(&d).map(|b| b.wems)
        } else {
            wwise::parse_pck(&d).map(|p| p.entries)
        };
        let entries = match entries {
            Ok(e) => e,
            Err(e) => {
                w.push(format!("{name}: {e}"));
                return (c, w);
            }
        };
        for e in entries.iter().filter(|e| e.kind == "wem").take(6) {
            let body = &d[e.offset..e.offset + e.size];
            match wwise::decode_wem(body) {
                Ok(pcm) => {
                    *c.entry("декодировано".to_string()).or_default() += 1;
                    if pcm.samples.is_empty() {
                        *c.entry("пустой звук".to_string()).or_default() += 1;
                    }
                }
                Err(err) => {
                    *c.entry("ошибка декодирования".to_string()).or_default() += 1;
                    w.push(format!("{name} #{}: {err}", e.id));
                }
            }
        }
        *c.entry("звуков всего".to_string()).or_default() += entries.len();
        (c, w)
    });
    report(res);
}

/// Проверка вывода звука: полсекунды тишины через PlaySoundW (ничего не слышно).
pub fn sound_check() -> Result<(), String> {
    let pcm = wwise::Pcm { channels: 2, sample_rate: 22050, samples: vec![0; 22050] };
    let t = std::time::Instant::now();
    crate::sound_out::play(std::sync::Arc::new(pcm.to_wav()))?;
    println!("PlaySoundW: принято за {:.1} мс", t.elapsed().as_secs_f64() * 1000.0);
    std::thread::sleep(std::time::Duration::from_millis(600));
    crate::sound_out::stop();
    println!("остановлено");
    Ok(())
}