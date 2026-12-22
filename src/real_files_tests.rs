//! Проверки на настоящих файлах игры: читаются прямо с диска (только чтение),
//! никуда не копируются. Если игра не установлена, тесты пропускаются.

use std::path::{Path, PathBuf};

use blitz_formats::dump::{self, Kind};
use blitz_formats::{dvpl, ka, official, picture, sc2, scg, sprite, texture, vfs};

use crate::cli::collect_files;

fn data_dir() -> Option<PathBuf> {
    vfs::default_roots().0.filter(|d| d.is_dir())
}

fn packs_dir() -> Option<PathBuf> {
    vfs::default_roots().1.filter(|d| d.is_dir())
}

macro_rules! need_game {
    () => {
        match data_dir() {
            Some(d) => d,
            None => {
                eprintln!("папка Data игры не найдена — тест пропущен");
                return;
            }
        }
    };
}

/// Каждый n-й файл с этим окончанием (детерминированная выборка).
fn sample(root: &Path, suffix: &str, n: usize, max: usize) -> Vec<PathBuf> {
    let mut v = Vec::new();
    collect_files(root, suffix, &mut v);
    v.sort();
    v.into_iter().step_by(n.max(1)).take(max).collect()
}

#[test]
fn dvpl_roundtrip_on_real_files() {
    let data = need_game!();
    let mut files = Vec::new();
    for (suffix, step, max) in [
        (".sc2.dvpl", 97, 12),
        (".scg.dvpl", 97, 12),
        (".dds.dvpl", 211, 12),
        (".webp.dvpl", 307, 12),
        (".txt.dvpl", 401, 12),
        (".yaml.dvpl", 23, 12),
        (".xml.dvpl", 41, 8),
        (".bnk.dvpl", 7, 6),
        (".json.dvpl", 1, 2),
    ] {
        files.extend(sample(&data, suffix, step, max));
    }
    assert!(files.len() > 50, "мало файлов: {}", files.len());
    let results = crate::jobs::par_map(files, |p| -> Result<(dvpl::Compression, bool), String> {
        let raw = std::fs::read(&p).map_err(|e| format!("{}: {e}", p.display()))?;
        let (unpacked, info) = dvpl::decode(&raw).map_err(|e| format!("{}: {e}", p.display()))?;
        if !info.all_ok() {
            return Err(format!("{}: {:?}", p.display(), info.warnings));
        }
        let comp = info.footer.compression;
        // Обратный путь: упаковать LZ4HC и распаковать — данные те же.
        let packed = dvpl::encode(&unpacked, dvpl::Compression::Lz4Hc).map_err(|e| e.to_string())?;
        let (again, info2) = dvpl::decode(&packed).map_err(|e| e.to_string())?;
        if again != unpacked || !info2.all_ok() {
            return Err(format!("{}: данные после обратного пути не совпали", p.display()));
        }
        // Сжатые LZ4HC обычно упаковываются байт-в-байт: игра жмёт уровнем 12, часть файлов — 9.
        // Несжимаемые данные (блок больше исходника, например .bnk) игра жмёт иначе — там совпадают только данные.
        let same = comp != dvpl::Compression::Lz4Hc
            || packed == raw
            || dvpl::encode_with_level(&unpacked, dvpl::Compression::Lz4Hc, 9).is_ok_and(|x| x == raw);
        if !same {
            eprintln!("данные совпали, байты сжатия — нет: {}", p.display());
        }
        Ok((comp, same))
    });
    let (mut lz4hc, mut identical) = (0, 0);
    for r in &results {
        let (comp, same) = r.as_ref().unwrap_or_else(|e| panic!("{e}"));
        if *comp == dvpl::Compression::Lz4Hc {
            lz4hc += 1;
            identical += *same as usize;
        }
    }
    eprintln!("проверено файлов: {}, LZ4HC: {lz4hc}, из них байт-в-байт: {identical}", results.len());
    assert!(identical * 10 >= lz4hc * 9, "байт-в-байт только {identical} из {lz4hc}");
}

