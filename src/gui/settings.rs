//! Настройки программы: %APPDATA%\BlitzExplorer\settings.txt (ключ=значение).

use std::path::PathBuf;

#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub data_dir: Option<PathBuf>,
    pub packs_dir: Option<PathBuf>,
    pub export_dir: Option<PathBuf>,
    pub last_open_dir: Option<PathBuf>,
    /// Скорость полёта в 3D, 1–9 (0 — не задана).
    pub fly_speed: u8,
}

fn file() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|a| PathBuf::from(a).join("BlitzExplorer").join("settings.txt"))
}

impl Settings {
    pub fn load() -> Settings {
        let mut s = Settings::default();
        if let Some(text) = file().and_then(|f| std::fs::read_to_string(f).ok()) {
            for line in text.lines() {
                let Some((k, v)) = line.split_once('=') else { continue };
                let v = v.trim();
                let p = (!v.is_empty()).then(|| PathBuf::from(v));
                match k.trim() {
                    "data" => s.data_dir = p,
                    "packs" => s.packs_dir = p,
                    "export_dir" => s.export_dir = p,
                    "last_open_dir" => s.last_open_dir = p,
                    "fly_speed" => s.fly_speed = v.parse().unwrap_or(0),
                    _ => {}
                }
            }
        }
        let (d, p) = blitz_formats::vfs::default_roots();
        if s.data_dir.as_ref().is_none_or(|x| !x.is_dir()) {
            s.data_dir = d;
        }
        if s.packs_dir.is_none() {
            s.packs_dir = p;
        }
        s
    }

    pub fn save(&self) {
        let Some(f) = file() else { return };
        if let Some(dir) = f.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let opt = |p: &Option<PathBuf>| p.as_ref().map(|x| x.display().to_string()).unwrap_or_default();
        let text = format!(
            "data={}\npacks={}\nexport_dir={}\nlast_open_dir={}\nfly_speed={}\n",
            opt(&self.data_dir),
            opt(&self.packs_dir),
            opt(&self.export_dir),
            opt(&self.last_open_dir),
            self.fly_level()
        );
        let _ = std::fs::write(f, text);
    }

    /// Скорость полёта в 3D: 1–9, по умолчанию 5.
    pub fn fly_level(&self) -> u8 {
        if (1..=9).contains(&self.fly_speed) {
            self.fly_speed
        } else {
            5
        }
    }
}
