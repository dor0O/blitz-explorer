//! Консольные команды. Пишут только в указанное пользователем место вне папок игры.

use std::path::{Path, PathBuf};

use blitz_formats::{dump, dvpl, picture, texture, util, vfs};

use crate::settings::Settings;

pub fn arg_val<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(|s| s.as_str())
}

pub fn has_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

/// Позиционные аргументы (без «--ключ значение»).
pub fn positional(args: &[String], flags_with_value: &[&str]) -> Vec<String> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a.starts_with("--") {
            if flags_with_value.contains(&a.as_str()) {
                i += 1;
            }
        } else {
            out.push(a.clone());
        }
        i += 1;
    }
    out
}

/// Папки игры, куда нельзя писать: Data, packs и папка установки игры.
pub fn protected_dirs() -> Vec<PathBuf> {
    Settings::load().protected_dirs()
}

pub fn check_writable(target: &Path) -> Result<(), String> {
    let dirs = protected_dirs();
    if vfs::is_inside_any(target, dirs.iter().map(|p| p.as_path())) {
        return Err(format!("Отказ: {} находится внутри папки игры. Выберите другую папку для записи.", target.display()));
    }
    Ok(())
}

pub fn write_out(target: &Path, bytes: &[u8]) -> Result<(), String> {
    check_writable(target)?;
    if let Some(p) = target.parent() {
        std::fs::create_dir_all(p).map_err(|e| format!("{}: {e}", p.display()))?;
    }
    std::fs::write(target, bytes).map_err(|e| format!("{}: {e}", target.display()))
}

fn read(path: &Path) -> Result<vfs::Loaded, String> {
    vfs::load(path).map_err(|e| format!("{}: {e}", path.display()))
}

pub fn cmd_dump(args: &[String]) -> Result<(), String> {
    let pos = positional(args, &["--hex", "--depth", "--max", "--at"]);
    let file = pos.first().ok_or("использование: dump <файл> [--hex N] [--depth D] [--max M] [--at СМЕЩЕНИЕ_HEX] [--tree]")?;
    let opts = dump::DumpOptions {
        hex_bytes: arg_val(args, "--hex").and_then(|s| s.parse().ok()).unwrap_or(256),
        depth: arg_val(args, "--depth").and_then(|s| s.parse().ok()).unwrap_or(6),
        max_entries: arg_val(args, "--max").and_then(|s| s.parse().ok()).unwrap_or(80),
        full_tree: has_flag(args, "--tree"),
    };
    let path = Path::new(file);
    let raw = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if let Some(off) = arg_val(args, "--at").and_then(|s| usize::from_str_radix(s.trim_start_matches("0x"), 16).ok()) {
        let l = read(path)?;
        if let Some(i) = &l.dvpl {
            print!("{}", dump::dvpl_summary(i));
        }
        let off = off.min(l.data.len());
        print!("{}", util::hexdump(&l.data[off..], off, opts.hex_bytes));
        return Ok(());
    }
    print!("{}", dump::dump_raw(&path.display().to_string(), &raw, &opts));
    Ok(())
}

/// Имя выходного файла: если цель — существующая папка, кладём туда под именем без .dvpl.
pub fn out_path(target: &Path, src: &Path, strip_dvpl: bool, add_dvpl: bool) -> PathBuf {
    let name = src.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let name = if strip_dvpl { dvpl::strip_dvpl_suffix(&name).unwrap_or(&name).to_string() } else { name };
    let name = if add_dvpl { format!("{name}.dvpl") } else { name };
    if target.is_dir() || target.to_string_lossy().ends_with(['\\', '/']) {
        target.join(name)
    } else {
        target.to_path_buf()
    }
}

/// Прочитать файл, сняв DVPL. Битый DVPL — ошибка: сырые байты под именем распакованного файла
/// только запутают.
pub fn read_unpacked(path: &Path) -> Result<vfs::Loaded, String> {
    let l = read(path)?;
    match l.error {
        Some(e) => Err(format!("{}: {e}", path.display())),
        None => Ok(l),
    }
}

