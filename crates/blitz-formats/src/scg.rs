//! SCG (заголовок "SCPG"): геометрия сцены. После заголовка — KeyedArchive v1
//! на каждую PolygonGroup. Ключи (проверено на файлах 11.22):
//! `##name`="PolygonGroup", `#id` (8 байт, u64 — на него ссылается `rb.datasource`),
//! `vertexFormat`, `vertexCount`, `indexFormat`, `indexCount`, `primitiveCount`,
//! `rhi_primitiveType`, `packing`, `textureCoordCount`, `cubeTextureCoordCount`,
//! `vertices` (байты), `indices` (байты).

use std::sync::Arc;

use crate::ka::{self, KeyedArchive};
use crate::util::{FormatError, Reader, Result};

/// Флаги формата вершины DAVA (EVF_*), в порядке следования в вершине.
pub mod evf {
    pub const VERTEX: u32 = 1;
    pub const NORMAL: u32 = 1 << 1;
    pub const COLOR: u32 = 1 << 2;
    pub const TEXCOORD0: u32 = 1 << 3;
    pub const TEXCOORD1: u32 = 1 << 4;
    pub const TEXCOORD2: u32 = 1 << 5;
    pub const TEXCOORD3: u32 = 1 << 6;
    pub const TANGENT: u32 = 1 << 7;
    pub const BINORMAL: u32 = 1 << 8;
    pub const HARD_JOINTINDEX: u32 = 1 << 9;
    pub const PIVOT4: u32 = 1 << 10;
    pub const PIVOT_DEPRECATED: u32 = 1 << 11;
    pub const FLEXIBILITY: u32 = 1 << 12;
    pub const ANGLE_SIN_COS: u32 = 1 << 13;
    pub const JOINTINDEX: u32 = 1 << 14;
    pub const JOINTWEIGHT: u32 = 1 << 15;
    pub const CUBETEXCOORD0: u32 = 1 << 16;
    pub const CUBETEXCOORD1: u32 = 1 << 17;
    pub const CUBETEXCOORD2: u32 = 1 << 18;
    pub const CUBETEXCOORD3: u32 = 1 << 19;
}

/// Атрибут вершины: флаг, имя, размер в байтах (для неупакованных данных).
#[derive(Debug, Clone, Copy)]
pub struct AttrDesc {
    pub flag: u32,
    pub name: &'static str,
    pub size: usize,
}

/// Порядок атрибутов внутри вершины (как в PolygonGroup::UpdateDataPointersAndStreams).
pub const ATTRS: &[AttrDesc] = &[
    AttrDesc { flag: evf::VERTEX, name: "position", size: 12 },
    AttrDesc { flag: evf::NORMAL, name: "normal", size: 12 },
    AttrDesc { flag: evf::COLOR, name: "color", size: 4 },
    AttrDesc { flag: evf::TEXCOORD0, name: "uv0", size: 8 },
    AttrDesc { flag: evf::TEXCOORD1, name: "uv1", size: 8 },
    AttrDesc { flag: evf::TEXCOORD2, name: "uv2", size: 8 },
    AttrDesc { flag: evf::TEXCOORD3, name: "uv3", size: 8 },
    AttrDesc { flag: evf::TANGENT, name: "tangent", size: 12 },
    AttrDesc { flag: evf::BINORMAL, name: "binormal", size: 12 },
    AttrDesc { flag: evf::HARD_JOINTINDEX, name: "hardJointIndex", size: 4 },
    AttrDesc { flag: evf::CUBETEXCOORD0, name: "cubeUv0", size: 12 },
    AttrDesc { flag: evf::CUBETEXCOORD1, name: "cubeUv1", size: 12 },
    AttrDesc { flag: evf::CUBETEXCOORD2, name: "cubeUv2", size: 12 },
    AttrDesc { flag: evf::CUBETEXCOORD3, name: "cubeUv3", size: 12 },
    AttrDesc { flag: evf::PIVOT4, name: "pivot4", size: 16 },
    AttrDesc { flag: evf::PIVOT_DEPRECATED, name: "pivot", size: 12 },
    AttrDesc { flag: evf::FLEXIBILITY, name: "flexibility", size: 4 },
    AttrDesc { flag: evf::ANGLE_SIN_COS, name: "angleSinCos", size: 8 },
    AttrDesc { flag: evf::JOINTINDEX, name: "jointIndex", size: 16 },
    AttrDesc { flag: evf::JOINTWEIGHT, name: "jointWeight", size: 16 },
];

pub fn known_flags_mask() -> u32 {
    ATTRS.iter().fold(0, |m, a| m | a.flag)
}

/// Размер вершины по флагам (для packing = 0).
pub fn vertex_stride(format: u32) -> usize {
    ATTRS.iter().filter(|a| format & a.flag != 0).map(|a| a.size).sum()
}

/// Список атрибутов с их смещениями.
pub fn layout(format: u32) -> Vec<(AttrDesc, usize)> {
    let mut off = 0;
    let mut out = Vec::new();
    for a in ATTRS {
        if format & a.flag != 0 {
            out.push((*a, off));
            off += a.size;
        }
    }
    out
}

