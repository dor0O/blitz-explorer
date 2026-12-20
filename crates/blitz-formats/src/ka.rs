//! KeyedArchive (DAVA): словарь «ключ → VariantType».
//!
//! Версии, найденные в файлах игры:
//! * `KA` v1 — u32 count, затем пары (VariantType ключ-строка, VariantType значение);
//! * `KA` v2 — таблица строк: u32 n, n×(u16 длина, байты), n×u32 id; затем
//!   u32 count и пары (u32 id ключа, значение). Строки в значениях — тоже id;
//! * `KA` v0x0102 — вложенный архив без своей таблицы, использует таблицу родителя.
//! * без сигнатуры `KA` — старый формат: пары до конца данных.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;

use crate::util::{FormatError, Reader, Result};

/// Номера типов VariantType движка DAVA.
pub mod vt {
    pub const NONE: u8 = 0;
    pub const BOOLEAN: u8 = 1;
    pub const INT32: u8 = 2;
    pub const FLOAT: u8 = 3;
    pub const STRING: u8 = 4;
    pub const WIDE_STRING: u8 = 5;
    pub const BYTE_ARRAY: u8 = 6;
    pub const UINT32: u8 = 7;
    pub const KEYED_ARCHIVE: u8 = 8;
    pub const INT64: u8 = 9;
    pub const UINT64: u8 = 10;
    pub const VECTOR2: u8 = 11;
    pub const VECTOR3: u8 = 12;
    pub const VECTOR4: u8 = 13;
    pub const MATRIX2: u8 = 14;
    pub const MATRIX3: u8 = 15;
    pub const MATRIX4: u8 = 16;
    pub const COLOR: u8 = 17;
    pub const FASTNAME: u8 = 18;
    pub const AABBOX3: u8 = 19;
    pub const FILEPATH: u8 = 20;
    pub const FLOAT64: u8 = 21;
    pub const INT8: u8 = 22;
    pub const UINT8: u8 = 23;
    pub const INT16: u8 = 24;
    pub const UINT16: u8 = 25;
    /// Вектор значений: u32 количество, затем значения подряд (найдено в .sc2).
    pub const VARIANT_VECTOR: u8 = 27;
}

#[derive(Debug, Clone)]
pub enum Value {
    None,
    Bool(bool),
    Int32(i32),
    Float(f32),
    String(String),
    WideString(String),
    ByteArray(Arc<Vec<u8>>),
    UInt32(u32),
    Archive(Box<KeyedArchive>),
    Int64(i64),
    UInt64(u64),
    Vector2([f32; 2]),
    Vector3([f32; 3]),
    Vector4([f32; 4]),
    Matrix2([f32; 4]),
    Matrix3([f32; 9]),
    Matrix4([f32; 16]),
    Color([f32; 4]),
    FastName(String),
    AABBox3([f32; 3], [f32; 3]),
    FilePath(String),
    Float64(f64),
    Int8(i8),
    UInt8(u8),
    Int16(i16),
    UInt16(u16),
    Vector(Vec<Value>),
    /// Строка-ссылка на таблицу строк, которой там нет.
    UnresolvedString { type_id: u8, id: u32 },
}

impl Value {
    pub fn type_name(&self) -> &'static str {
        match self {
            Value::None => "none",
            Value::Bool(_) => "bool",
            Value::Int32(_) => "int32",
            Value::Float(_) => "float",
            Value::String(_) => "string",
            Value::WideString(_) => "wstring",
            Value::ByteArray(_) => "bytes",
            Value::UInt32(_) => "uint32",
            Value::Archive(_) => "archive",
            Value::Int64(_) => "int64",
            Value::UInt64(_) => "uint64",
            Value::Vector2(_) => "vec2",
            Value::Vector3(_) => "vec3",
            Value::Vector4(_) => "vec4",
            Value::Matrix2(_) => "mat2",
            Value::Matrix3(_) => "mat3",
            Value::Matrix4(_) => "mat4",
            Value::Color(_) => "color",
            Value::FastName(_) => "fastname",
            Value::AABBox3(..) => "aabbox3",
            Value::FilePath(_) => "filepath",
            Value::Float64(_) => "float64",
            Value::Int8(_) => "int8",
            Value::UInt8(_) => "uint8",
            Value::Int16(_) => "int16",
            Value::UInt16(_) => "uint16",
            Value::Vector(_) => "vector",
            Value::UnresolvedString { .. } => "string?",
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) | Value::FastName(s) | Value::FilePath(s) | Value::WideString(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        Some(match *self {
            Value::Bool(b) => b as i64,
            Value::Int32(v) => v as i64,
            Value::UInt32(v) => v as i64,
            Value::Int64(v) => v,
            Value::UInt64(v) => v as i64,
            Value::Int8(v) => v as i64,
            Value::UInt8(v) => v as i64,
            Value::Int16(v) => v as i64,
            Value::UInt16(v) => v as i64,
            Value::Float(v) => v as i64,
            Value::Float64(v) => v as i64,
            _ => return None,
        })
    }

