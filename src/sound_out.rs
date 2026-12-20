//! Проигрывание WAV из памяти через winmm (PlaySoundW): без сторонних библиотек
//! и без сетевых запросов. Буфер звука живёт здесь, пока звук может играть.

use std::sync::{Arc, Mutex};

static CURRENT: Mutex<Option<Arc<Vec<u8>>>> = Mutex::new(None);

#[cfg(windows)]
mod sys {
    #[link(name = "winmm")]
    extern "system" {
        pub fn PlaySoundW(sound: *const u16, module: *mut core::ffi::c_void, flags: u32) -> i32;
    }
    pub const SND_ASYNC: u32 = 0x0001;
    pub const SND_NODEFAULT: u32 = 0x0002;
    pub const SND_MEMORY: u32 = 0x0004;
}

/// Начать проигрывание (предыдущий звук останавливается).
pub fn play(wav: Arc<Vec<u8>>) -> Result<(), String> {
    let mut cur = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(windows)]
    unsafe {
        // Сначала остановить старый звук, и только потом отпустить его буфер.
        sys::PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0);
        *cur = None;
        let ok = sys::PlaySoundW(wav.as_ptr() as *const u16, std::ptr::null_mut(), sys::SND_MEMORY | sys::SND_ASYNC | sys::SND_NODEFAULT);
        if ok == 0 {
            return Err("Windows не смогла проиграть звук (нет устройства вывода?)".into());
        }
        *cur = Some(wav);
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = wav;
        *cur = None;
        Err("прослушивание есть только в Windows".into())
    }
}

/// Остановить звук.
pub fn stop() {
    let mut cur = CURRENT.lock().unwrap_or_else(|e| e.into_inner());
    #[cfg(windows)]
    unsafe {
        sys::PlaySoundW(std::ptr::null(), std::ptr::null_mut(), 0);
    }
    *cur = None;
}