pub fn cmd_unpack(args: &[String]) -> Result<(), String> {
    let pos = positional(args, &[]);
    let (Some(src), Some(dst)) = (pos.first(), pos.get(1)) else {
        return Err("использование: unpack <файл.dvpl|папка> <куда>".into());
    };
    let (src, dst) = (Path::new(src), Path::new(dst));
    if src.is_dir() {
        return convert_dir(src, dst, &unpacked_name, &|p, _| {
            let l = read_unpacked(p)?;
            let warnings = l.dvpl.map(|i| i.warnings).unwrap_or_default();
            Ok((l.data, warnings))
        });
    }
    let l = read_unpacked(src)?;
    for w in l.dvpl.iter().flat_map(|i| &i.warnings) {
        eprintln!("⚠ {w}");
    }
    let target = out_path(dst, src, true, false);
    write_out(&target, &l.data)?;
    println!("{} → {} ({})", src.display(), target.display(), util::human_size(l.data.len() as u64));
    Ok(())
}

pub fn cmd_pack(args: &[String]) -> Result<(), String> {
    let pos = positional(args, &["--level"]);
    let (Some(src), Some(dst)) = (pos.first(), pos.get(1)) else {
        return Err("использование: pack <файл|папка> <куда> [--level 1..12] [--none]".into());
    };
    let (src, dst) = (Path::new(src), Path::new(dst));
    let level = arg_val(args, "--level").and_then(|s| s.parse().ok()).unwrap_or(blitz_formats::lz4hc::DEFAULT_LEVEL);
    let comp = if has_flag(args, "--none") { dvpl::Compression::None } else { dvpl::Compression::Lz4Hc };
    let encode = |data: &[u8]| dvpl::encode_with_level(data, comp, level).map_err(|e| e.to_string());
    let load = |p: &Path| std::fs::read(p).map_err(|e| format!("{}: {e}", p.display()));
    if src.is_dir() {
        // Уже упакованное и описание мода переносятся как есть.
        return convert_dir(src, dst, &packed_name, &|p, rel| {
            let data = load(p)?;
            let ready = dvpl::has_footer(&data) || rel == crate::mods::MANIFEST;
            Ok((if ready { data } else { encode(&data)? }, Vec::new()))
        });
    }
    let data = load(src)?;
    if dvpl::has_footer(&data) {
        return Err(format!("{} уже упакован в DVPL", src.display()));
    }
    let packed = encode(&data)?;
    let target = out_path(dst, src, false, true);
    write_out(&target, &packed)?;
    let f = dvpl::parse_footer(&packed).map_err(|e| e.to_string())?;
    println!("{} → {} ({} → {}, {})", src.display(), target.display(), util::human_size(data.len() as u64), util::human_size(packed.len() as u64), f.compression.name());
    Ok(())
}

fn unpacked_name(rel: &str) -> String {
    dvpl::strip_dvpl_suffix(rel).unwrap_or(rel).to_string()
}

fn packed_name(rel: &str) -> String {
    if rel == crate::mods::MANIFEST || dvpl::strip_dvpl_suffix(rel).is_some() {
        rel.to_string()
    } else {
        format!("{rel}.dvpl")
    }
}

type Converted = Result<(Vec<u8>, Vec<String>), String>;

/// Переложить папку в другую, меняя имена и содержимое. Исходная папка только читается.
fn convert_dir(src: &Path, dst: &Path, rename: &dyn Fn(&str) -> String, convert: &(dyn Fn(&Path, &str) -> Converted + Sync)) -> Result<(), String> {
    check_writable(dst)?;
    if vfs::is_inside_any(dst, [src].into_iter()) {
        return Err("папка назначения не должна лежать внутри исходной — выберите отдельную".into());
    }
    let mut found = Vec::new();
    collect_files(src, "", &mut found);
    let mut errors = Vec::new();
    // Два исходника с одним итогом («a.yaml» и «a.yaml.dvpl»): какой верный, решает человек.
    let mut targets: std::collections::BTreeMap<String, Vec<(PathBuf, String, String)>> = Default::default();
    for p in found {
        let rel = p.strip_prefix(src).unwrap_or(&p).to_string_lossy().replace('\\', "/");
        let name = rename(&rel);
        targets.entry(name.to_lowercase()).or_default().push((p, rel, name));
    }
    let mut jobs = Vec::new();
    for mut same in targets.into_values() {
        if same.len() > 1 {
            let names: Vec<_> = same.iter().map(|s| s.1.as_str()).collect();
            errors.push(format!("пропущено, оставьте что-то одно: {}", names.join(" и ")));
        } else {
            jobs.extend(same.pop());
        }
    }
    let total = jobs.len();
    if total == 0 && errors.is_empty() {
        return Err(format!("в папке {} нет файлов", src.display()));
    }
    let done = std::sync::atomic::AtomicUsize::new(0);
    let results = crate::jobs::par_map(jobs, |(p, rel, name)| {
        let r = convert(&p, &rel).and_then(|(data, warnings)| write_out(&dst.join(&name), &data).map(|_| warnings));
        let n = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        if n % 500 == 0 && n < total {
            eprintln!("{n}/{total}");
        }
        r.map(|w| w.into_iter().map(|w| format!("{rel}: {w}")).collect::<Vec<_>>())
    });
    let mut good = 0;
    for r in results {
        match r {
            Ok(warnings) => {
                good += 1;
                warnings.iter().for_each(|w| eprintln!("⚠ {w}"));
            }
            Err(e) => errors.push(e),
        }
    }
    println!("Готово файлов: {good} → {}", dst.display());
    if errors.is_empty() {
        return Ok(());
    }
    for e in errors.iter().take(20) {
        eprintln!("⚠ {e}");
    }
    Err(format!("не обработано файлов: {}", errors.len()))
}

