//! Фоновые задачи: пул потоков для пакетной обработки и одиночные задачи для интерфейса.

use std::panic::{catch_unwind, AssertUnwindSafe};
#[cfg(feature = "gui")]
use std::sync::mpsc;

pub fn threads() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4)
}

pub fn par_map<T: Send, R: Send>(items: Vec<T>, f: impl Fn(T) -> R + Sync) -> Vec<R> {
    let n = threads();
    let len = items.len();
    let items = std::sync::Mutex::new(items.into_iter().enumerate().collect::<Vec<_>>());
    let results = std::sync::Mutex::new(Vec::with_capacity(len));
    std::thread::scope(|s| {
        for _ in 0..n {
            s.spawn(|| loop {
                let next = items.lock().unwrap().pop();
                let Some((i, it)) = next else { break };
                let r = f(it);
                results.lock().unwrap().push((i, r));
            });
        }
    });
    let mut v = results.into_inner().unwrap();
    v.sort_by_key(|x| x.0);
    v.into_iter().map(|x| x.1).collect()
}

pub fn par_for_each<T: Send>(items: Vec<T>, f: impl Fn(T) + Sync) {
    par_map(items, f);
}

fn panic_text(p: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else if let Some(s) = p.downcast_ref::<&str>() {
        s.to_string()
    } else {
        "неизвестная ошибка".into()
    }
}

/// Выполнить с перехватом паники (ошибка в разборе не роняет программу).
pub fn guarded<T>(f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(p) => Err(format!("внутренняя ошибка разбора: {}", panic_text(p))),
    }
}

/// Одиночная фоновая задача для интерфейса.
#[cfg(feature = "gui")]
pub struct Job<T> {
    rx: mpsc::Receiver<Result<T, String>>,
    pub label: String,
}

#[cfg(feature = "gui")]
impl<T: Send + 'static> Job<T> {
    pub fn spawn(label: impl Into<String>, ctx: &eframe::egui::Context, f: impl FnOnce() -> Result<T, String> + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        std::thread::Builder::new()
            .name("blitz-job".into())
            .spawn(move || {
                let r = guarded(f);
                let _ = tx.send(r);
                ctx.request_repaint();
            })
            .expect("поток");
        Job { rx, label: label.into() }
    }

    /// Результат, если готов.
    pub fn poll(&mut self) -> Option<Result<T, String>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => Some(Err("задача прервана".into())),
        }
    }
}