pub fn format_names(format: u32) -> String {
    let mut parts: Vec<String> = ATTRS.iter().filter(|a| format & a.flag != 0).map(|a| a.name.to_string()).collect();
    let unknown = format & !known_flags_mask();
    if unknown != 0 {
        parts.push(format!("неизвестные биты 0x{unknown:X}"));
    }
    parts.join(" | ")
}

#[derive(Debug, Clone)]
pub struct PolygonGroup {
    pub id: u64,
    pub vertex_format: u32,
    pub vertex_count: u32,
    pub index_count: u32,
    pub index_format: u32,
    pub primitive_type: u32,
    pub primitive_count: u32,
    pub packing: u32,
    pub vertices: Arc<Vec<u8>>,
    pub indices: Arc<Vec<u8>>,
    pub archive: KeyedArchive,
    /// Смещение архива в файле.
    pub offset: usize,
}

impl PolygonGroup {
    pub fn from_archive(a: KeyedArchive, offset: usize) -> Result<Self> {
        let id = match a.get("#id") {
            Some(ka::Value::ByteArray(b)) if b.len() >= 8 => u64::from_le_bytes(b[..8].try_into().unwrap()),
            Some(ka::Value::ByteArray(b)) if b.len() >= 4 => u32::from_le_bytes(b[..4].try_into().unwrap()) as u64,
            Some(v) => v.as_u64().unwrap_or(0),
            None => 0,
        };
        let g = |k: &str| a.get_i64(k).unwrap_or(0).max(0) as u32;
        let vertices = match a.get("vertices") {
            Some(ka::Value::ByteArray(b)) => b.clone(),
            _ => Arc::new(Vec::new()),
        };
        let indices = match a.get("indices") {
            Some(ka::Value::ByteArray(b)) => b.clone(),
            _ => Arc::new(Vec::new()),
        };
        Ok(PolygonGroup {
            id,
            vertex_format: g("vertexFormat"),
            vertex_count: g("vertexCount"),
            index_count: g("indexCount"),
            index_format: g("indexFormat"),
            primitive_type: g("rhi_primitiveType"),
            primitive_count: g("primitiveCount"),
            packing: g("packing"),
            vertices,
            indices,
            archive: a,
            offset,
        })
    }

    /// Фактический размер вершины (по длине данных).
    pub fn actual_stride(&self) -> Option<usize> {
        if self.vertex_count == 0 {
            return None;
        }
        let n = self.vertices.len() / self.vertex_count as usize;
        if n * self.vertex_count as usize == self.vertices.len() {
            Some(n)
        } else {
            None
        }
    }

    pub fn index_size(&self) -> usize {
        if self.index_format == 1 {
            4
        } else {
            2
        }
    }

    /// Индексы как u32.
    pub fn read_indices(&self) -> Vec<u32> {
        let n = self.index_count as usize;
        if self.index_size() == 4 {
            self.indices.chunks_exact(4).take(n).map(|c| u32::from_le_bytes(c.try_into().unwrap())).collect()
        } else {
            self.indices.chunks_exact(2).take(n).map(|c| u16::from_le_bytes(c.try_into().unwrap()) as u32).collect()
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct ScgFile {
    pub version: u32,
    pub header_counts: [u32; 2],
    pub groups: Vec<PolygonGroup>,
    pub warnings: Vec<String>,
}

impl ScgFile {
    pub fn find(&self, id: u64) -> Option<&PolygonGroup> {
        self.groups.iter().find(|g| g.id == id)
    }
}

pub fn is_scg(data: &[u8]) -> bool {
    data.starts_with(b"SCPG")
}

pub fn parse(data: &[u8]) -> Result<ScgFile> {
    let mut r = Reader::new(data);
    let magic = r.fourcc()?;
    if &magic != b"SCPG" {
        return Err(FormatError::invalid("нет сигнатуры SCPG"));
    }
    let mut f = ScgFile { version: r.u32()?, ..Default::default() };
    f.header_counts = [r.u32()?, r.u32()?];
    if f.version != 1 {
        f.warnings.push(format!("незнакомая версия SCG: {}", f.version));
    }
    while !r.eof() {
        let off = r.pos;
        let a = match ka::read_archive(&mut r, None) {
            Ok(a) => a,
            Err(e) => {
                f.warnings.push(format!("архив по смещению 0x{off:X}: {e}"));
                break;
            }
        };
        if let Some(e) = &a.error {
            f.warnings.push(format!("архив по смещению 0x{off:X}: {e}"));
            break;
        }
        if a.byte_len == 0 {
            break;
        }
        match PolygonGroup::from_archive(a, off) {
            Ok(g) => f.groups.push(g),
            Err(e) => f.warnings.push(e.to_string()),
        }
    }
    if f.groups.len() as u32 != f.header_counts[0] {
        f.warnings.push(format!(
            "в заголовке {} групп, прочитано {}",
            f.header_counts[0],
            f.groups.len()
        ));
    }
    Ok(f)
}