pub fn collect_files(root: &Path, suffix: &str, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(root) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if p.is_dir() {
            collect_files(&p, suffix, out);
        } else if suffix.is_empty() || p.to_string_lossy().to_lowercase().ends_with(suffix) {
            out.push(p);
        }
    }
}

/// Проверка: распаковать → упаковать LZ4HC → сравнить байты с исходным .dvpl.
pub fn cmd_verify_repack(args: &[String]) -> Result<(), String> {
    let pos = positional(args, &[]);
    let src = pos.first().ok_or("использование: verify-repack <файл.dvpl|папка>")?;
    let mut files = Vec::new();
    let p = Path::new(src);
    if p.is_dir() {
        collect_files(p, ".dvpl", &mut files);
    } else {
        files.push(p.to_path_buf());
    }
    let limit = arg_val(args, "--limit").and_then(|s| s.parse().ok()).unwrap_or(usize::MAX);
    files.truncate(limit);
    let results = crate::jobs::par_map(files, |p| -> (PathBuf, String) {
        let raw = match std::fs::read(&p) {
            Ok(r) => r,
            Err(e) => return (p, format!("ошибка чтения: {e}")),
        };
        let (data, info) = match dvpl::decode(&raw) {
            Ok(x) => x,
            Err(e) => return (p, format!("ошибка DVPL: {e}")),
        };
        let comp = info.footer.compression;
        let roundtrip = |c: dvpl::Compression, lvl: i32| dvpl::encode_with_level(&data, c, lvl).ok();
        // Данные после обратного пути должны совпадать всегда.
        let check = |packed: &[u8]| dvpl::decode(packed).map(|(d, _)| d == data).unwrap_or(false);
        match comp {
            dvpl::Compression::None => {
                let r = roundtrip(dvpl::Compression::None, 0).unwrap_or_default();
                (p, if r == raw { "байт-в-байт (без сжатия)".into() } else { "данные совпадают, байты — нет".into() })
            }
            dvpl::Compression::Lz4Hc | dvpl::Compression::Lz4 => {
                for lvl in [12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1] {
                    if let Some(r) = roundtrip(dvpl::Compression::Lz4Hc, lvl) {
                        if r == raw {
                            return (p, format!("байт-в-байт (LZ4HC уровень {lvl})"));
                        }
                    }
                }
                let r = roundtrip(dvpl::Compression::Lz4Hc, 12).unwrap_or_default();
                (p, if check(&r) { "данные совпадают после обратного пути, байты сжатия — другие".into() } else { "ОШИБКА: данные не совпали".into() })
            }
            other => (p, format!("пропущено: {}", other.name())),
        }
    });
    let mut stats: std::collections::BTreeMap<String, usize> = Default::default();
    for (p, r) in &results {
        if results.len() <= 20 {
            println!("{}: {r}", p.display());
        }
        *stats.entry(r.clone()).or_default() += 1;
    }
    println!("Итого {} файлов:", results.len());
    for (k, v) in stats {
        println!("{v:8}  {k}");
    }
    Ok(())
}