#[test]
fn tank_scenes_build_with_textures_and_skins() {
    let data = need_game!();
    for (rel, min_configs) in [("3d/Tanks/USSR/T-34.sc2.dvpl", 1), ("3d/Tanks/German/E-100.sc2.dvpl", 4)] {
        let p = data.join(rel);
        if !p.is_file() {
            eprintln!("нет {rel} — пропуск");
            continue;
        }
        let l = vfs::load(&p).unwrap();
        assert!(sc2::is_sc2(&l.data));
        let res = crate::scene3d::disk_resolver_for(&p);
        let s = crate::scene3d::load_scene(&p.to_string_lossy(), &l.data, &res, &|_| {}, 0).unwrap();
        let m = &s.model;
        assert!(m.nodes.len() > 10, "{rel}: узлов {}", m.nodes.len());
        assert!(m.parts.len() > 5, "{rel}: частей {}", m.parts.len());
        assert!(s.textures.iter().flatten().count() >= 1, "{rel}: нет текстур: {:?}", s.texture_notes);
        assert!(s.config_names.len() >= min_configs, "{rel}: раскрасок {:?}", s.config_names);
        let vis = crate::scene3d::default_node_visibility(m, s.config);
        let (opaque, blended) = crate::scene3d::visible_parts(m, &vis, s.initial_state_vis().as_deref(), 0, 0, false);
        assert!(!opaque.is_empty() || !blended.is_empty(), "{rel}: ничего не видно по умолчанию");
        // Вспомогательные HP_* скрыты по умолчанию.
        for (i, n) in m.nodes.iter().enumerate() {
            if n.name.starts_with("HP_") {
                assert!(!vis[i], "{rel}: {} виден", n.name);
            }
        }
    }
}

#[test]
fn scg_geometry_parses_and_indices_are_in_range() {
    let data = need_game!();
    let files = sample(&data.join("3d/Tanks"), ".scg.dvpl", 53, 10);
    assert!(!files.is_empty());
    for p in files {
        let l = vfs::load(&p).unwrap();
        assert!(scg::is_scg(&l.data), "{}", p.display());
        let f = scg::parse(&l.data).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        assert!(!f.groups.is_empty(), "{}: нет групп", p.display());
        for g in &f.groups {
            let mesh = blitz_formats::mesh::decode(g).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
            let n = mesh.positions.len() as u32;
            assert!(mesh.indices.iter().all(|&i| i < n), "{}: индекс за пределами вершин", p.display());
        }
    }
}

#[test]
fn textures_decode_on_real_files() {
    let data = need_game!();
    let mut files = sample(&data.join("3d"), ".dds.dvpl", 401, 8);
    files.extend(sample(&data.join("Gfx"), ".webp.dvpl", 401, 8));
    files.extend(sample(&data, ".pvr.dvpl", 50, 4));
    assert!(files.len() >= 8);
    for p in files {
        let l = vfs::load(&p).unwrap();
        let name = p.to_string_lossy().to_string();
        let img = match dump::detect(&name, &l.data) {
            Kind::Texture => {
                let info = texture::parse(&l.data).unwrap_or_else(|e| panic!("{name}: {e}"));
                let s = info.surfaces.first().unwrap();
                picture::decode_surface(&l.data, &info, s).unwrap_or_else(|e| panic!("{name}: {e}"))
            }
            _ => picture::decode_image(&l.data, &vfs::ext_of(&name)).unwrap_or_else(|e| panic!("{name}: {e}")).0,
        };
        assert!(img.width > 0 && img.height > 0 && img.pixels.len() == (img.width * img.height * 4) as usize, "{name}");
    }
}

