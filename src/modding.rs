//! Консольные команды для моддинга: diff, texture-import, check-mods, mod.

use std::path::{Path, PathBuf};

use blitz_formats::dump::Kind;
use blitz_formats::keydiff::{self, What};
use blitz_formats::{bcn, dump, dvpl, picture, texture, util, vfs};

use crate::cli::{arg_val, collect_files, has_flag, out_path, positional, read_unpacked, write_out};
use crate::mods::{self, Game};
use crate::settings::Settings;

/// Файл игры с таким же путём: с «.dvpl» или без.
fn counterpart(root: &Path, rel: &str) -> Option<PathBuf> {
    let plain = dvpl::strip_dvpl_suffix(rel).unwrap_or(rel);
    [format!("{plain}.dvpl"), plain.to_string()].iter().find_map(|n| vfs::find_ci(root, n)).filter(|p| p.is_file())
}

/// Папка с файлами игры внутри мода: сам мод или его `Data`.
fn mod_root(dir: &Path) -> PathBuf {
    vfs::find_ci(dir, "Data").filter(|d| d.is_dir()).unwrap_or_else(|| dir.to_path_buf())
}

pub fn cmd_diff(args: &[String]) -> Result<(), String> {
    let pos = positional(args, &["--max"]);
    let (Some(new), Some(old)) = (pos.first(), pos.get(1)) else {
        return Err("использование: diff <мод> <оригинал> [--max N]   (файлы или папки)".into());
    };
    let (new, old) = (Path::new(new), Path::new(old));
    let limit = |default: usize| match arg_val(args, "--max").and_then(|s| s.parse().ok()) {
        Some(0) => usize::MAX,
        Some(n) => n,
        None => default,
    };
    for p in [new, old] {
        if !p.exists() {
            return Err(format!("нет такого файла или папки: {}", p.display()));
        }
    }
    if !new.is_dir() {
        // Оригинал можно указать папкой Data: файл в ней ищется по хвосту пути мода.
        let original = if old.is_dir() {
            let full = std::path::absolute(new).unwrap_or_else(|_| new.to_path_buf()).to_string_lossy().replace('\\', "/");
            let parts: Vec<&str> = full.split('/').collect();
            (1..parts.len()).find_map(|i| counterpart(old, &parts[i..].join("/"))).ok_or(format!("в папке {} нет такого файла", old.display()))?
        } else {
            old.to_path_buf()
        };
        println!("{} — оригинал {}", new.display(), original.display());
        for l in compare_files(new, &original, limit(200))? {
            println!("{l}");
        }
        return Ok(());
    }
    if !old.is_dir() {
        return Err("мод — папка, значит и оригинал должен быть папкой".into());
    }
    let (root, old) = (mod_root(new), mod_root(old));
    let mut files = Vec::new();
    collect_files(&root, "", &mut files);
    files.sort();
    let max = limit(12);
    let results = crate::jobs::par_map(files, |p| {
        let rel = p.strip_prefix(&root).unwrap_or(&p).to_string_lossy().replace('\\', "/");
        let r = counterpart(&old, &rel).map(|o| crate::jobs::guarded(|| compare_files(&p, &o, max)));
        (rel, r)
    });
    let (mut same, mut changed, mut added, mut failed) = (0, 0, 0, 0);
    for (rel, r) in results {
        match r {
            None => {
                added += 1;
                println!("{rel}\n  нового файла нет в оригинале");
            }
            Some(Ok(lines)) if lines == [SAME] => same += 1,
            Some(Ok(lines)) => {
                changed += 1;
                println!("{rel}\n{}", lines.join("\n"));
            }
            Some(Err(e)) => {
                failed += 1;
                println!("{rel}\n  ⚠ {e}");
            }
        }
    }
    println!("\nИзменено файлов: {changed}, добавлено: {added}, без изменений: {same}, не прочитано: {failed}");
    Ok(())
}

const SAME: &str = "  без изменений";

/// Отличия файла мода от оригинала, готовыми строками.
fn compare_files(new: &Path, old: &Path, max: usize) -> Result<Vec<String>, String> {
    let (n, o) = (read_unpacked(new)?.data, read_unpacked(old)?.data);
    Ok(compare(&new.to_string_lossy(), &n, &o, max))
}

