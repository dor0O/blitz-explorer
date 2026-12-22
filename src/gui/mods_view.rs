//! Менеджер модов: список установленных, установка из папки, удаление с возвратом прежних файлов.
//! Само окно в папку игры не пишет — это делает `crate::mods` после кнопки «Установить мод».

use std::path::PathBuf;

use eframe::egui::{self, Color32, RichText};

use super::Shared;
use crate::jobs::Job;
use crate::mods::{self, Game, Installed, Plan};
use crate::settings::Settings;

const WARN: Color32 = Color32::from_rgb(240, 180, 80);

/// Что человек подтвердил кнопкой.
pub enum Action {
    Install(Game, Plan, bool),
    Uninstall(Installed),
}

#[derive(Default)]
pub struct ModsView {
    pub open: bool,
    game: Option<Result<Game, String>>,
    installed: Vec<(Installed, Vec<String>)>,
    /// Проверка выбранной папки идёт в фоне: большой мод читается не сразу.
    checking: Option<Job<Plan>>,
    plan: Option<Plan>,
    error: Option<String>,
    consent: bool,
    /// Мод, для которого ждём ответа «точно удалить?».
    remove: Option<usize>,
}

impl ModsView {
    /// Перечитать игру и список модов. Возвращает предупреждение, если моды не подходят к игре.
    pub fn refresh(&mut self, settings: &Settings) -> Option<String> {
        let game = Game::from_settings(settings);
        self.installed = match &game {
            Ok(g) => mods::list(g).into_iter().map(|m| (m.problems(g.version), m)).map(|(p, m)| (m, p)).collect(),
            Err(_) => Vec::new(),
        };
        self.remove = None;
        self.game = Some(game);
        let bad: Vec<&str> = self.installed.iter().filter(|m| !m.1.is_empty()).map(|m| m.0.info.name.as_str()).collect();
        (!bad.is_empty()).then(|| format!("Проверьте моды (кнопка «Моды» вверху): {}", bad.join(", ")))
    }

    /// Проверить папку мода и показать, что будет установлено.
    pub fn choose(&mut self, ctx: &egui::Context, dir: PathBuf) {
        (self.plan, self.error, self.consent) = (None, None, false);
        if let Some(Ok(g)) = self.game.clone() {
            self.checking = Some(Job::spawn("Проверка мода", ctx, move || mods::plan(&g, &dir)));
        }
    }

    pub fn show(&mut self, ctx: &egui::Context, shared: &mut Shared, busy: bool) -> Option<Action> {
        if let Some(r) = self.checking.as_mut().and_then(|j| j.poll()) {
            self.checking = None;
            match r {
                Ok(p) => self.plan = Some(p),
                Err(e) => self.error = Some(e),
            }
        }
        if !self.open {
            return None;
        }
        let (mut open, mut action) = (true, None);
        let place = ctx.content_rect().center() - egui::vec2(320.0, 260.0);
        egui::Window::new("Менеджер модов").open(&mut open).collapsible(false).default_width(640.0).default_pos(place).show(ctx, |ui| {
            let game = match &self.game {
                Some(Ok(g)) => g.clone(),
                Some(Err(e)) => {
                    ui.colored_label(WARN, format!("⚠ {e}"));
                    return;
                }
                None => return,
            };
            let version = game.version.map(|v| v.to_string()).unwrap_or_else(|| "неизвестна".into());
            ui.label(RichText::new(format!("Версия игры: {version}. Моды ставятся в {}", game.packs.display())).weak());
            ui.add_space(4.0);
            self.installed_ui(ui, busy, &mut action);
            ui.separator();
            if let Some(p) = self.plan.take() {
                self.plan_ui(ui, game, p, busy, &mut action);
                return;
            }
            ui.horizontal(|ui| {
                if ui.add_enabled(!busy && self.checking.is_none(), egui::Button::new("Выбрать папку мода…")).clicked() {
                    let mut d = rfd::FileDialog::new().set_title("Папка мода (в ней лежит mod.json)");
                    if let Some(dir) = &shared.settings.last_open_dir {
                        d = d.set_directory(dir);
                    }
                    if let Some(dir) = d.pick_folder() {
                        self.choose(ui.ctx(), dir);
                    }
                }
                if self.checking.is_some() {
                    ui.spinner();
                    ui.label("Проверяю мод…");
                } else {
                    ui.label(RichText::new("Сначала мод только проверяется, игра не меняется.").weak());
                }
            });
            if let Some(e) = &self.error {
                ui.colored_label(WARN, format!("⚠ {e}"));
            }
        });
        self.open = open;
        action
    }