pub fn cmd_extract_sounds(args: &[String]) -> Result<(), String> {
    use crate::sounds;
    use blitz_formats::dump::Kind;
    let pos = positional(args, &["--format"]);
    let (Some(src), Some(dst)) = (pos.first(), pos.get(1)) else {
        return Err("использование: extract-sounds <файл.bnk|.pck|.wem> <папка> [--format wem|ogg|wav]".into());
    };
    let fmt_s = arg_val(args, "--format").unwrap_or("wem");
    let fmt = sounds::Fmt::parse(fmt_s).ok_or_else(|| format!("неизвестный формат «{fmt_s}»: нужен wem, ogg или wav"))?;
    let src = Path::new(src);
    let dst = Path::new(dst);
    check_writable(dst)?;
    let l = read(src)?;
    let name = src.to_string_lossy().to_string();
    let kind = dump::detect(&name, &l.data);
    if !matches!(kind, Kind::Bnk | Kind::Pck | Kind::Wem) {
        return Err("это не .bnk, .pck и не .wem".into());
    }
    // Имена: SoundbanksInfo.json рядом с файлом, затем копии из папок игры.
    let mut name_files = sounds::names_files_near(src);
    sounds::push_unique(&mut name_files, sounds::game_names_files());
    let names = sounds::load_names(&name_files).ok();
    let from = if names.is_some() { name_files.iter().map(|p| p.display().to_string()).collect() } else { Vec::new() };
    let sibling = if kind == Kind::Bnk { sounds::sibling_pck_on_disk(src) } else { None };
    let listing = std::sync::Arc::new(sounds::build_listing(&name, &l.data, kind, names, from, sibling)?);
    println!("{}", listing.summary);
    let named = listing.rows.iter().filter(|r| r.name.is_some()).count();
    println!("Звуков: {}, с именами: {named}", listing.rows.len());
    if let Some((pck, _)) = &listing.pck {
        let full = listing.rows.iter().filter(|r| r.full).count();
        println!("В банке только начало у {full} звуков — сохраняются полные версии из {pck}");
    }
    for w in &listing.warnings {
        eprintln!("⚠ {w}");
    }
    let rows = listing.rows.clone();
    let msg = sounds::export_rows(rows, listing, std::sync::Arc::new(l.data), dst.to_path_buf(), fmt, protected_dirs())?;
    println!("{msg}");
    Ok(())
}

/// export-model <файл.sc2> <out.glb|out.obj> [--lod N] [--config N] [--all]
/// Экспорт как из окна: видимые по умолчанию узлы выбранного LOD.
pub fn cmd_export_model(args: &[String]) -> Result<(), String> {
    let pos = positional(args, &["--lod", "--config"]);
    let (Some(src), Some(dst)) = (pos.first(), pos.get(1)) else {
        return Err("использование: export-model <файл.sc2> <out.glb|out.obj> [--lod N] [--config N] [--all]".into());
    };
    let (src, dst) = (Path::new(src), Path::new(dst));
    let ext = dst.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    if ext != "glb" && ext != "obj" {
        return Err("файл назначения должен оканчиваться на .glb или .obj".into());
    }
    check_writable(dst)?;
    let l = read(src)?;
    let resolver = crate::scene3d::disk_resolver_for(src);
    let config: usize = arg_val(args, "--config").and_then(|s| s.parse().ok()).unwrap_or(0);
    let lod: i32 = arg_val(args, "--lod").and_then(|s| s.parse().ok()).unwrap_or(0);
    let all = has_flag(args, "--all");
    let t0 = std::time::Instant::now();
    let scene = crate::scene3d::load_scene(&src.to_string_lossy(), &l.data, &resolver, &|_| {}, config)?;
    let m = &scene.model;
    let vis = if all { vec![true; m.nodes.len()] } else { crate::scene3d::default_scene_visibility(&scene) };
    let state_vis = if all { None } else { scene.initial_state_vis() };
    let (opaque, blended) = crate::scene3d::visible_parts(m, &vis, state_vis.as_deref(), lod, 0, all);
    let parts: Vec<usize> = opaque.into_iter().chain(blended).collect();
    if let Some(d) = dst.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(d).map_err(|e| format!("{}: {e}", d.display()))?;
    }
    let msg = crate::scene3d::export_model(&scene, &parts, &resolver, dst, &protected_dirs())?;
    println!("{msg} за {:.1} с", t0.elapsed().as_secs_f32());
    Ok(())
}