fn compare(name: &str, new: &[u8], old: &[u8], max: usize) -> Vec<String> {
    if new == old {
        return vec![SAME.into()];
    }
    let (kn, ko) = (dump::detect(name, new), dump::detect(name, old));
    let sizes = format!("  размер файла: {} → {}", util::human_size(old.len() as u64), util::human_size(new.len() as u64));
    let mut out = Vec::new();
    if matches!((kn, ko), (Kind::Texture | Kind::Image, Kind::Texture | Kind::Image)) {
        match (Look::of(name, old, ko), Look::of(name, new, kn)) {
            (Ok(a), Ok(b)) => return a.changes(&b),
            (a, b) => out.extend([("оригинал", a.err()), ("мод", b.err())].into_iter().filter_map(|(w, e)| Some(format!("  ⚠ {w} не читается: {}", e?)))),
        }
    } else if kn != ko {
        out.push(format!("  другой тип файла: {} → {}", ko.label(), kn.label()));
    } else if let (Some(a), Some(b)) = (keydiff::parse(name, old, ko), keydiff::parse(name, new, kn)) {
        let (a, b) = match (a, b) {
            (Ok(a), Ok(b)) => (a, b),
            (a, b) => {
                out.extend([("оригинал", a.err()), ("мод", b.err())].into_iter().filter_map(|(w, e)| Some(format!("  ⚠ {w} не разбирается по ключам: {}", e?))));
                if !matches!(kn, Kind::Text | Kind::Sprite) {
                    out.push(sizes);
                    return out;
                }
                (keydiff::from_lines(&util::decode_text(old)), keydiff::from_lines(&util::decode_text(new)))
            }
        };
        let changes = keydiff::diff(&a, &b, 160);
        if changes.is_empty() {
            out.push("  значения те же, отличается только оформление".into());
        }
        let count = |w: What| changes.iter().filter(|c| c.what == w).count();
        if changes.len() > max {
            out.push(format!("  изменено {}, добавлено {}, убрано {} — показаны первые {max}", count(What::Changed), count(What::Added), count(What::Removed)));
        }
        out.extend(changes.iter().take(max).map(|c| match c.what {
            What::Added => format!("  + {}: {}", c.path, c.new),
            What::Removed => format!("  - {}: {}", c.path, c.old),
            What::Changed => format!("  ~ {}: {} → {}", c.path, c.old, c.new),
            What::Order => format!("  ~ {}: другой порядок", c.path),
        }));
        return out;
    }
    out.push(sizes);
    out
}

/// Главное о картинке или текстуре.
struct Look {
    size: (u32, u32),
    format: String,
    mips: u32,
    faces: u32,
    top: picture::RgbaImage,
}

impl Look {
    fn of(name: &str, data: &[u8], kind: Kind) -> Result<Look, String> {
        if kind == Kind::Image {
            let (img, meta) = picture::decode_image(data, &vfs::ext_of(name)).map_err(|e| e.to_string())?;
            return Ok(Look { size: (img.width, img.height), format: meta.kind.into(), mips: 1, faces: 1, top: img });
        }
        let i = texture::parse(data).map_err(|e| e.to_string())?;
        let s = i.surfaces.iter().find(|s| s.mip == 0 && s.face == 0).ok_or("нет поверхностей")?;
        let top = picture::decode_surface(data, &i, s).map_err(|e| e.to_string())?;
        Ok(Look { size: (i.width, i.height), format: format!("{} {}{}", i.container, i.format.name(), if i.srgb { " sRGB" } else { "" }), mips: i.mips, faces: i.faces, top })
    }

    /// `self` — оригинал, `b` — мод.
    fn changes(&self, b: &Look) -> Vec<String> {
        let mut out = Vec::new();
        let mut line = |what: &str, x: String, y: String| {
            out.push(if x == y { format!("  {what}: {x}") } else { format!("  {what}: {x} → {y}") });
        };
        line("размер", format!("{}×{}", self.size.0, self.size.1), format!("{}×{}", b.size.0, b.size.1));
        line("формат", self.format.clone(), b.format.clone());
        line("мипов", self.mips.to_string(), b.mips.to_string());
        if (self.faces, b.faces) != (1, 1) {
            line("граней", self.faces.to_string(), b.faces.to_string());
        }
        if self.size == b.size {
            let n = self.top.pixels.chunks_exact(4).zip(b.top.pixels.chunks_exact(4)).filter(|(x, y)| x != y).count();
            out.push(match n {
                0 => "  изображение то же".into(),
                n => format!("  изображение: изменено {:.1} % пикселей", n as f64 * 100.0 / (self.top.pixels.len() / 4) as f64),
            });
        }
        out
    }
}

