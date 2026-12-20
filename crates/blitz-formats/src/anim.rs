//! Скелетная анимация DAVA — файлы `.anim` («DVAF»). Формат разобран по настоящим
//! файлам 11.22 (светофор traffic_light_sw2.anim, червь worm_main.anim; проверка
//! всех файлов игры — служебная команда `survey-anim`).
//!
//! Заголовок, 16 байт: «DVAF», u32 версия (1), u32 CRC32 данных, u32 размер данных.
//! Данные:
//! * f32 длительность, u32 число узлов (костей);
//! * у узла — uid («node-Bone.001», по нему кость скелета находит свою дорожку) и имя
//!   («Bone.001»): строки с нулём, выровненные по 4 байтам; затем дорожка «DVAT»:
//!   u32 число каналов; у канала u8 цель (0 — положение, 1 — поворот, 2 — масштаб)
//!   и 3 байта выравнивания, затем «DVAC»: u8 размерность, u8 интерполяция, 2 байта,
//!   u32 число ключей и ключи подряд — f32 время и значение;
//! * в конце — метки: u32 число, у метки строка и f32 время.
//!
//! Значения костей — относительно родительской кости (у корневой — относительно
//! сущности), как `localSpaceTransforms` в DAVA.

use crate::sc2::trs_matrix;
use crate::util::{FormatError, Reader, Result};

pub const SIGNATURE: &[u8; 4] = b"DVAF";

/// Цель канала дорожки.
pub mod target {
    pub const POSITION: u8 = 0;
    pub const ORIENTATION: u8 = 1;
    pub const SCALE: u8 = 2;
}

/// Канал: ключи одной величины кости.
#[derive(Debug, Clone, Default)]
pub struct Channel {
    pub target: u8,
    /// Сколько чисел в значении (положение 3, поворот 4, масштаб 1 или 3).
    pub dim: usize,
    /// Интерполяция из файла (0 у положения, 1 у поворота — на всех файлах 11.22).
    pub interp: u8,
    pub times: Vec<f32>,
    /// Значения подряд, по `dim` на ключ.
    pub values: Vec<f32>,
}

/// Дорожка одной кости.
#[derive(Debug, Clone, Default)]
pub struct Track {
    pub uid: String,
    pub name: String,
    pub channels: Vec<Channel>,
}

#[derive(Debug, Clone, Default)]
pub struct Clip {
    pub version: u32,
    pub duration: f32,
    pub tracks: Vec<Track>,
    /// Метки времени (имя, секунда).
    pub markers: Vec<(String, f32)>,
    /// Что в файле не так (разбор при этом не прерывается).
    pub warnings: Vec<String>,
}

/// Положение, поворот (кватернион x, y, z, w) и масштаб.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Trs {
    pub t: [f32; 3],
    pub q: [f32; 4],
    pub s: [f32; 3],
}

impl Default for Trs {
    fn default() -> Self {
        Trs { t: [0.0; 3], q: [0.0, 0.0, 0.0, 1.0], s: [1.0; 3] }
    }
}

impl Trs {
    pub fn matrix(&self) -> [f32; 16] {
        trs_matrix(self.t, self.q, self.s)
    }