    fn installed_ui(&mut self, ui: &mut egui::Ui, busy: bool, action: &mut Option<Action>) {
        if self.installed.is_empty() {
            ui.label("Установленных модов нет.");
        }
        egui::ScrollArea::vertical().id_salt("mods_installed").max_height(260.0).show(ui, |ui| {
            for (i, (m, problems)) in self.installed.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.strong(&m.info.name);
                    ui.label(&m.info.version);
                    ui.label(RichText::new(format!("для игры {} · файлов {} · установлен {}", m.info.game_version, m.files.len(), mods::date_text(m.installed_at))).weak());
                    if self.remove != Some(i) && ui.add_enabled(!busy, egui::Button::new("Удалить").small()).clicked() {
                        self.remove = Some(i);
                    }
                });
                for p in problems {
                    ui.colored_label(WARN, format!("⚠ {p}"));
                }
                if self.remove == Some(i) {
                    ui.horizontal(|ui| {
                        ui.label("Убрать мод и вернуть прежние файлы? Игра должна быть закрыта.");
                        if ui.add_enabled(!busy, egui::Button::new("Да, удалить")).clicked() {
                            *action = Some(Action::Uninstall(m.clone()));
                        }
                        if ui.button("Отмена").clicked() {
                            self.remove = None;
                        }
                    });
                }
            }
        });
    }

    /// Проверенный мод перед установкой: что изменится и о чём стоит знать.
    fn plan_ui(&mut self, ui: &mut egui::Ui, game: Game, p: Plan, busy: bool, action: &mut Option<Action>) {
        ui.heading(format!("{} {}", p.info.name, p.info.version));
        if !p.info.author.is_empty() {
            ui.label(format!("Автор: {}", p.info.author));
        }
        if !p.info.description.is_empty() {
            ui.label(&p.info.description);
        }
        let replaced = p.files.iter().filter(|f| f.replaces).count();
        let copies = if replaced > 0 { " (их копии сохранятся)" } else { "" };
        ui.label(format!("Для игры {}. Файлов: {}, из них заменят имеющиеся в packs: {replaced}{copies}.", p.info.game_version, p.files.len()));
        if p.previous.is_some() {
            ui.label("Этот мод уже установлен — новая версия встанет на место прежней.");
        }
        for w in &p.warnings {
            ui.colored_label(WARN, format!("⚠ {w}"));
        }
        egui::ScrollArea::vertical().id_salt("mods_files").max_height(180.0).auto_shrink([false, true]).show(ui, |ui| {
            for f in p.files.iter().take(500) {
                ui.label(RichText::new(format!("{} {}", if f.replaces { "заменит " } else { "добавит " }, f.rel)).monospace().small());
            }
            if p.files.len() > 500 {
                ui.label(format!("… и ещё {}", p.files.len() - 500));
            }
        });
        ui.add_space(4.0);
        if p.needs_consent {
            ui.checkbox(&mut self.consent, "Понимаю, что мод от другой версии игры, всё равно установить");
        }
        ui.label(RichText::new("Перед установкой закройте игру. Вернуть всё как было можно кнопкой «Удалить».").weak());
        let (mut install, mut cancel) = (false, false);
        ui.horizontal(|ui| {
            install = ui.add_enabled(!busy && (!p.needs_consent || self.consent), egui::Button::new(RichText::new("Установить мод").strong())).clicked();
            cancel = ui.button("Отмена").clicked();
        });
        if install {
            *action = Some(Action::Install(game, p, self.consent));
        } else if !cancel {
            self.plan = Some(p);
        }
    }
}