pub fn cmd_texture_import(args: &[String]) -> Result<(), String> {
    let pos = positional(args, &[]);
    let [png, original, out] = pos.as_slice() else {
        return Err("использование: texture-import <картинка.png> <оригинал.dds> <out.dds>   (файлы .dvpl тоже подходят)".into());
    };
    let (png, original) = (Path::new(png), Path::new(original));
    let img = picture::decode_image(&read_unpacked(png)?.data, &vfs::ext_of(&png.to_string_lossy())).map_err(|e| format!("{}: {e}", png.display()))?.0;
    let r = bcn::import(&read_unpacked(original)?.data, &img)?;
    for n in &r.notes {
        eprintln!("⚠ {n}");
    }
    let target = out_path(Path::new(out), original, false, false);
    let pack = dvpl::strip_dvpl_suffix(&target.to_string_lossy()).is_some();
    let bytes = if pack { dvpl::encode(&r.data, dvpl::Compression::Lz4Hc).map_err(|e| e.to_string())? } else { r.data.clone() };
    write_out(&target, &bytes)?;
    let i = texture::parse(&r.data).map_err(|e| e.to_string())?;
    println!("{} → {}\nкак у оригинала: {} {}{}, {}×{}, мипов {}", png.display(), target.display(), i.container, i.format.name(), if i.srgb { " sRGB" } else { "" }, i.width, i.height, i.mips);
    Ok(())
}

/// Игра из ключей `--data` и `--packs`, а без них — из настроек программы.
fn game_of(args: &[String]) -> Result<Game, String> {
    let mut s = Settings::load();
    if let Some(p) = arg_val(args, "--packs") {
        // Чужую папку packs нельзя сверять с Data установленной игры.
        s.packs_dir = Some(PathBuf::from(p));
        s.data_dir = arg_val(args, "--data").map(PathBuf::from);
    } else if let Some(d) = arg_val(args, "--data") {
        s.data_dir = Some(PathBuf::from(d));
    }
    if let Some(d) = s.data_dir.as_ref().filter(|d| !d.is_dir()) {
        return Err(format!("папка Data не найдена: {}", d.display()));
    }
    Game::from_settings(&s)
}

pub fn cmd_check_mods(args: &[String]) -> Result<(), String> {
    let game = game_of(args)?;
    let r = crate::modcheck::check(&game, has_flag(args, "--deep"), &|s| eprintln!("{s}"))?;
    print!("{}", r.text(has_flag(args, "--files")));
    Ok(())
}

const MOD_USAGE: &str = "использование:
  mod list                         установленные моды
  mod install <папка> [--dry-run] [--force]
  mod uninstall <имя|номер>
Другая игра: --packs <папка> [--data <папка>]";

pub fn cmd_mod(args: &[String]) -> Result<(), String> {
    let pos = positional(args, &["--data", "--packs"]);
    let what = |usage: &str| pos.get(1).cloned().ok_or(usage.to_string());
    match pos.first().map(|s| s.as_str()) {
        Some("list") => {
            print!("{}", list_text(&game_of(args)?));
            Ok(())
        }
        Some("install") => {
            let dir = what("использование: mod install <папка> [--dry-run] [--force]")?;
            let game = game_of(args)?;
            let plan = mods::plan(&game, Path::new(&dir))?;
            print!("{}", plan_text(&plan));
            if has_flag(args, "--dry-run") {
                println!("Это проверка: ничего не записано.");
                return Ok(());
            }
            if plan.needs_consent && !has_flag(args, "--force") {
                return Err("Мод не установлен. Если уверены, повторите с ключом --force.".into());
            }
            println!("{}", mods::install(&game, &plan, has_flag(args, "--force"), &|_| {})?);
            Ok(())
        }
        Some("uninstall") => {
            let name = what("использование: mod uninstall <имя|номер>")?;
            let game = game_of(args)?;
            println!("{}", mods::uninstall(&mods::find(&game, &name)?, &|_| {})?);
            Ok(())
        }
        _ => Err(MOD_USAGE.into()),
    }
}

pub fn plan_text(p: &mods::Plan) -> String {
    let i = &p.info;
    let mut s = format!("Мод «{}»", i.name);
    for (label, v) in [("версия", &i.version), ("автор", &i.author), ("для игры", &i.game_version)] {
        if !v.is_empty() {
            s += &format!(", {label} {v}");
        }
    }
    s += &format!("\n{}Файлов: {}, из них заменят имеющиеся в packs: {}\n", if i.description.is_empty() { String::new() } else { format!("{}\n", i.description) }, p.files.len(), p.files.iter().filter(|f| f.replaces).count());
    for w in &p.warnings {
        s += &format!("⚠ {w}\n");
    }
    s
}

