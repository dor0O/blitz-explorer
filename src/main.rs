//! Blitz Explorer — просмотрщик файлов World of Tanks Blitz (только чтение).
//!
//! Без аргументов (или с путём к файлу) открывается окно. Консольные команды:
//! dump, render, scene-info, export-model, unpack, unpack-dir, pack, verify-repack, extract-sounds.

mod cli;
mod dev;
mod gltf_check;
mod gui;
mod jobs;
mod render3d;
mod scene3d;
mod sound_out;
mod sounds;
#[cfg(test)]
mod real_files_tests;

const HELP: &str = "Blitz Explorer — просмотрщик файлов World of Tanks Blitz (только чтение)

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
  unpack <файл.dvpl> <папка|файл>         распаковать DVPL
  unpack-dir <папка> <папка_назначения>   распаковать всю папку
  pack <файл> <папка|файл.dvpl> [--level 1..12] [--none]   упаковать в DVPL (LZ4HC)
  verify-repack <файл.dvpl|папка> [--limit N]   проверить: распаковка → упаковка → сравнение байтов
  extract-sounds <файл.bnk|.pck|.wem> <папка> [--format wem|ogg|wav]   выгрузить звуки

Запись в папки игры (Data, packs) запрещена.";

#[cfg(windows)]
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

#[cfg(not(windows))]
fn detach_own_console() {}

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
        "unpack" => cli::cmd_unpack(rest),
        "unpack-dir" => cli::cmd_unpack_dir(rest),
        "pack" => cli::cmd_pack(rest),
        "verify-repack" => cli::cmd_verify_repack(rest),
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
                detach_own_console();
                let file = (!cmd.is_empty()).then(|| std::path::PathBuf::from(cmd));
                gui::run(file)
            }
        }
    };
    if let Err(e) = r {
        eprintln!("{e}");
        std::process::exit(1);
    }
}