/// scene-info <файл.sc2>: что в сцене движется, что ломается и что запускается по событиям.
pub fn cmd_scene_info(args: &[String]) -> Result<(), String> {
    use blitz_formats::play::Player;
    use blitz_formats::scenario::{event, kind};
    use std::collections::BTreeMap;
    let pos = positional(args, &["--node"]);
    let src = pos.first().ok_or("использование: scene-info <файл.sc2> [--node имя]")?;
    let src = Path::new(src);
    let l = read(src)?;
    let resolver = crate::scene3d::disk_resolver_for(src);
    let scene = crate::scene3d::load_scene(&src.to_string_lossy(), &l.data, &resolver, &|_| {}, 0)?;
    let (m, sc) = (&scene.model, &scene.scenario);
    println!("Сценарий: {}", crate::scene3d::bare_name(&src.to_string_lossy()));
    // --node имя: узлы с этим именем — где стоят, их части и сценарий (состояния, действия).
    if let Some(name) = arg_val(args, "--node") {
        let low = name.to_lowercase();
        let player = Player::new(m, sc);
        let bounds = |n: usize| match player.subtree_bounds(m, n) {
            Some((a, b)) => format!("габариты ({:.1}, {:.1}, {:.1})…({:.1}, {:.1}, {:.1})", a[0], a[1], a[2], b[0], b[1], b[2]),
            None => "без геометрии".to_string(),
        };
        for (i, n) in m.nodes.iter().enumerate().filter(|(_, n)| n.name.to_lowercase().contains(&low)).take(20) {
            let w = n.world;
            println!("#{i} «{}» в ({:.1}, {:.1}, {:.1}), частей {}, {}", n.name, w[12], w[13], w[14], n.parts.len(), bounds(i));
            let Some(e) = sc.entities.get(i) else { continue };
            if let Some(s) = &e.switcher {
                for (k, st) in s.states.iter().enumerate() {
                    match s.nodes.get(k).copied().flatten() {
                        Some(sn) => println!("   состояние {k} «{st}» → #{sn}, видимость {}, {}", player.vis[sn], bounds(sn)),
                        None => println!("   состояние {k} «{st}» — узел не найден"),
                    }
                }
            }
            if let Some(c) = e.collision {
                println!("   столкновения: {}, прочность {}", blitz_formats::play::collision_name(c.kind), c.health);
            }
            for a in &e.actions {
                let t = a.target_entity.and_then(|t| m.nodes.get(t)).map(|t| t.name.as_str());
                println!("   {}", blitz_formats::play::describe_action(a, t));
            }
        }
        return Ok(());
    }
    // Кто и когда запускает анимации.
    let mut triggers: Vec<Vec<String>> = vec![Vec::new(); sc.entities.len()];
    for (i, e) in sc.entities.iter().enumerate() {
        for a in &e.actions {
            if a.kind != kind::ANIMATION_START {
                continue;
            }
            let Some(t) = a.target_entity else { continue };
            let when = match a.event {
                event::ADDED_TO_SCENE if a.delay > 0.0 => format!("через {:.1} с после начала боя", a.delay),
                event::ADDED_TO_SCENE => "сразу при начале боя".to_string(),
                event::CUSTOM => format!("по событию «{}»", a.user_event),
                event::STATE_ACTIVATED => format!("когда «{}» переходит в состояние {}", m.nodes[i].name, a.state_activated),
                event::ANIMATION_END => format!("когда у «{}» кончается анимация", m.nodes[i].name),
                other => format!("по событию {other}"),
            };
            triggers[t].push(when);
        }
    }
    let mut groups: BTreeMap<String, (usize, String, Vec<String>)> = BTreeMap::new();
    for (i, e) in sc.entities.iter().enumerate() {
        let desc = if let Some(a) = e.animation {
            let Some(d) = sc.animations.get(&a.data) else { continue };
            let how = blitz_formats::play::repeats_word(a.repeats);
            format!("по ключам, {:.1} с, {how}", d.duration / a.time_scale.max(1e-3))
        } else if let Some(mo) = &e.motion {
            let len = mo.length.map(|x| format!("{:.1} с", x / mo.rate.max(1e-3))).unwrap_or_else(|| "длина неизвестна".into());
            let how = blitz_formats::play::repeats_word(mo.repeats);
            format!("скелетная {}, {len}, {how}", mo.file)
        } else {
            continue;
        };
        let g = groups.entry(m.nodes[i].name.clone()).or_insert((0, desc, Vec::new()));
        g.0 += 1;
        for t in &triggers[i] {
            if !g.2.contains(t) {
                g.2.push(t.clone());
            }
        }
    }
    println!("Анимации: {}", groups.values().map(|g| g.0).sum::<usize>());
    for (name, (n, desc, when)) in &groups {
        let count = if *n > 1 { format!(" ×{n}") } else { String::new() };
        let when = if when.is_empty() { "не запускается действиями".to_string() } else { when.iter().take(4).cloned().collect::<Vec<_>>().join("; ") };
        println!("  {name}{count} — {desc}; {when}");
    }
    let player = Player::new(m, sc);
    let (sw, trees, poles) = player.breakables(sc);
    let on_destroy = sc.entities.iter().filter(|e| e.actions.iter().any(|a| a.event == event::CUSTOM && a.user_event == "onDestroy")).count();
    println!("Разрушаемые объекты: {sw} (своя цепочка «onDestroy» у {on_destroy})");
    // Что именно ломается: имя, сколько таких и где первый (для --frame и --shoot).
    let mut breakable: BTreeMap<String, (usize, [f32; 3])> = BTreeMap::new();
    let mut falling: BTreeMap<String, (usize, [f32; 3])> = BTreeMap::new();
    for (i, e) in sc.entities.iter().enumerate().take(m.nodes.len()) {
        let w = m.nodes[i].world;
        let at = [w[12], w[13], w[14]];
        if let Some(s) = &e.switcher {
            let cur = player.state[i];
            let active = usize::try_from(cur).ok().and_then(|k| s.nodes.get(k).copied().flatten());
            if active.is_some_and(|n| player.breakable_at(m, sc, n) == Some(i)) {
                breakable.entry(m.nodes[i].name.clone()).or_insert((0, at)).0 += 1;
            }
        }
        if e.collision.is_some_and(|c| blitz_formats::scenario::falls(c.kind)) {
            falling.entry(m.nodes[i].name.clone()).or_insert((0, at)).0 += 1;
        }
    }
    for (title, map) in [("  ломаются", &breakable), ("  падают", &falling)] {
        let mut v: Vec<_> = map.iter().collect();
        v.sort_by(|a, b| b.1 .0.cmp(&a.1 .0).then(a.0.cmp(b.0)));
        for (name, (n, p)) in v.iter().take(10) {
            println!("{title}: {name} ×{n}, первый в ({:.0}, {:.0}, {:.0})", p[0], p[1], p[2]);
        }
        if v.len() > 10 {
            println!("{title}: … ещё видов {}", v.len() - 10);
        }
    }
    println!("Падают от удара: деревья и кусты {trees}, столбы, фонари и кактусы {poles}");
    let actions: usize = sc.entities.iter().map(|e| e.actions.len()).sum();
    let at_start = sc.entities.iter().flat_map(|e| &e.actions).filter(|a| a.event == event::ADDED_TO_SCENE).count();
    let fx = sc.entities.iter().filter(|e| e.particles.is_some()).count();
    let snd = sc.entities.iter().filter(|e| !e.sounds.is_empty()).count();
    println!("Действий: {actions}, из них при начале боя: {at_start}");
    println!("Эффектов частиц: {fx}, источников звука: {snd} (в просмотрщике не воспроизводятся)");
    for w in sc.warnings.iter().take(5) {
        println!("⚠ {w}");
    }
    Ok(())
}