#[test]
fn ui_atlas_sprites_fit_their_texture() {
    let data = need_game!();
    let dir = data.join("Gfx/UI/BattleScreenHUD");
    if !dir.is_dir() {
        return;
    }
    let tex = vfs::load(&dir.join("texture0.packed.webp.dvpl")).unwrap();
    let (img, _) = picture::decode_image(&tex.data, "webp").unwrap();
    let mut checked = 0;
    for e in std::fs::read_dir(&dir).unwrap().flatten() {
        let n = e.file_name().to_string_lossy().to_string();
        if !n.ends_with(".txt.dvpl") || n.contains("@2x") {
            continue;
        }
        let t = String::from_utf8_lossy(&vfs::load(&e.path()).unwrap().data).to_string();
        assert!(sprite::looks_like_sprite(&t), "{n}");
        let s = sprite::parse(&t).unwrap_or_else(|e| panic!("{n}: {e}"));
        if !s.textures.iter().any(|x| x.eq_ignore_ascii_case("texture0.packed.webp")) {
            continue;
        }
        for f in &s.frames {
            assert!(f.x >= 0 && f.y >= 0 && (f.x + f.w) as u32 <= img.width && (f.y + f.h) as u32 <= img.height, "{n}: кадр {} вне текстуры", f.name);
            assert!(img.crop(f.x as i64, f.y as i64, f.w as i64, f.h as i64).is_some() || f.w == 0 || f.h == 0);
        }
        checked += 1;
    }
    assert!(checked > 50, "спрайтов: {checked}");
}

#[test]
fn keyed_archive_from_packs_parses() {
    let Some(packs) = packs_dir() else { return };
    let p = packs.join("dcAppResCrc.ka.dvpl");
    if !p.is_file() {
        return;
    }
    let l = vfs::load(&p).unwrap();
    let a = ka::parse(&l.data).unwrap_or_else(|e| panic!("{e}"));
    assert!(a.error.is_none(), "{:?}", a.error);
    assert!(!a.entries.is_empty());
}

#[test]
fn game_folders_are_protected_for_export() {
    let Some(data) = data_dir() else { return };
    let prot = crate::cli::protected_dirs();
    // Внутри Data и рядом (папка игры) писать нельзя — проверка без записи.
    assert!(vfs::is_inside_any(&data.join("3d/out.glb"), prot.iter().map(|p| p.as_path())));
    if let Some(game) = data.parent() {
        assert!(vfs::is_inside_any(&game.join("export"), prot.iter().map(|p| p.as_path())));
    }
    if let Some(packs) = packs_dir() {
        assert!(vfs::is_inside_any(&packs.join("x.png"), prot.iter().map(|p| p.as_path())));
    }
    assert!(!vfs::is_inside_any(&std::env::temp_dir().join("blitz-export"), prot.iter().map(|p| p.as_path())));
}

/// Карта целиком (сцена, геометрия, сценарий) прямо с диска.
fn load_map(data: &Path, name: &str) -> Option<crate::scene3d::LoadedScene> {
    let p = data.join(format!("3d/Maps/{name}/{name}.sc2.dvpl"));
    if !p.is_file() {
        eprintln!("нет карты {name} — пропуск");
        return None;
    }
    let l = vfs::load(&p).unwrap();
    let res = crate::scene3d::disk_resolver_for(&p);
    Some(crate::scene3d::load_scene(&p.to_string_lossy(), &l.data, &res, &|_| {}, 0).unwrap_or_else(|e| panic!("{name}: {e}")))
}

fn node_named(m: &blitz_formats::model::Model, name: &str) -> usize {
    m.nodes.iter().position(|n| n.name == name).unwrap_or_else(|| panic!("нет узла {name}"))
}

/// Прогнать часы сценария до `until` шагами по 1/30 с.
fn run_until(p: &mut blitz_formats::play::Player, s: &crate::scene3d::LoadedScene, until: f32) {
    while p.time < until - 1e-4 {
        p.update((until - p.time).min(1.0 / 30.0), &s.model, &s.scenario);
    }
}