    /// Разложить матрицу (столбцовое хранение, перенос в 12..14) на перенос, поворот, масштаб.
    pub fn from_matrix(m: &[f32; 16]) -> Trs {
        let len = |c: usize| (m[c * 4] * m[c * 4] + m[c * 4 + 1] * m[c * 4 + 1] + m[c * 4 + 2] * m[c * 4 + 2]).sqrt();
        let mut s = [len(0), len(1), len(2)];
        let det = m[0] * (m[5] * m[10] - m[9] * m[6]) - m[4] * (m[1] * m[10] - m[9] * m[2]) + m[8] * (m[1] * m[6] - m[5] * m[2]);
        if det < 0.0 {
            s[0] = -s[0];
        }
        // r(строка, столбец) поворота без масштаба.
        let r = |row: usize, col: usize| if s[col].abs() > 1e-12 { m[col * 4 + row] / s[col] } else { 0.0 };
        let trace = r(0, 0) + r(1, 1) + r(2, 2);
        let q = if trace > 0.0 {
            let k = (trace + 1.0).sqrt() * 2.0;
            [(r(2, 1) - r(1, 2)) / k, (r(0, 2) - r(2, 0)) / k, (r(1, 0) - r(0, 1)) / k, 0.25 * k]
        } else if r(0, 0) > r(1, 1) && r(0, 0) > r(2, 2) {
            let k = (1.0 + r(0, 0) - r(1, 1) - r(2, 2)).max(1e-12).sqrt() * 2.0;
            [0.25 * k, (r(0, 1) + r(1, 0)) / k, (r(0, 2) + r(2, 0)) / k, (r(2, 1) - r(1, 2)) / k]
        } else if r(1, 1) > r(2, 2) {
            let k = (1.0 + r(1, 1) - r(0, 0) - r(2, 2)).max(1e-12).sqrt() * 2.0;
            [(r(0, 1) + r(1, 0)) / k, 0.25 * k, (r(1, 2) + r(2, 1)) / k, (r(0, 2) - r(2, 0)) / k]
        } else {
            let k = (1.0 + r(2, 2) - r(0, 0) - r(1, 1)).max(1e-12).sqrt() * 2.0;
            [(r(0, 2) + r(2, 0)) / k, (r(1, 2) + r(2, 1)) / k, 0.25 * k, (r(1, 0) - r(0, 1)) / k]
        };
        Trs { t: [m[12], m[13], m[14]], q: normalize4(q), s }
    }
}