/// В сборке без окна нет видеокарты, а значит и 3D.
#[cfg(not(feature = "gui"))]
pub const NO_3D: &str = "в сборке без окна (--no-default-features) нет отрисовки 3D; модель можно выгрузить командой export-model";

/// render для картинок; для .sc2 — через 3D-движок.
pub fn cmd_render(args: &[String]) -> Result<(), String> {
    let pos = positional(
        args,
        &[
            "--mip", "--face", "--size", "--lod", "--yaw", "--pitch", "--dist", "--zoom", "--config", "--pick", "--time", "--shoot", "--frame", "--frame-zoom", "--mark", "--after-yaw",
            "--after-pitch", "--target",
        ],
    );
    let (Some(src), Some(dst)) = (pos.first(), pos.get(1)) else {
        return Err("использование: render <файл.sc2|картинка> <out.png> [--mip N] [--face N] [--size ШxВ] [--lod N] [--config N] [--yaw град] [--pitch град] [--zoom K] [--wire] [--wireonly] [--notex] [--nolight] [--grid] [--bbox] [--normals] [--all] [--top] [--pick x,y] [--time T] [--shoot x,y@t] [--frame имя] [--mark имя]".into());
    };
    let src = Path::new(src);
    let dst = Path::new(dst);
    let l = read(src)?;
    let name = src.to_string_lossy().to_string();
    let kind = dump::detect(&name, &l.data);
    let img = match kind {
        dump::Kind::Texture => {
            let info = texture::parse(&l.data).map_err(|e| e.to_string())?;
            let mip: u32 = arg_val(args, "--mip").and_then(|s| s.parse().ok()).unwrap_or(0);
            let face: u32 = arg_val(args, "--face").and_then(|s| s.parse().ok()).unwrap_or(0);
            let s = info.surfaces.iter().find(|s| s.mip == mip && s.face == face).ok_or("нет такой поверхности (мип/грань)")?;
            picture::decode_surface(&l.data, &info, s).map_err(|e| e.to_string())?
        }
        dump::Kind::Image => picture::decode_image(&l.data, &vfs::ext_of(&name)).map_err(|e| e.to_string())?.0,
        dump::Kind::Heightmap => picture::parse_heightmap(&l.data).map_err(|e| e.to_string())?.to_image(),
        #[cfg(feature = "gui")]
        dump::Kind::Sc2 => crate::render3d::render_scene_cli(src, &l.data, args)?,
        #[cfg(not(feature = "gui"))]
        dump::Kind::Sc2 => return Err(NO_3D.into()),
        other => return Err(format!("render не умеет тип «{}»", other.label())),
    };
    let png = img.to_png()?;
    write_out(dst, &png)?;
    println!("{} → {} ({}×{})", src.display(), dst.display(), img.width, img.height);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(v: &[&Path]) -> Vec<String> {
        v.iter().map(|p| p.to_string_lossy().to_string()).collect()
    }

    #[test]
    fn pack_and_unpack_folders() {
        let dir = std::env::temp_dir().join(format!("blitz-pack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let put = |rel: &str, b: &[u8]| {
            let p = dir.join(rel);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, b).unwrap();
        };
        let long = "строка настроек\n".repeat(500);
        put("src/UI/a.yaml", long.as_bytes());
        put("src/UI/пустой.txt", b"");
        put("src/mod.json", b"{}");
        let ready = dvpl::encode(b"ready", dvpl::Compression::None).unwrap();
        put("src/3d/b.sc2.dvpl", &ready);

        cmd_pack(&args(&[&dir.join("src"), &dir.join("packed")])).unwrap();
        let packed = std::fs::read(dir.join("packed/UI/a.yaml.dvpl")).unwrap();
        assert_eq!(dvpl::parse_footer(&packed).unwrap().compression, dvpl::Compression::Lz4Hc);
        assert_eq!(std::fs::read(dir.join("packed/3d/b.sc2.dvpl")).unwrap(), ready, "упакованное не упаковывается второй раз");
        assert_eq!(std::fs::read(dir.join("packed/mod.json")).unwrap(), b"{}");

        cmd_unpack(&args(&[&dir.join("packed"), &dir.join("out")])).unwrap();
        assert_eq!(std::fs::read(dir.join("out/UI/a.yaml")).unwrap(), long.as_bytes());
        assert_eq!(std::fs::read(dir.join("out/UI/пустой.txt")).unwrap(), b"");
        assert_eq!(std::fs::read(dir.join("out/3d/b.sc2")).unwrap(), b"ready");

        // Рядом лежат a.yaml и a.yaml.dvpl: выбирать за человека нельзя, остальное обрабатывается.
        put("src/UI/a.yaml.dvpl", &ready);
        assert!(cmd_unpack(&args(&[&dir.join("src"), &dir.join("out2")])).is_err());
        assert!(!dir.join("out2/UI/a.yaml").exists() && dir.join("out2/3d/b.sc2").exists());
        // Назначение внутри исходной папки, повторная упаковка и битый файл — отказ.
        assert!(cmd_pack(&args(&[&dir.join("src"), &dir.join("src/out")])).unwrap_err().contains("внутри исходной"));
        assert!(cmd_pack(&args(&[&dir.join("src/3d/b.sc2.dvpl"), &dir.join("x.dvpl")])).unwrap_err().contains("уже упакован"));
        let mut broken = packed.clone();
        broken.truncate(60);
        put("bad.yaml.dvpl", &broken);
        assert!(cmd_unpack(&args(&[&dir.join("bad.yaml.dvpl"), &dir.join("bad.yaml")])).is_err());
        assert!(!dir.join("bad.yaml").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