#[test]
fn scenarios_parse_on_all_maps() {
    use blitz_formats::scenario::Scenario;
    let data = need_game!();
    let mut maps = 0;
    let mut with_switchers = 0;
    let mut with_anims = 0;
    for dir in std::fs::read_dir(data.join("3d/Maps")).unwrap().flatten() {
        let name = dir.file_name().to_string_lossy().to_string();
        let p = dir.path().join(format!("{name}.sc2.dvpl"));
        if !p.is_file() {
            continue;
        }
        let l = vfs::load(&p).unwrap();
        let f = sc2::parse(&l.data).unwrap_or_else(|e| panic!("{name}: {e}"));
        let scene = sc2::Scene::from_file(&f);
        let sc = Scenario::from_scene(&scene);
        let n = sc.entities.len();
        for e in &sc.entities {
            for a in &e.actions {
                assert!(a.target_entity.is_none_or(|t| t < n), "{name}: цель за пределами сцены");
            }
            if let Some(s) = &e.switcher {
                assert!(s.nodes.iter().flatten().all(|&x| x < n), "{name}: состояние за пределами сцены");
            }
        }
        for d in sc.animations.values() {
            assert!(d.duration > 0.0 && !d.keys.is_empty(), "{name}: пустая анимация {:X}", d.id);
            assert!(d.keys.windows(2).all(|w| w[0].time <= w[1].time), "{name}: ключи не по порядку");
        }
        maps += 1;
        with_switchers += sc.entities.iter().any(|e| e.switcher.is_some()) as usize;
        with_anims += !sc.animations.is_empty() as usize;
    }
    assert!(maps >= 30, "карт: {maps}");
    assert!(with_switchers * 2 >= maps, "карт с разрушаемыми объектами: {with_switchers} из {maps}");
    assert!(with_anims >= 5, "карт с анимациями: {with_anims}");
}

#[test]
fn medvedkovo_planes_fly_after_battle_start() {
    use blitz_formats::play::Player;
    let data = need_game!();
    let Some(s) = load_map(&data, "04_medvedkovo_md") else { return };
    let (m, sc) = (&s.model, &s.scenario);
    let animated = sc.entities.iter().filter(|e| e.animation.is_some_and(|a| sc.animations.contains_key(&a.data))).count();
    assert!(animated >= 20, "анимаций с данными: {animated}");
    let plane = node_named(m, "airplane1.sc2");
    let base = m.nodes[plane].world;
    let pos = |w: &[f32; 16]| [w[12], w[13], w[14]];
    let dist = |a: [f32; 3], b: [f32; 3]| ((a[0] - b[0]).powi(2) + (a[1] - b[1]).powi(2) + (a[2] - b[2]).powi(2)).sqrt();
    let mut p = Player::new(m, sc);
    p.start_battle(m, sc);
    // Первые самолёты взлетают через 11 с после начала боя.
    run_until(&mut p, &s, 10.0);
    let still = (0..m.nodes.len()).filter(|&i| m.nodes[i].name == "airplane1.sc2").all(|i| dist(pos(&p.world[i]), pos(&m.nodes[i].world)) < 0.01);
    assert!(still, "самолёты сдвинулись раньше времени");
    run_until(&mut p, &s, 18.0);
    let moved = (0..m.nodes.len()).filter(|&i| m.nodes[i].name == "airplane1.sc2").map(|i| dist(pos(&p.world[i]), pos(&m.nodes[i].world))).fold(0f32, f32::max);
    assert!(moved > 100.0, "за 7 с полёта самолёт пролетел {moved:.0} м");
    let _ = base;
    // Пролёт 25 с: к 40-й секунде первая тройка вернулась на место, зенитки крутятся дальше.
    run_until(&mut p, &s, 40.0);
    assert!(p.running_animations() >= 5, "идёт анимаций: {}", p.running_animations());
    assert!(p.log.iter().any(|l| l.text.contains("анимация закончилась")));
}

