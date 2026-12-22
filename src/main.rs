//! Blitz Explorer — просмотрщик файлов World of Tanks Blitz и менеджер модов.
//!
//! Без аргументов (или с путём к файлу) открывается окно; список консольных команд — в HELP.
//! Окно и 3D включает возможность `gui` (по умолчанию). Без неё собирается только консоль.

// То, чем пользуется одно лишь окно, в консольной сборке остаётся без дела.
#![cfg_attr(not(feature = "gui"), allow(dead_code))]

mod cli;
mod dev;
mod gltf_check;
#[cfg(feature = "gui")]
mod gui;
mod jobs;
mod modcheck;
mod modding;
mod mods;
#[cfg(feature = "gui")]
mod render3d;
mod scene3d;
mod settings;
mod sound_out;
mod sounds;
#[cfg(test)]
mod real_files_tests;

const HELP: &str = "Blitz Explorer — просмотрщик файлов World of Tanks Blitz и менеджер модов

Запуск окна:
  blitz-explorer [файл]

Консольные команды:
  dump <файл> [--hex N] [--depth D] [--max M] [--at СМЕЩЕНИЕ] [--tree]
        сводка по файлу (DVPL снимается автоматически)
  render <файл.sc2|картинка> <out.png> [--size 1600x1000] [--lod N] [--config N] [--yaw 135] [--pitch 25] [--zoom K]
         [--wire] [--wireonly] [--notex] [--nolight] [--grid] [--bbox] [--normals] [--all] [--top] [--mip N] [--face N]
        отрисовать модель или картинку в PNG без окна
      сценарий карты: [--time T] [--shoot x,y@t ...] [--hit имя@t ...] [--frame имя] [--frame-zoom K]
         [--target x,y,z --dist D] [--after-yaw град] [--after-pitch град] [--mark имя] [--pick x,y]
        --time — бой через T секунд после начала (самолёты, мельницы, червь); --shoot — выстрел в точку
        экрана (−1…1) в момент t: ломает объекты, валит деревья; --hit — попадание прямо в узел
        (имя или #номер); --frame — камера на узел (имя или #номер)
  scene-info <файл.sc2> [--node имя]
        что в сцене движется и ломается: анимации и когда они начинаются, разрушаемые объекты,
        деревья и столбы; --node — подробно про узлы с этим именем (состояния, действия)
  export-model <файл.sc2> <out.glb|out.obj> [--lod N] [--config N] [--all]
        выгрузить модель в glTF или OBJ (+ MTL и текстуры PNG)
  glb-check <файл.glb> [out.png]
        проверить .glb (структура, индексы, min/max); с out.png — ещё и отрисовать
  unpack <файл.dvpl|папка> <куда>         распаковать DVPL — один файл или всю папку
  pack <файл|папка> <куда> [--level 1..12] [--none]   упаковать в DVPL (LZ4HC, как в игре)
  verify-repack <файл.dvpl|папка> [--limit N]   проверить: распаковка → упаковка → сравнение байтов
  extract-sounds <файл.bnk|.pck|.wem> <папка> [--format wem|ogg|wav]   выгрузить звуки

Моддинг:
  diff <мод> <оригинал> [--max N]
        чем файл или папка мода отличаются от оригинала: YAML, XML, KeyedArchive и сцены — по ключам
        (+ добавлено, - убрано, ~ изменено), картинки — размер, формат, мипы
  texture-import <картинка.png> <оригинал.dds> <out.dds>
        вставить картинку в текстуру: сжатие (BC1–BC7), размер и мипы — как у оригинала
  check-mods [--files] [--deep]
        найти в Data и packs файлы не от разработчиков, разложить по модам, отметить битые и устаревшие;
        --files — перечислить все, --deep — сверить содержимое каждого файла игры (долго)
  mod list
  mod install <папка с mod.json> [--dry-run] [--force]
  mod uninstall <имя|номер>
        менеджер модов; --dry-run — только проверить, --force — ставить мод от другой большой версии игры
  check-mods и mod понимают --packs <папка> и --data <папка>, если игра лежит не там, где обычно

Программа только читает файлы игры. Единственное исключение — mod install и mod uninstall: они меняют
папку packs, сохраняя копии заменённых файлов. В папку Data программа не пишет никогда.";

#[cfg(all(windows, feature = "gui"))]
fn detach_own_console() {
    // Если консоль создана только для нас (запуск двойным щелчком) — закрыть её.
    extern "system" {
        fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32;
        fn FreeConsole() -> i32;
    }
    unsafe {
        let mut buf = [0u32; 4];
        if GetConsoleProcessList(buf.as_mut_ptr(), 4) == 1 {
            FreeConsole();
        }
    }
}

#[cfg(all(not(windows), feature = "gui"))]
fn detach_own_console() {}

#[cfg(feature = "gui")]
fn open_window(file: &str) -> Result<(), String> {
    detach_own_console();
    gui::run((!file.is_empty()).then(|| std::path::PathBuf::from(file)))
}

#[cfg(not(feature = "gui"))]
fn open_window(file: &str) -> Result<(), String> {
    if file.is_empty() {
        println!("{HELP}");
        return Ok(());
    }
    Err(format!("неизвестная команда «{file}». Эта сборка без окна; список команд: blitz-explorer help"))
}

fn main() {
    // Обрыв канала вывода (например, «| more») — не ошибка.
    std::panic::set_hook(Box::new(|info| {
        let msg = info
            .payload()
            .downcast_ref::<String>()
            .map(|s| s.as_str())
            .or_else(|| info.payload().downcast_ref::<&str>().copied())
            .unwrap_or("");
        if msg.contains("failed printing to std") {
            std::process::exit(0);
        }
        eprintln!("Ошибка: {info}");
    }));
    let args: Vec<String> = std::env::args().skip(1).collect();
    let cmd = args.first().map(|s| s.as_str()).unwrap_or("");
    let rest = if args.is_empty() { &args[..] } else { &args[1..] };
    let r = match cmd {
        "dump" => cli::cmd_dump(rest),
        "render" => cli::cmd_render(rest),
        "unpack" | "unpack-dir" => cli::cmd_unpack(rest),
        "pack" => cli::cmd_pack(rest),
        "verify-repack" => cli::cmd_verify_repack(rest),
        "diff" => modding::cmd_diff(rest),
        "texture-import" => modding::cmd_texture_import(rest),
        "check-mods" => modding::cmd_check_mods(rest),
        "mod" => modding::cmd_mod(rest),
        "extract-sounds" => cli::cmd_extract_sounds(rest),
        "export-model" => cli::cmd_export_model(rest),
        "scene-info" => cli::cmd_scene_info(rest),
        "survey-footers" => Ok(dev::survey_footers()),
        "survey-dvpl" => Ok(dev::survey_dvpl()),
        "survey-tex" => Ok(dev::survey_tex()),
        "survey-models" => Ok(dev::survey_models()),
        "survey-audio" => Ok(dev::survey_audio()),
        "survey-sound-names" => Ok(dev::survey_sound_names()),
        "sound-check" => dev::sound_check(),
        "find-tex" => Ok(dev::find_tex(rest.first().map(|s| s.as_str()).unwrap_or(""))),
        "contact" => dev::contact(rest),
        "scene-parts" => dev::scene_parts(rest),
        "survey-scenes" => dev::survey_scenes(rest),
        "pivot-stats" => dev::pivot_stats(rest),
        "skel-dump" => dev::skel_dump(rest),
        "survey-anim" => dev::survey_anim(rest),
        "terrain-fit" => dev::terrain_fit(rest),
        "glb-check" => gltf_check::glb_check(rest),
        "help" | "--help" | "-h" | "/?" => {
            println!("{HELP}");
            Ok(())
        }
        _ => {
            if !cmd.is_empty() && cmd.starts_with('-') {
                Err(format!("неизвестный ключ «{cmd}»\n\n{HELP}"))
            } else {
                open_window(cmd)
            }
        }
    };
    if let Err(e) = r {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