fn normalize4(q: [f32; 4]) -> [f32; 4] {
    let l = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if l > 1e-12 {
        [q[0] / l, q[1] / l, q[2] / l, q[3] / l]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

/// Сферическая интерполяция кватернионов по короткой дуге.
pub fn slerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    crate::scenario::slerp(a, b, t)
}

/// Строка с нулём на конце, выровненная по 4 байтам.
fn aligned_str(r: &mut Reader) -> Result<String> {
    let start = r.pos;
    let rest = r.rest();
    let Some(z) = rest.iter().position(|&b| b == 0) else {
        return Err(FormatError::invalid(format!("строка без нуля на конце по смещению 0x{start:X}")));
    };
    if z > 4096 {
        return Err(FormatError::invalid(format!("слишком длинная строка ({z} байт) по смещению 0x{start:X}")));
    }
    let s = String::from_utf8_lossy(&rest[..z]).into_owned();
    r.skip(((z + 1 + 3) / 4 * 4).min(rest.len()))?;
    Ok(s)
}

fn expect(r: &mut Reader, tag: &[u8; 4]) -> Result<()> {
    let at = r.pos;
    let got = r.fourcc()?;
    if &got != tag {
        return Err(FormatError::invalid(format!(
            "ожидался «{}» по смещению 0x{at:X}, а там {:02X} {:02X} {:02X} {:02X}",
            String::from_utf8_lossy(tag),
            got[0],
            got[1],
            got[2],
            got[3]
        )));
    }
    Ok(())
}

fn read_channel(r: &mut Reader, target: u8) -> Result<Channel> {
    expect(r, b"DVAC")?;
    let at = r.pos;
    let dim = r.u8()? as usize;
    let interp = r.u8()?;
    r.skip(2)?;
    let n = r.u32()? as usize;
    if dim == 0 || dim > 16 {
        return Err(FormatError::invalid(format!("размерность канала {dim} по смещению 0x{at:X}")));
    }
    if n > r.remaining() / (4 * (dim + 1)) {
        return Err(FormatError::invalid(format!("ключей {n} — больше, чем осталось данных (смещение 0x{at:X})")));
    }
    let mut c = Channel { target, dim, interp, times: Vec::with_capacity(n), values: Vec::with_capacity(n * dim) };
    for _ in 0..n {
        c.times.push(r.f32()?);
        for _ in 0..dim {
            c.values.push(r.f32()?);
        }
    }
    Ok(c)
}

fn read_track(r: &mut Reader) -> Result<Track> {
    let uid = aligned_str(r)?;
    let name = aligned_str(r)?;
    expect(r, b"DVAT")?;
    let count = r.u32()? as usize;
    if count > 16 {
        return Err(FormatError::invalid(format!("каналов у кости «{name}»: {count}")));
    }
    let mut t = Track { uid, name, channels: Vec::with_capacity(count) };
    for _ in 0..count {
        let target = r.u8()?;
        r.skip(3)?;
        t.channels.push(read_channel(r, target)?);
    }
    Ok(t)
}

pub fn is_anim(data: &[u8]) -> bool {
    data.starts_with(SIGNATURE)
}

/// Разобрать файл .anim. Битая дорожка не роняет разбор: всё, что прочитано до
/// неё, остаётся, а в `warnings` — где и что не так.
pub fn parse(data: &[u8]) -> Result<Clip> {
    let mut h = Reader::new(data);
    if h.fourcc()? != *SIGNATURE {
        return Err(FormatError::invalid("это не файл анимации (нет подписи «DVAF»)"));
    }
    let version = h.u32()?;
    let crc = h.u32()?;
    let size = h.u32()? as usize;
    let mut clip = Clip { version, ..Default::default() };
    if version != 1 {
        clip.warnings.push(format!("версия {version} (проверена только 1)"));
    }
    let body_all = &data[16..];
    if size != body_all.len() {
        clip.warnings.push(format!("размер данных по заголовку {size}, в файле {}", body_all.len()));
    }
    let body = &body_all[..size.min(body_all.len())];
    if crc32fast::hash(body) != crc {
        clip.warnings.push("CRC32 данных не сходится с заголовком".into());
    }
    let mut r = Reader::new(body);
    clip.duration = r.f32()?;
    if !(clip.duration.is_finite() && clip.duration >= 0.0) {
        clip.warnings.push(format!("странная длительность {}", clip.duration));
        clip.duration = 0.0;
    }
    let nodes = r.u32()? as usize;
    if nodes > 4096 {
        return Err(FormatError::invalid(format!("костей в анимации: {nodes}")));
    }
    for i in 0..nodes {
        let at = r.pos + 16;
        match read_track(&mut r) {
            Ok(mut t) => {
                // Время ключей должно расти. Бывает (UFO2.anim на Луне), что после
                // ключей канала записан ещё раз такой же ряд с нуля — берём первый ряд.
                for ch in &mut t.channels {
                    // Не-числа в ключах (NaN — в анимации камуфляжа Kpz 07P): там, где
                    // значение не число, кость стоит в позе привязки.
                    let nan = ch.values.iter().filter(|v| !v.is_finite()).count();
                    if nan > 0 {
                        clip.warnings.push(format!("кость «{}»: не числа в {nan} значениях из {} — там поза привязки", t.name, ch.values.len()));
                    }
                    if let Some(k) = ch.times.windows(2).position(|w| w[1] < w[0]) {
                        clip.warnings.push(format!("кость «{}»: время ключей идёт назад после ключа {} из {} — взяты первые {}", t.name, k + 1, ch.times.len(), k + 1));
                        ch.times.truncate(k + 1);
                        ch.values.truncate((k + 1) * ch.dim);
                    }
                }
                clip.tracks.push(t)
            }
            Err(e) => {
                clip.warnings.push(format!("кость {i} (смещение 0x{at:X}): {e}"));
                return Ok(clip);
            }
        }
    }
    if r.remaining() >= 4 {
        let n = r.u32()? as usize;
        for _ in 0..n.min(10_000) {
            let Ok(id) = aligned_str(&mut r) else { break };
            let Ok(t) = r.f32() else { break };
            clip.markers.push((id, t));
        }
        if clip.markers.len() != n {
            clip.warnings.push(format!("меток по заголовку {n}, прочитано {}", clip.markers.len()));
        }
    }
    if !r.eof() {
        clip.warnings.push(format!("после меток ещё {} байт", r.remaining()));
    }
    Ok(clip)
}

impl Channel {
    pub fn keys(&self) -> usize {
        self.times.len()
    }

    fn value(&self, i: usize) -> &[f32] {
        &self.values[i * self.dim..(i + 1) * self.dim]
    }

    /// Значение в момент `t` (до первого ключа — первое, после последнего — последнее).
    /// Между ключами — линейно, поворот — по дуге (slerp).
    pub fn sample(&self, t: f32) -> [f32; 4] {
        let mut out = [0.0; 4];
        let n = self.times.len();
        if n == 0 || self.values.len() < n * self.dim {
            return out;
        }
        let d = self.dim.min(4);
        let (i, f) = if t <= self.times[0] {
            (0, 0.0)
        } else if t >= self.times[n - 1] {
            (n - 1, 0.0)
        } else {
            let j = self.times.partition_point(|&x| x <= t).clamp(1, n - 1);
            let span = self.times[j] - self.times[j - 1];
            (j - 1, if span > 0.0 { (t - self.times[j - 1]) / span } else { 0.0 })
        };
        let a = self.value(i);
        if f <= 0.0 || i + 1 >= n {
            out[..d].copy_from_slice(&a[..d]);
            return out;
        }
        let b = self.value(i + 1);
        if self.target == target::ORIENTATION && d == 4 {
            return slerp([a[0], a[1], a[2], a[3]], [b[0], b[1], b[2], b[3]], f);
        }
        for k in 0..d {
            out[k] = a[k] + (b[k] - a[k]) * f;
        }
        out
    }
}

impl Track {
    pub fn channel(&self, target: u8) -> Option<&Channel> {
        self.channels.iter().find(|c| c.target == target && c.keys() > 0)
    }

    /// Кость в момент `t`; величины, для которых нет канала (или в ключах не числа), — из `rest`.
    pub fn sample(&self, t: f32, rest: &Trs) -> Trs {
        let mut out = *rest;
        let finite = |v: &[f32]| v.iter().all(|x| x.is_finite());
        if let Some(c) = self.channel(target::POSITION) {
            let v = c.sample(t);
            if finite(&v[..3]) {
                out.t = [v[0], v[1], v[2]];
            }
        }
        if let Some(c) = self.channel(target::ORIENTATION).filter(|c| c.dim == 4) {
            let q = c.sample(t);
            if finite(&q) {
                out.q = normalize4(q);
            }
        }
        if let Some(c) = self.channel(target::SCALE) {
            let v = c.sample(t);
            let s = if c.dim >= 3 { [v[0], v[1], v[2]] } else { [v[0]; 3] };
            if finite(&s) {
                out.s = s;
            }
        }
        out
    }
}

impl Clip {
    /// Дорожка кости: по uid («node-Bone.001»), затем по имени.
    pub fn track_for(&self, uid: &str, name: &str) -> Option<usize> {
        self.tracks.iter().position(|t| !uid.is_empty() && t.uid == uid).or_else(|| self.tracks.iter().position(|t| !name.is_empty() && t.name == name))
    }

    /// Ключей во всех каналах.
    pub fn key_count(&self) -> usize {
        self.tracks.iter().flat_map(|t| &t.channels).map(|c| c.keys()).sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_str(v: &mut Vec<u8>, s: &str) {
        v.extend_from_slice(s.as_bytes());
        v.push(0);
        while v.len() % 4 != 0 {
            v.push(0);
        }
    }

    /// Файл из двух ключей положения и одного ключа поворота у кости «bone».
    fn sample_file() -> Vec<u8> {
        let mut b = Vec::new();
        b.extend_from_slice(&2.0f32.to_le_bytes());
        b.extend_from_slice(&1u32.to_le_bytes());
        push_str(&mut b, "node-bone");
        push_str(&mut b, "bone");
        b.extend_from_slice(b"DVAT");
        b.extend_from_slice(&2u32.to_le_bytes());
        b.extend_from_slice(&[0, 0xEF, 0x9E, 0x59]);
        b.extend_from_slice(b"DVAC");
        b.extend_from_slice(&[3, 0, 0, 0]);
        b.extend_from_slice(&2u32.to_le_bytes());
        for v in [0.0f32, 0.0, 0.0, 0.0, 2.0, 4.0, 0.0, -2.0] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&[1, 0xEF, 0x9E, 0x59]);
        b.extend_from_slice(b"DVAC");
        b.extend_from_slice(&[4, 1, 0, 0]);
        b.extend_from_slice(&1u32.to_le_bytes());
        for v in [0.0f32, 0.70710677, 0.0, 0.0, 0.70710677] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        b.extend_from_slice(&0u32.to_le_bytes());
        let mut f = Vec::new();
        f.extend_from_slice(b"DVAF");
        f.extend_from_slice(&1u32.to_le_bytes());
        f.extend_from_slice(&crc32fast::hash(&b).to_le_bytes());
        f.extend_from_slice(&(b.len() as u32).to_le_bytes());
        f.extend_from_slice(&b);
        f
    }

    #[test]
    fn parses_tracks_and_samples_between_keys() {
        let c = parse(&sample_file()).unwrap();
        assert!(c.warnings.is_empty(), "{:?}", c.warnings);
        assert_eq!(c.duration, 2.0);
        assert_eq!(c.tracks.len(), 1);
        assert_eq!(c.track_for("node-bone", ""), Some(0));
        assert_eq!(c.track_for("", "bone"), Some(0));
        let t = &c.tracks[0];
        assert_eq!(t.channels.len(), 2);
        let p = t.sample(1.0, &Trs::default());
        assert_eq!(p.t, [2.0, 0.0, -1.0]);
        // После последнего ключа — последнее значение; поворот — единственный ключ.
        assert_eq!(t.sample(9.0, &Trs::default()).t, [4.0, 0.0, -2.0]);
        assert!((p.q[0] - 0.70710677).abs() < 1e-6 && (p.q[3] - 0.70710677).abs() < 1e-6);
        assert_eq!(p.s, [1.0; 3]);
    }

    #[test]
    fn keys_going_back_in_time_are_cut() {
        // Второй ключ положения — раньше первого: остаётся только первый.
        let mut f = sample_file();
        // Заголовок, длительность, число костей, uid, имя, DVAT, число каналов, цель,
        // DVAC с размерностью, число ключей, первый ключ — дальше время второго ключа.
        let second_key_time = 16 + 4 + 4 + 12 + 8 + 4 + 4 + 4 + 8 + 4 + 4 * 4;
        f[second_key_time..second_key_time + 4].copy_from_slice(&(-1.0f32).to_le_bytes());
        let body = f[16..].to_vec();
        f[8..12].copy_from_slice(&crc32fast::hash(&body).to_le_bytes());
        let c = parse(&f).unwrap();
        let ch = c.tracks[0].channel(target::POSITION).unwrap();
        assert_eq!((ch.keys(), ch.values.len()), (1, 3));
        assert!(c.warnings.iter().any(|w| w.contains("время ключей идёт назад")), "{:?}", c.warnings);
    }

    #[test]
    fn broken_file_keeps_what_was_read() {
        let mut f = sample_file();
        let n = f.len();
        f.truncate(n - 12);
        let c = parse(&f).unwrap();
        assert!(c.tracks.is_empty());
        assert!(!c.warnings.is_empty());
        assert!(parse(b"DVAX0000").is_err());
    }

    #[test]
    fn trs_roundtrip_through_matrix() {
        for q in [[0.0, 0.0, 0.0, 1.0], [0.70710677, 0.0, 0.0, 0.70710677], [0.1, -0.7, 0.3, 0.64], [0.9, 0.1, -0.2, 0.05], [0.0, 0.0, 1.0, 0.0]] {
            let a = Trs { t: [1.0, -2.0, 3.5], q: normalize4(q), s: [2.0, 2.0, 2.0] };
            let b = Trs::from_matrix(&a.matrix());
            let (ma, mb) = (a.matrix(), b.matrix());
            for k in 0..16 {
                assert!((ma[k] - mb[k]).abs() < 1e-4, "{q:?}: {ma:?} != {mb:?}");
            }
        }
        // Поворот на 90° вокруг X из файла светофора — та же матрица, что bindPose его корня.
        let m = Trs { t: [0.0; 3], q: [0.70710677, 0.0, 0.0, 0.70710677], s: [1.0; 3] }.matrix();
        let want = [1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        for k in 0..16 {
            assert!((m[k] - want[k]).abs() < 1e-6, "{m:?}");
        }
    }
}