#[test]
fn medvedkovo_barn_breaks_and_fir_falls() {
    use blitz_formats::play::{Player, Shot};
    let data = need_game!();
    let Some(s) = load_map(&data, "04_medvedkovo_md") else { return };
    let (m, sc) = (&s.model, &s.scenario);
    let mut p = Player::new(m, sc);
    // Сарай: целое состояние видно, обломки скрыты.
    let barn = node_named(m, "bld_13_md_barn.sc2");
    let sw = sc.entities[barn].switcher.as_ref().expect("у сарая нет переключателя");
    let (whole, debris) = (sw.nodes[0].unwrap(), sw.nodes[1].unwrap());
    assert_eq!((p.vis[whole], p.vis[debris]), (0, -1));
    assert_eq!(p.breakable_at(m, sc, whole), Some(barn));
    assert_eq!(p.shoot(m, sc, whole, [1.0, 0.0, -0.3]), Shot::Destroyed(barn));
    assert_eq!((p.state[barn], p.vis[whole], p.vis[debris]), (1, -1, 1));
    // Обломки видны, хотя в файле скрыты; целого сарая больше нет.
    let vis = crate::scene3d::default_scene_visibility(&s);
    let (o, b) = crate::scene3d::visible_parts(m, &vis, Some(&p.vis), 0, 0, false);
    let shown = |root: usize| o.iter().chain(&b).any(|&pi| {
        let mut cur = Some(m.parts[pi].node);
        while let Some(c) = cur {
            if c == root {
                return true;
            }
            cur = m.nodes[c].parent;
        }
        false
    });
    assert!(shown(debris) && !shown(whole), "обломки {} целый {}", shown(debris), shown(whole));
    assert_eq!(p.shoot(m, sc, debris, [1.0, 0.0, -0.3]), Shot::AlreadyDone(barn));
    // Ель: валится по направлению выстрела и ложится почти горизонтально.
    let fir = node_named(m, "fir_snow.sc2");
    assert_eq!(p.shoot(m, sc, fir, [1.0, 0.0, -0.2]), Shot::Toppled(fir));
    run_until(&mut p, &s, 4.0);
    let up = [p.world[fir][8], p.world[fir][9], p.world[fir][10]];
    let len = (up[0] * up[0] + up[1] * up[1] + up[2] * up[2]).sqrt();
    assert!(up[2] / len < 0.2 && up[0] > 0.0, "ось ели после падения {up:?}");
    assert_eq!(p.shoot(m, sc, fir, [1.0, 0.0, 0.0]), Shot::AlreadyDone(fir));
}

#[test]
fn el_alamein_worm_sign_starts_the_chain() {
    use blitz_formats::play::{Player, Shot};
    let data = need_game!();
    let Some(s) = load_map(&data, "02_desert_train_dt") else { return };
    let (m, sc) = (&s.model, &s.scenario);
    let sign = node_named(m, "wood_plate_switch.sc2");
    let sw = sc.entities[sign].switcher.as_ref().expect("у таблички нет переключателя");
    assert_eq!(sw.nodes.len(), 4);
    let plate = sw.nodes[0].unwrap();
    let mut p = Player::new(m, sc);
    assert_eq!(p.shoot(m, sc, plate, [0.0, 1.0, 0.0]), Shot::Destroyed(sign));
    assert_eq!(p.state[sign], 1);
    // Через 3 с — червь (скелетная анимация): до неё он под песком, в прыжке —
    // высоко над пустыней; по её окончании — состояние 2.
    let worm = sw.nodes[1].unwrap();
    assert!(sc.entities[worm].skeleton.is_some() && sc.entities[worm].motion.as_ref().is_some_and(|mo| mo.clip.is_some()));
    run_until(&mut p, &s, 2.5);
    assert!(p.pose(worm).is_none());
    let under = p.subtree_bounds(m, worm).unwrap().1[2];
    run_until(&mut p, &s, 6.8);
    assert!(p.pose(worm).is_some());
    let top = p.subtree_bounds(m, worm).unwrap().1[2];
    eprintln!("червь: верх до прыжка {under:.1} м, в прыжке {top:.1} м");
    assert!(under < 0.0 && top > 60.0, "верх червя до прыжка {under}, в прыжке {top}");
    run_until(&mut p, &s, 12.0);
    assert_eq!(p.state[sign], 2, "журнал: {:?}", p.log.iter().map(|l| l.text.clone()).collect::<Vec<_>>());
    // Состояние 2 — второй червь (worm_main.sc2) в другом месте: через 5 с после
    // включения он тоже выныривает из песка.
    let worm2 = sw.nodes[2].unwrap();
    assert!(p.pose(worm2).is_none());
    let under2 = p.subtree_bounds(m, worm2).unwrap().1[2];
    run_until(&mut p, &s, 17.5);
    assert!(p.pose(worm2).is_some());
    let top2 = p.subtree_bounds(m, worm2).unwrap().1[2];
    eprintln!("второй червь: верх до прыжка {under2:.1} м, в прыжке {top2:.1} м");
    assert!(under2 < 0.0 && top2 > 0.0, "верх второго червя до прыжка {under2}, в прыжке {top2}");
}