    pub fn as_u64(&self) -> Option<u64> {
        match *self {
            Value::UInt64(v) => Some(v),
            Value::Int64(v) => Some(v as u64),
            Value::UInt32(v) => Some(v as u64),
            Value::Int32(v) => Some(v as u32 as u64),
            _ => self.as_i64().map(|v| v as u64),
        }
    }

    pub fn as_f32(&self) -> Option<f32> {
        match *self {
            Value::Float(v) => Some(v),
            Value::Float64(v) => Some(v as f32),
            _ => self.as_i64().map(|v| v as f32),
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match *self {
            Value::Bool(b) => Some(b),
            _ => self.as_i64().map(|v| v != 0),
        }
    }

    pub fn as_archive(&self) -> Option<&KeyedArchive> {
        match self {
            Value::Archive(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self {
            Value::ByteArray(b) => Some(b),
            _ => None,
        }
    }

    pub fn as_vector(&self) -> Option<&[Value]> {
        match self {
            Value::Vector(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_matrix4(&self) -> Option<[f32; 16]> {
        match self {
            Value::Matrix4(m) => Some(*m),
            _ => None,
        }
    }

    /// Короткое текстовое представление значения (без вложенных архивов).
    pub fn short(&self) -> String {
        fn fl(v: &[f32]) -> String {
            let parts: Vec<String> = v.iter().map(|x| fmt_f32(*x)).collect();
            format!("[{}]", parts.join(", "))
        }
        match self {
            Value::None => "—".into(),
            Value::Bool(b) => b.to_string(),
            Value::Int32(v) => v.to_string(),
            Value::Float(v) => fmt_f32(*v),
            Value::String(s) | Value::FastName(s) | Value::FilePath(s) | Value::WideString(s) => format!("{s:?}"),
            Value::ByteArray(b) => {
                let head: Vec<String> = b.iter().take(16).map(|x| format!("{x:02X}")).collect();
                format!("{} байт: {}{}", b.len(), head.join(" "), if b.len() > 16 { " …" } else { "" })
            }
            Value::UInt32(v) => format!("{v} (0x{v:08X})"),
            Value::Archive(a) => format!("архив v{}, {} ключей", a.version_label(), a.entries.len()),
            Value::Int64(v) => v.to_string(),
            Value::UInt64(v) => format!("{v} (0x{v:016X})"),
            Value::Vector2(v) => fl(v),
            Value::Vector3(v) => fl(v),
            Value::Vector4(v) => fl(v),
            Value::Matrix2(v) => fl(v),
            Value::Matrix3(v) => fl(v),
            Value::Matrix4(v) => fl(v),
            Value::Color(v) => fl(v),
            Value::AABBox3(a, b) => format!("min {} max {}", fl(a), fl(b)),
            Value::Float64(v) => v.to_string(),
            Value::Int8(v) => v.to_string(),
            Value::UInt8(v) => v.to_string(),
            Value::Int16(v) => v.to_string(),
            Value::UInt16(v) => v.to_string(),
            Value::Vector(v) => format!("вектор из {} значений", v.len()),
            Value::UnresolvedString { type_id, id } => format!("<строка id 0x{id:08X} не найдена, тип {type_id}>"),
        }
    }
}

pub fn fmt_f32(x: f32) -> String {
    if x == x.trunc() && x.abs() < 1e7 {
        format!("{x:.1}")
    } else if x.abs() < 1e-4 || x.abs() >= 1e7 {
        format!("{x:e}")
    } else {
        let s = format!("{x:.6}");
        let s = s.trim_end_matches('0');
        if s.ends_with('.') {
            format!("{s}0")
        } else {
            s.to_string()
        }
    }
}

/// Таблица строк KA v2.
#[derive(Debug, Clone, Default)]
pub struct StringTable {
    pub strings: Vec<String>,
    pub ids: Vec<u32>,
    map: HashMap<u32, usize>,
}

impl StringTable {
    pub fn get(&self, id: u32) -> Option<&str> {
        self.map.get(&id).map(|&i| self.strings[i].as_str())
    }
}

#[derive(Debug, Clone, Default)]
pub struct KeyedArchive {
    /// 0 — без заголовка (старый формат).
    pub version: u16,
    pub entries: Vec<(String, Value)>,
    /// Таблица строк (у KA v2 и вложенных в него).
    pub strings: Option<Arc<StringTable>>,
    /// Ошибка, на которой разбор остановился (то, что успели прочитать, остаётся).
    pub error: Option<String>,
    /// Сколько байт занял архив.
    pub byte_len: usize,
}

impl KeyedArchive {
    pub fn version_label(&self) -> String {
        match self.version {
            0 => "0 (без заголовка)".into(),
            0x0102 => "0x0102".into(),
            0xFF02 => "0xFF02 (пустой)".into(),
            v => v.to_string(),
        }
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(|v| v.as_str())
    }

    pub fn get_i64(&self, key: &str) -> Option<i64> {
        self.get(key).and_then(|v| v.as_i64())
    }

    pub fn get_u64(&self, key: &str) -> Option<u64> {
        self.get(key).and_then(|v| v.as_u64())
    }

    pub fn get_f32(&self, key: &str) -> Option<f32> {
        self.get(key).and_then(|v| v.as_f32())
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(|v| v.as_bool())
    }

    pub fn get_archive(&self, key: &str) -> Option<&KeyedArchive> {
        self.get(key).and_then(|v| v.as_archive())
    }

    pub fn get_bytes(&self, key: &str) -> Option<&[u8]> {
        self.get(key).and_then(|v| v.as_bytes())
    }

    pub fn get_vector(&self, key: &str) -> Option<&[Value]> {
        self.get(key).and_then(|v| v.as_vector())
    }

    /// Значения с ключами вида "0000", "0001", ... по порядку (так DAVA хранит массивы).
    pub fn indexed(&self) -> impl Iterator<Item = (&str, &Value)> {
        self.entries
            .iter()
            .filter(|(k, _)| !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit()))
            .map(|(k, v)| (k.as_str(), v))
    }

    /// Текстовое дерево для консоли.
    pub fn to_tree_string(&self, max_depth: usize, max_entries: usize) -> String {
        let mut out = String::new();
        write_tree(&mut out, self, 0, max_depth, max_entries);
        out
    }
}

fn write_value(out: &mut String, key: &str, v: &Value, table: Option<&StringTable>, depth: usize, max_depth: usize, max_entries: usize) {
    let pad = "  ".repeat(depth);
    match v {
        Value::Archive(sub) => {
            let _ = writeln!(out, "{pad}{key}: <archive v{}, {} ключей>", sub.version_label(), sub.entries.len());
            if depth + 1 < max_depth {
                write_tree(out, sub, depth + 1, max_depth, max_entries);
            }
            if let Some(e) = &sub.error {
                let _ = writeln!(out, "{pad}  ! ошибка: {e}");
            }
        }
        Value::Vector(items) => {
            let _ = writeln!(out, "{pad}{key}: <vector, {} значений>", items.len());
            if depth + 1 < max_depth {
                for (i, it) in items.iter().enumerate() {
                    if i >= max_entries {
                        let _ = writeln!(out, "{pad}  … ещё {} значений", items.len() - i);
                        break;
                    }
                    write_value(out, &format!("[{i}]"), it, table, depth + 1, max_depth, max_entries);
                }
            }
        }
        Value::ByteArray(b) if b.starts_with(b"KA") => {
            let _ = writeln!(out, "{pad}{key}: <bytes {} — внутри KeyedArchive>", b.len());
            if depth + 1 < max_depth {
                match parse_with_table(b, table) {
                    Ok(sub) => write_tree(out, &sub, depth + 1, max_depth, max_entries),
                    Err(e) => {
                        let _ = writeln!(out, "{pad}  ! {e}");
                    }
                }
            }
        }
        _ => {
            let _ = writeln!(out, "{pad}{key}: {} = {}", v.type_name(), v.short());
        }
    }
}

fn write_tree(out: &mut String, a: &KeyedArchive, depth: usize, max_depth: usize, max_entries: usize) {
    let pad = "  ".repeat(depth);
    for (i, (k, v)) in a.entries.iter().enumerate() {
        if i >= max_entries {
            let _ = writeln!(out, "{pad}… ещё {} ключей", a.entries.len() - i);
            break;
        }
        write_value(out, k, v, a.strings.as_deref(), depth, max_depth, max_entries);
    }
    if let Some(e) = &a.error {
        let _ = writeln!(out, "{pad}! разбор остановлен: {e}");
    }
}

/// Разобрать архив, начинающийся в начале `data`.
pub fn parse(data: &[u8]) -> Result<KeyedArchive> {
    let mut r = Reader::new(data);
    read_archive(&mut r, None)
}

/// Разобрать архив (в т.ч. v0x0102) с таблицей строк родителя.
pub fn parse_with_table(data: &[u8], table: Option<&StringTable>) -> Result<KeyedArchive> {
    let mut r = Reader::new(data);
    let t = table.map(|t| Arc::new(t.clone()));
    read_archive(&mut r, t.as_ref())
}

/// Прочитать архив с текущей позиции курсора.
pub fn read_archive(r: &mut Reader, table: Option<&Arc<StringTable>>) -> Result<KeyedArchive> {
    let start = r.pos;
    let mut ka = KeyedArchive::default();
    if r.peek(2) != Some(b"KA") {
        // Старый формат: пары «ключ — значение» до конца данных.
        ka.version = 0;
        while !r.eof() {
            let k = match read_value(r, None) {
                Ok(v) => v,
                Err(e) => {
                    ka.error = Some(e.to_string());
                    break;
                }
            };
            if r.eof() {
                break;
            }
            match read_value(r, None) {
                Ok(v) => ka.entries.push((k.as_str().unwrap_or("?").to_string(), v)),
                Err(e) => {
                    ka.error = Some(e.to_string());
                    break;
                }
            }
        }
        ka.byte_len = r.pos - start;
        return Ok(ka);
    }
    r.skip(2)?;
    ka.version = r.u16()?;
    match ka.version {
        1 => {
            let count = r.u32()?;
            for _ in 0..count {
                let res = (|| -> Result<(String, Value)> {
                    let k = read_value(r, None)?;
                    let key = match k {
                        Value::String(s) | Value::FastName(s) => s,
                        other => format!("<ключ {}>", other.short()),
                    };
                    let v = read_value(r, None)?;
                    Ok((key, v))
                })();
                match res {
                    Ok(e) => ka.entries.push(e),
                    Err(e) => {
                        ka.error = Some(e.to_string());
                        break;
                    }
                }
            }
        }
        2 => {
            let n = r.u32()? as usize;
            if n > r.remaining() / 2 + 1 {
                return Err(FormatError::invalid(format!("KA v2: неправдоподобное число строк {n}")));
            }
            let mut st = StringTable::default();
            for _ in 0..n {
                let len = r.u16()? as usize;
                st.strings.push(r.string(len)?);
            }
            for i in 0..n {
                let id = r.u32()?;
                st.ids.push(id);
                st.map.insert(id, i);
            }
            let st = Arc::new(st);
            read_table_entries(r, &mut ka, &st)?;
            ka.strings = Some(st);
        }
        0x0102 => {
            let Some(st) = table else {
                return Err(FormatError::invalid("KA v0x0102 без таблицы строк родительского архива"));
            };
            read_table_entries(r, &mut ka, st)?;
            ka.strings = Some(st.clone());
        }
        // Пустой архив: только сигнатура и версия (сцены ангаров в packs).
        0xFF02 => {}
        v => {
            return Err(FormatError::invalid(format!("неизвестная версия KeyedArchive: {v} (0x{v:04X})")));
        }
    }
    ka.byte_len = r.pos - start;
    Ok(ka)
}

fn read_table_entries(r: &mut Reader, ka: &mut KeyedArchive, st: &Arc<StringTable>) -> Result<()> {
    let count = r.u32()?;
    for _ in 0..count {
        let res = (|| -> Result<(String, Value)> {
            let kid = r.u32()?;
            let key = match st.get(kid) {
                Some(s) => s.to_string(),
                None => format!("<id 0x{kid:08X}>"),
            };
            let v = read_value(r, Some(st))?;
            Ok((key, v))
        })();
        match res {
            Ok(e) => ka.entries.push(e),
            Err(e) => {
                ka.error = Some(e.to_string());
                break;
            }
        }
    }
    Ok(())
}

fn read_inline_string(r: &mut Reader) -> Result<String> {
    let len = r.i32()?;
    if len < 0 || len as usize > r.remaining() {
        return Err(FormatError::invalid(format!("длина строки {len} вне данных (смещение 0x{:X})", r.pos)));
    }
    r.string(len as usize)
}

/// Прочитать один VariantType. `table` — таблица строк (режим KA v2).
pub fn read_value(r: &mut Reader, table: Option<&Arc<StringTable>>) -> Result<Value> {
    let at = r.pos;
    let t = r.u8()?;
    let string_like = |r: &mut Reader, t: u8| -> Result<Value> {
        if let Some(st) = table {
            let id = r.u32()?;
            Ok(match st.get(id) {
                Some(s) => match t {
                    vt::FASTNAME => Value::FastName(s.to_string()),
                    vt::FILEPATH => Value::FilePath(s.to_string()),
                    _ => Value::String(s.to_string()),
                },
                None => Value::UnresolvedString { type_id: t, id },
            })
        } else {
            let s = read_inline_string(r)?;
            Ok(match t {
                vt::FASTNAME => Value::FastName(s),
                vt::FILEPATH => Value::FilePath(s),
                _ => Value::String(s),
            })
        }
    };
    Ok(match t {
        vt::NONE => Value::None,
        vt::BOOLEAN => Value::Bool(r.u8()? != 0),
        vt::INT32 => Value::Int32(r.i32()?),
        vt::FLOAT => Value::Float(r.f32()?),
        vt::STRING | vt::FASTNAME | vt::FILEPATH => string_like(r, t)?,
        vt::WIDE_STRING => {
            let len = r.i32()?;
            if len < 0 || (len as usize) * 2 > r.remaining() {
                return Err(FormatError::invalid(format!("длина wide-строки {len} вне данных")));
            }
            let b = r.bytes(len as usize * 2)?;
            let u: Vec<u16> = b.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            Value::WideString(String::from_utf16_lossy(&u))
        }
        vt::BYTE_ARRAY => {
            let len = r.i32()?;
            if len < 0 || len as usize > r.remaining() {
                return Err(FormatError::invalid(format!("длина массива байт {len} вне данных (смещение 0x{at:X})")));
            }
            Value::ByteArray(Arc::new(r.bytes(len as usize)?.to_vec()))
        }
        vt::UINT32 => Value::UInt32(r.u32()?),
        vt::KEYED_ARCHIVE => {
            let len = r.i32()?;
            if len < 0 || len as usize > r.remaining() {
                return Err(FormatError::invalid(format!("длина вложенного архива {len} вне данных (смещение 0x{at:X})")));
            }
            let body = r.bytes(len as usize)?;
            let mut sub_r = Reader::new(body);
            let sub = match read_archive(&mut sub_r, table) {
                Ok(a) => a,
                Err(e) => KeyedArchive { error: Some(e.to_string()), byte_len: body.len(), ..Default::default() },
            };
            Value::Archive(Box::new(sub))
        }
        vt::INT64 => Value::Int64(r.i64()?),
        vt::UINT64 => Value::UInt64(r.u64()?),
        vt::VECTOR2 => Value::Vector2(r.f32s()?),
        vt::VECTOR3 => Value::Vector3(r.f32s()?),
        vt::VECTOR4 => Value::Vector4(r.f32s()?),
        vt::MATRIX2 => Value::Matrix2(r.f32s()?),
        vt::MATRIX3 => Value::Matrix3(r.f32s()?),
        vt::MATRIX4 => Value::Matrix4(r.f32s()?),
        vt::COLOR => Value::Color(r.f32s()?),
        vt::AABBOX3 => {
            let a = r.f32s()?;
            let b = r.f32s()?;
            Value::AABBox3(a, b)
        }
        vt::FLOAT64 => Value::Float64(r.f64()?),
        vt::INT8 => Value::Int8(r.i8()?),
        vt::UINT8 => Value::UInt8(r.u8()?),
        vt::INT16 => Value::Int16(r.i16()?),
        vt::UINT16 => Value::UInt16(r.u16()?),
        vt::VARIANT_VECTOR => {
            let n = r.u32()? as usize;
            if n > r.remaining() {
                return Err(FormatError::invalid(format!("вектор: неправдоподобная длина {n} (смещение 0x{at:X})")));
            }
            let mut items = Vec::with_capacity(n.min(4096));
            for _ in 0..n {
                items.push(read_value(r, table)?);
            }
            Value::Vector(items)
        }
        other => {
            return Err(FormatError::invalid(format!(
                "неизвестный тип VariantType {other} по смещению 0x{at:X}"
            )))
        }
    })
}