pub fn list_text(game: &Game) -> String {
    let all = mods::list(game);
    if all.is_empty() {
        return format!("Установленных модов нет. Папка: {}\n", game.packs.display());
    }
    let mut s = String::new();
    for (n, m) in all.iter().enumerate() {
        let version = if m.info.version.is_empty() { String::new() } else { format!(" {}", m.info.version) };
        s += &format!("{}. {}{version} — для игры {}, файлов {}, установлен {}\n", n + 1, m.info.name, m.info.game_version, m.files.len(), mods::date_text(m.installed_at));
        for p in m.problems(game.version) {
            s += &format!("   ⚠ {p}\n");
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use blitz_formats::testdata::dds;

    fn cmp(name: &str, new: &[u8], old: &[u8]) -> Vec<String> {
        compare(name, new, old, 5)
    }

    #[test]
    fn diff_lines_by_type() {
        assert_eq!(cmp("a.yaml", b"a: 1", b"a: 1"), [SAME]);
        assert_eq!(cmp("a.yaml.dvpl", b"a: 2\nb: 3\n", b"a: 1\nc: 4\n"), ["  ~ a: 1 → 2", "  - c: 4", "  + b: 3"]);
        assert_eq!(cmp("a.yaml", b"a:   1 # x\n", b"a: 1\n"), ["  значения те же, отличается только оформление"]);
        assert_eq!(cmp("a.xml", b"<r><t>2</t></r>", b"<r><t>1</t></r>"), ["  ~ t: 1 → 2"]);
        // Сломанный YAML сравнивается построчно, с предупреждением.
        let broken = cmp("a.yaml", b"a: [1\nb: }\n", b"a: 1\n");
        assert!(broken[0].contains("мод не разбирается") && broken.iter().any(|l| l.contains("[2]")), "{broken:?}");
        let many: String = (0..9).map(|i| format!("k{i}: {i}\n")).collect();
        let long = cmp("a.yaml", many.as_bytes(), b"z: 1\n");
        assert_eq!((long.len(), long[0].as_str()), (6, "  изменено 0, добавлено 9, убрано 1 — показаны первые 5"));
        assert_eq!(cmp("a.bin", &[0, 1, 2, 255], &[0, 9]), ["  размер файла: 2 Б → 4 Б"]);
    }

    #[test]
    fn diff_of_textures() {
        let (small, big) = (dds(71, 16, 16, 8, 1), dds(98, 32, 16, 16, 1));
        assert_eq!(cmp("x.dds", &big, &small)[..3], ["  размер: 16×16 → 32×16".to_string(), "  формат: DDS BC1 (DXT1) → DDS BC7".into(), "  мипов: 5 → 6".into()]);
        let mut other = small.clone();
        other[148] = 0xFF; // цвет первого блока
        assert_eq!(cmp("x.dds", &other, &small).last().unwrap(), "  изображение: изменено 6.2 % пикселей");
    }

    #[test]
    fn texture_import_command() {
        let dir = std::env::temp_dir().join(format!("blitz-import-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = |n: &str| dir.join(n).to_string_lossy().to_string();
        let old = dds(98, 32, 16, 16, 1);
        std::fs::write(path("old.dds.dvpl"), dvpl::encode(&old, dvpl::Compression::Lz4Hc).unwrap()).unwrap();
        let red = blitz_formats::picture::RgbaImage { width: 64, height: 32, pixels: [200, 30, 40, 255].repeat(64 * 32) };
        std::fs::write(path("new.png"), red.to_png().unwrap()).unwrap();
        cmd_texture_import(&[path("new.png"), path("old.dds.dvpl"), path("out.dds.dvpl")]).unwrap();
        let new = read_unpacked(Path::new(&path("out.dds.dvpl"))).unwrap().data;
        assert_eq!((new.len(), &new[..148]), (old.len(), &old[..148]), "размер и заголовок как у оригинала");
        let info = texture::parse(&new).unwrap();
        let img = picture::decode_surface(&new, &info, &info.surfaces[0]).unwrap();
        assert_eq!((img.width, img.height), (32, 16));
        assert!(img.pixels.chunks_exact(4).all(|p| p.iter().zip([200u8, 30, 40, 255]).all(|(a, b)| a.abs_diff(b) <= 2)));
        assert!(cmd_texture_import(&[path("new.png"), path("new.png"), path("x.dds")]).is_err(), "оригинал — не текстура игры");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