#[test]
fn all_anim_files_parse() {
    use blitz_formats::anim;
    let data = need_game!();
    let mut files = Vec::new();
    collect_files(&data, ".anim.dvpl", &mut files);
    if let Some(p) = packs_dir() {
        collect_files(&p, ".anim.dvpl", &mut files);
        collect_files(&p, ".anim", &mut files);
    }
    assert!(files.len() > 100, "файлов .anim: {}", files.len());
    for f in &files {
        let l = vfs::load(f).unwrap();
        let c = anim::parse(&l.data).unwrap_or_else(|e| panic!("{}: {e}", f.display()));
        // Дочитаны до конца, CRC сходится. Бывают только предупреждения о версии 2,
        // о повторённом ряде ключей (UFO2.anim) и о не-числах (камуфляж Kpz 07P).
        let known = |w: &str| w.starts_with("версия 2") || w.contains("время ключей идёт назад") || w.contains("не числа");
        assert!(c.warnings.iter().all(|w| known(w)), "{}: {:?}", f.display(), c.warnings);
        assert!(!c.tracks.is_empty() && c.duration > 0.0, "{}", f.display());
        for tr in &c.tracks {
            for ch in &tr.channels {
                assert!(ch.times.iter().all(|v| v.is_finite()), "{}", f.display());
                assert!(ch.times.windows(2).all(|w| w[0] <= w[1]), "{}: время ключей идёт назад", f.display());
            }
            // Где бы ни стояли часы, поза кости — числа.
            for k in 0..=8 {
                let s = tr.sample(c.duration * k as f32 / 8.0, &anim::Trs::default());
                assert!(s.t.iter().chain(&s.q).chain(&s.s).all(|v| v.is_finite()), "{}: кость «{}»", f.display(), tr.name);
            }
        }
    }
}

#[test]
fn forgecity_traffic_light_falls_on_bones() {
    use blitz_formats::play::{Player, Shot};
    let data = need_game!();
    let Some(s) = load_map(&data, "34_forgecity_fc") else { return };
    let (m, sc) = (&s.model, &s.scenario);
    let whole = node_named(m, "env_fc_trafic_light_01.sc2 State 0");
    let mut p = Player::new(m, sc);
    let Shot::Destroyed(sw) = p.shoot(m, sc, whole, [1.0, 0.0, 0.0]) else { panic!("светофор не разрушился") };
    // Разрушение (своё событие «onDestroy») включает состояние 2 — падение на костях.
    run_until(&mut p, &s, 0.05);
    assert_eq!(p.state[sw], 2);
    let falling = sc.entities[sw].switcher.as_ref().unwrap().nodes[2].unwrap();
    let e = &sc.entities[falling];
    let sk = e.skeleton.as_ref().expect("нет скелета");
    let clip = e.motion.as_ref().and_then(|mo| mo.clip.as_ref()).expect("нет анимации");
    let bind = sk.bind_clip(clip);
    assert!(bind.iter().all(|b| b.is_some()), "не все кости нашли дорожки");
    assert!(m.nodes[falling].parts.iter().any(|&pi| !m.parts[pi].joints.is_empty()), "нет скин-сетки");
    // В начале анимации светофор целый: кожа как в файле.
    for mtx in &sk.pose_at(clip, &bind, 0.0).skin {
        assert!((0..16).all(|k| (mtx[k] - sc2::IDENTITY[k]).abs() < 1e-3), "{mtx:?}");
    }
    let light = sk.joints.iter().position(|j| j.name == "light").expect("нет кости light");
    run_until(&mut p, &s, 0.2);
    let z0 = p.pose(falling).expect("нет позы").pose.joints[light][14];
    run_until(&mut p, &s, 3.0);
    let z1 = p.pose(falling).unwrap().pose.joints[light][14];
    assert!(z1 < z0 - 3.0, "светофор не упал: {z0} → {z1}");
    // Анимация кончилась — обломки (состояние 1).
    run_until(&mut p, &s, 4.0);
    assert_eq!(p.state[sw], 1);
}

#[test]
fn holland_mill_sails_turn_rigidly() {
    use blitz_formats::play::Player;
    let data = need_game!();
    let Some(s) = load_map(&data, "16_holland_hl") else { return };
    let (m, sc) = (&s.model, &s.scenario);
    let mill = node_named(m, "env_hl_mill_screw");
    let sk = sc.entities[mill].skeleton.clone().expect("нет скелета");
    let hub = sk.joints.iter().position(|j| j.name == "rotator").expect("нет оси");
    let mut p = Player::new(m, sc);
    assert!(p.pose(mill).is_none());
    p.start_battle(m, sc);
    run_until(&mut p, &s, 2.0);
    let a = p.pose(mill).expect("мельница не крутится").pose.joints.clone();
    run_until(&mut p, &s, 4.0);
    let b = p.pose(mill).unwrap().pose.joints.clone();
    let pos = |m: &[f32; 16]| [m[12], m[13], m[14]];
    let dist = |x: [f32; 3], y: [f32; 3]| ((x[0] - y[0]).powi(2) + (x[1] - y[1]).powi(2) + (x[2] - y[2]).powi(2)).sqrt();
    // Ось на месте, концы крыльев идут по кругу, не меняя расстояния до оси.
    assert!(dist(pos(&a[hub]), pos(&b[hub])) < 0.05);
    let mut moved = 0f32;
    for (j, jt) in sk.joints.iter().enumerate().filter(|(_, jt)| jt.name.starts_with("fx_")) {
        let (ra, rb) = (dist(pos(&a[j]), pos(&a[hub])), dist(pos(&b[j]), pos(&b[hub])));
        assert!((ra - rb).abs() < 0.01 * ra.max(1.0), "{}: {ra} → {rb}", jt.name);
        moved = moved.max(dist(pos(&a[j]), pos(&b[j])));
    }
    assert!(moved > 2.0, "крылья сдвинулись на {moved} м");
    // Сброс — сетка снова как в файле.
    p.reset(m, sc);
    assert!(p.pose(mill).is_none() && p.take_skin_changed().contains(&mill));
}

#[test]
fn speedtree_leaves_are_billboards() {
    let data = need_game!();
    let p = data.join("3d/Maps/04_medvedkovo_md/04_medvedkovo_md.scg.dvpl");
    if !p.is_file() {
        return;
    }
    let f = scg::parse(&vfs::load(&p).unwrap().data).unwrap();
    let mut leaves = 0;
    for g in &f.groups {
        let Ok(md) = blitz_formats::mesh::decode(g) else { continue };
        if !md.has_billboards() {
            continue;
        }
        leaves += 1;
        // Карточка листа лежит в плоскости XY вокруг опоры; габариты вмещают её, повёрнутую к камере.
        for (i, q) in md.positions.iter().enumerate().filter(|(i, _)| md.billboard(*i)) {
            let c = md.pivots[i];
            assert!((q[2] - c[2]).abs() < 1e-3, "{:016X}: смещение по Z", g.id);
            let r = ((q[0] - c[0]).powi(2) + (q[1] - c[1]).powi(2)).sqrt();
            assert!(c[2] + r <= md.aabb_max[2] + 1e-3 && c[2] - r >= md.aabb_min[2] - 1e-3);
        }
        assert!(!md.billboard_spheres().is_empty());
    }
    assert!(leaves >= 5, "групп с листьями: {leaves}");
}

/// Проверка модов на самих файлах игры: они должны быть почти без тревог. Совсем без них не бывает —
/// в официальных файлах остались ссылки на картинки прошедших событий.
#[test]
fn official_files_raise_no_alarms() {
    use crate::modcheck::{problems_of, Names};
    let data = need_game!();
    let Ok(steam) = official::read_steam_list(&data) else {
        eprintln!("списка файлов Steam нет — тест пропущен");
        return;
    };
    let mut files = Vec::new();
    for root in [Some(data.clone()), packs_dir()].into_iter().flatten() {
        let mut v = Vec::new();
        collect_files(&root, "", &mut v);
        files.extend(v.into_iter().map(|p| (p.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/"), p)));
    }
    let listed = packs_dir().and_then(|p| official::read_pack_list(&p).ok()).map(|l| l.0).unwrap_or_default();
    let names = Names::new(files.iter().map(|f| official::key(&f.0)).chain(listed.into_keys()));
    let own: Vec<_> = files
        .into_iter()
        .filter(|(rel, p)| matches!(vfs::ext_of(rel).as_str(), "yaml" | "xml" | "txt" | "json" | "ka") && steam.get(&rel.to_lowercase()).is_some_and(|s| std::fs::metadata(p).is_ok_and(|m| m.len() == s.size)))
        .collect();
    let total = own.len();
    let bad: Vec<String> = crate::jobs::par_map(own, |(rel, p)| {
        let l = vfs::load(&p).unwrap();
        problems_of(&rel, &l, &names, None).into_iter().map(|x| format!("{rel}: {x}")).collect::<Vec<_>>()
    })
    .into_iter()
    .flatten()
    .collect();
    println!("проверено {total}, тревог {}", bad.len());
    assert!(bad.iter().all(|b| b.contains("ссылка на несуществующий")), "{bad:?}");
    assert!(bad.len() * 100 < total * 3, "тревог {} на {total} файлов: {bad:?}", bad.len());
}

/// Выгрузить текстуру игры в картинку и вставить обратно: заголовок и размер файла прежние,
/// а каждый мип выглядит так же.
#[test]
fn texture_import_on_real_files() {
    let data = need_game!();
    let mut files = sample(&data.join("3d"), ".dds.dvpl", 260, 60);
    files.extend(sample(&data.join("Gfx"), ".pvr.dvpl", 1, 3));
    let results = crate::jobs::par_map(files, |p| {
        let raw = vfs::load(&p).unwrap().data;
        let info = texture::parse(&raw).unwrap();
        if info.faces != 1 || info.depth > 1 {
            return None;
        }
        let show = |d: &[u8], s: &texture::Surface| picture::decode_surface(d, &info, s).unwrap();
        let top = show(&raw, info.surfaces.iter().find(|s| s.mip == 0).unwrap());
        let r = blitz_formats::bcn::import(&raw, &top).unwrap();
        assert_eq!((r.data.len(), &r.data[..info.data_offset]), (raw.len(), &raw[..info.data_offset]), "{}", p.display());
        let mips: Vec<f64> = info
            .surfaces
            .iter()
            .map(|s| {
                let (a, b) = (show(&raw, s), show(&r.data, s));
                let e: f64 = a.pixels.iter().zip(&b.pixels).map(|(x, y)| (*x as f64 - *y as f64).powi(2)).sum::<f64>() / a.pixels.len() as f64;
                if e == 0.0 { 99.0 } else { 10.0 * (65025.0 / e).log10() }
            })
            .collect();
        Some((p, info.format.name(), mips, r.notes))
    });
    let results: Vec<_> = results.into_iter().flatten().collect();
    assert!(results.len() > 20);
    for (p, format, mips, notes) in &results {
        println!("{format:14} {:?} {} {notes:?}", mips.iter().map(|m| m.round() as i32).collect::<Vec<_>>(), p.file_name().unwrap().to_string_lossy());
        // Верхний мип — та же картинка, сжатая второй раз; у остальных игра могла считать уменьшение иначе.
        assert!(mips[0] > 34.0, "{}: {mips:?}", p.display());
    }
    let mut second: Vec<f64> = results.iter().filter_map(|r| r.2.get(1).copied()).collect();
    second.sort_by(f64::total_cmp);
    assert!(second[second.len() / 2] > 28.0, "мипы: {second:?}");
}
