//! Текстуры DDS и PVR: разбор заголовков, раскладка поверхностей, декодирование в RGBA8.

use crate::util::{FormatError, Reader, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    Bc1,
    Bc2,
    Bc3,
    Bc4,
    Bc4S,
    Bc5,
    Bc5S,
    Bc6hU,
    Bc6hS,
    Bc7,
    Etc1,
    Etc2Rgb,
    Etc2Rgba,
    Etc2RgbA1,
    EacR11,
    EacRg11,
    Pvrtc2Rgb,
    Pvrtc2Rgba,
    Pvrtc4Rgb,
    Pvrtc4Rgba,
    Astc(u8, u8),
    /// Несжатый формат: биты на пиксель и маски R, G, B, A.
    Masked { bpp: u8, r: u32, g: u32, b: u32, a: u32 },
    /// Несжатый с каналами по 8 бит в порядке байт (для PVR: "rgba", "bgra", "l", "la" …).
    Channels8 { order: [u8; 4], count: u8 },
    R8,
    Rg8,
    R16F,
    Rg16F,
    Rgba16F,
    R32F,
    Rg32F,
    Rgba32F,
    R16,
    Rgba16,
    Rgb10A2,
    Rg11B10F,
    B5G6R5,
    B5G5R5A1,
    B4G4R4A4,
    /// 16 бит в раскладке OpenGL (PVR): R в старших битах.
    Rgba4444,
    Rgba5551,
    A8,
    Unknown(u32),
}

impl PixelFormat {
    /// (ширина блока, высота блока, байт на блок). Для несжатых блок 1×1.
    pub fn block(&self) -> Option<(u32, u32, u32)> {
        use PixelFormat::*;
        Some(match *self {
            Bc1 | Bc4 | Bc4S | Etc1 | Etc2Rgb | Etc2RgbA1 | EacR11 => (4, 4, 8),
            Bc2 | Bc3 | Bc5 | Bc5S | Bc6hU | Bc6hS | Bc7 | Etc2Rgba | EacRg11 => (4, 4, 16),
            Pvrtc2Rgb | Pvrtc2Rgba => (8, 4, 8),
            Pvrtc4Rgb | Pvrtc4Rgba => (4, 4, 8),
            Astc(w, h) => (w as u32, h as u32, 16),
            Masked { bpp, .. } => (1, 1, (bpp as u32).div_ceil(8)),
            Channels8 { count, .. } => (1, 1, count as u32),
            R8 | A8 => (1, 1, 1),
            Rg8 | R16F | R16 | B5G6R5 | B5G5R5A1 | B4G4R4A4 | Rgba4444 | Rgba5551 => (1, 1, 2),
            Rg16F | R32F | Rgb10A2 | Rg11B10F => (1, 1, 4),
            Rgba16F | Rg32F | Rgba16 => (1, 1, 8),
            Rgba32F => (1, 1, 16),
            Unknown(_) => return None,
        })
    }

    /// Размер поверхности в байтах.
    pub fn surface_size(&self, w: u32, h: u32) -> Option<usize> {
        let (bw, bh, bb) = self.block()?;
        let (mut wb, mut hb) = (w.div_ceil(bw), h.div_ceil(bh));
        // PVRTC: минимум 2×2 блока.
        if matches!(self, PixelFormat::Pvrtc2Rgb | PixelFormat::Pvrtc2Rgba | PixelFormat::Pvrtc4Rgb | PixelFormat::Pvrtc4Rgba) {
            wb = wb.max(2);
            hb = hb.max(2);
        }
        Some(wb as usize * hb as usize * bb as usize)
    }

    pub fn name(&self) -> String {
        use PixelFormat::*;
        match *self {
            Bc1 => "BC1 (DXT1)".into(),
            Bc2 => "BC2 (DXT3)".into(),
            Bc3 => "BC3 (DXT5)".into(),
            Bc4 => "BC4".into(),
            Bc4S => "BC4 SNORM".into(),
            Bc5 => "BC5".into(),
            Bc5S => "BC5 SNORM".into(),
            Bc6hU => "BC6H UF16".into(),
            Bc6hS => "BC6H SF16".into(),
            Bc7 => "BC7".into(),
            Etc1 => "ETC1".into(),
            Etc2Rgb => "ETC2 RGB".into(),
            Etc2Rgba => "ETC2 RGBA".into(),
            Etc2RgbA1 => "ETC2 RGB A1".into(),
            EacR11 => "EAC R11".into(),
            EacRg11 => "EAC RG11".into(),
            Pvrtc2Rgb => "PVRTC 2bpp RGB".into(),
            Pvrtc2Rgba => "PVRTC 2bpp RGBA".into(),
            Pvrtc4Rgb => "PVRTC 4bpp RGB".into(),
            Pvrtc4Rgba => "PVRTC 4bpp RGBA".into(),
            Astc(w, h) => format!("ASTC {w}x{h}"),
            Masked { bpp, r, g, b, a } => format!("{bpp} бит, маски R{r:08X} G{g:08X} B{b:08X} A{a:08X}"),
            Channels8 { order, count } => {
                let s: String = order[..count as usize].iter().map(|&c| (c as char).to_ascii_uppercase()).collect();
                format!("{s}8")
            }
            R8 => "R8".into(),
            Rg8 => "RG8".into(),
            R16F => "R16F".into(),
            Rg16F => "RG16F".into(),
            Rgba16F => "RGBA16F".into(),
            R32F => "R32F".into(),
            Rg32F => "RG32F".into(),
            Rgba32F => "RGBA32F".into(),
            R16 => "R16".into(),
            Rgba16 => "RGBA16".into(),
            Rgb10A2 => "RGB10A2".into(),
            Rg11B10F => "R11G11B10F".into(),
            B5G6R5 => "B5G6R5".into(),
            B5G5R5A1 => "B5G5R5A1".into(),
            B4G4R4A4 => "B4G4R4A4".into(),
            Rgba4444 => "RGBA4444".into(),
            Rgba5551 => "RGBA5551".into(),
            A8 => "A8".into(),
            Unknown(x) => format!("неизвестный ({x})"),
        }
    }
}

/// Одна поверхность: грань/элемент массива + мип-уровень.
#[derive(Debug, Clone)]
pub struct Surface {
    pub face: u32,
    pub mip: u32,
    pub width: u32,
    pub height: u32,
    pub offset: usize,
    pub len: usize,
}

#[derive(Debug, Clone)]
pub struct TextureInfo {
    pub container: &'static str,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    pub mips: u32,
    /// Граней (6 у кубкарты) × элементов массива.
    pub faces: u32,
    pub is_cube: bool,
    pub srgb: bool,
    pub format: PixelFormat,
    pub surfaces: Vec<Surface>,
    /// Поля заголовка для панели свойств.
    pub fields: Vec<(String, String)>,
    pub warnings: Vec<String>,
    pub data_offset: usize,
}

pub fn is_dds(data: &[u8]) -> bool {
    data.starts_with(b"DDS ")
}

pub fn is_pvr(data: &[u8]) -> bool {
    data.len() >= 4 && (u32::from_le_bytes(data[..4].try_into().unwrap()) == 0x03525650 || data.len() >= 52 && &data[44..48] == b"PVR!")
}

fn fourcc_str(v: u32) -> String {
    let b = v.to_le_bytes();
    if b.iter().all(|c| c.is_ascii_graphic() || *c == b' ') {
        String::from_utf8_lossy(&b).into_owned()
    } else {
        format!("{v}")
    }
}

fn dxgi_format(v: u32) -> (PixelFormat, bool) {
    use PixelFormat::*;
    match v {
        2 => (Rgba32F, false),
        10 => (Rgba16F, false),
        11 => (Rgba16, false),
        16 => (Rg32F, false),
        24 => (Rgb10A2, false),
        26 => (Rg11B10F, false),
        27 | 28 => (Channels8 { order: *b"rgba", count: 4 }, false),
        29 => (Channels8 { order: *b"rgba", count: 4 }, true),
        34 => (Rg16F, false),
        41 => (R32F, false),
        48 | 49 => (Rg8, false),
        54 => (R16F, false),
        56 => (R16, false),
        60 | 61 => (R8, false),
        65 => (A8, false),
        70 | 71 => (Bc1, false),
        72 => (Bc1, true),
        73 | 74 => (Bc2, false),
        75 => (Bc2, true),
        76 | 77 => (Bc3, false),
        78 => (Bc3, true),
        79 | 80 => (Bc4, false),
        81 => (Bc4S, false),
        82 | 83 => (Bc5, false),
        84 => (Bc5S, false),
        85 => (B5G6R5, false),
        86 => (B5G5R5A1, false),
        87 | 90 => (Channels8 { order: *b"bgra", count: 4 }, false),
        91 => (Channels8 { order: *b"bgra", count: 4 }, true),
        88 | 92 => (Channels8 { order: *b"bgrx", count: 4 }, false),
        93 => (Channels8 { order: *b"bgrx", count: 4 }, true),
        94 | 95 => (Bc6hU, false),
        96 => (Bc6hS, false),
        97 | 98 => (Bc7, false),
        99 => (Bc7, true),
        115 => (B4G4R4A4, false),
        x => (Unknown(x), false),
    }
}

pub fn parse_dds(data: &[u8]) -> Result<TextureInfo> {
    let mut r = Reader::new(data);
    if r.fourcc()? != *b"DDS " {
        return Err(FormatError::invalid("нет сигнатуры DDS"));
    }
    let size = r.u32()?;
    let flags = r.u32()?;
    let height = r.u32()?;
    let width = r.u32()?;
    let pitch = r.u32()?;
    let depth = r.u32()?;
    let mips = r.u32()?;
    r.skip(44)?;
    let pf_size = r.u32()?;
    let pf_flags = r.u32()?;
    let fourcc = r.u32()?;
    let bpp = r.u32()?;
    let (rm, gm, bm, am) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
    let caps = r.u32()?;
    let caps2 = r.u32()?;
    r.skip(12)?;
    let mut fields = vec![
        ("Контейнер".to_string(), "DDS".to_string()),
        ("dwSize".into(), size.to_string()),
        ("dwFlags".into(), format!("0x{flags:08X}")),
        ("Размер".into(), format!("{width} × {height}")),
        ("Pitch/LinearSize".into(), pitch.to_string()),
        ("Глубина".into(), depth.to_string()),
        ("Мип-уровней".into(), mips.to_string()),
        ("PixelFormat.size".into(), pf_size.to_string()),
        ("PixelFormat.flags".into(), format!("0x{pf_flags:08X}")),
        ("FourCC".into(), fourcc_str(fourcc)),
        ("RGBBitCount".into(), bpp.to_string()),
        ("Маски RGBA".into(), format!("{rm:08X} {gm:08X} {bm:08X} {am:08X}")),
        ("Caps".into(), format!("0x{caps:08X}")),
        ("Caps2".into(), format!("0x{caps2:08X}")),
    ];
    let mut warnings = Vec::new();
    let mut srgb = false;
    let mut is_cube = caps2 & 0x200 != 0;
    let mut faces = if is_cube { (caps2 >> 10 & 0x3F).count_ones().max(1) } else { 1 };
    let format = if pf_flags & 0x4 != 0 {
        match &fourcc.to_le_bytes() {
            b"DXT1" => PixelFormat::Bc1,
            b"DXT2" | b"DXT3" => PixelFormat::Bc2,
            b"DXT4" | b"DXT5" => PixelFormat::Bc3,
            b"ATI1" | b"BC4U" => PixelFormat::Bc4,
            b"BC4S" => PixelFormat::Bc4S,
            b"ATI2" | b"BC5U" => PixelFormat::Bc5,
            b"BC5S" => PixelFormat::Bc5S,
            b"ETC1" => PixelFormat::Etc1,
            b"DX10" => {
                let dxgi = r.u32()?;
                let dim = r.u32()?;
                let misc = r.u32()?;
                let array = r.u32()?;
                let misc2 = r.u32()?;
                let (f, s) = dxgi_format(dxgi);
                srgb = s;
                fields.push(("DXGI_FORMAT".into(), format!("{dxgi}")));
                fields.push(("resourceDimension".into(), dim.to_string()));
                fields.push(("miscFlag".into(), format!("0x{misc:X}")));
                fields.push(("arraySize".into(), array.to_string()));
                fields.push(("miscFlags2".into(), format!("0x{misc2:X}")));
                if misc & 0x4 != 0 {
                    is_cube = true;
                    faces = 6 * array.max(1);
                } else {
                    faces = array.max(1);
                }
                f
            }
            _ => match fourcc {
                36 => PixelFormat::Rgba16,
                111 => PixelFormat::R16F,
                112 => PixelFormat::Rg16F,
                113 => PixelFormat::Rgba16F,
                114 => PixelFormat::R32F,
                115 => PixelFormat::Rg32F,
                116 => PixelFormat::Rgba32F,
                x => PixelFormat::Unknown(x),
            },
        }
    } else if pf_flags & (0x40 | 0x20000 | 0x2 | 0x1) != 0 && bpp > 0 {
        PixelFormat::Masked { bpp: bpp as u8, r: rm, g: gm, b: bm, a: if pf_flags & 0x3 != 0 { am } else { 0 } }
    } else {
        PixelFormat::Unknown(pf_flags)
    };
    let data_offset = r.pos;
    let mips_n = if flags & 0x20000 != 0 || mips > 0 { mips.max(1) } else { 1 };
    let mut info = TextureInfo {
        container: "DDS",
        width,
        height,
        depth: depth.max(1),
        mips: mips_n,
        faces,
        is_cube,
        srgb,
        format,
        surfaces: Vec::new(),
        fields,
        warnings: Vec::new(),
        data_offset,
    };
    // Раскладка DDS: для каждой грани/элемента — все мип-уровни.
    let mut off = data_offset;
    'outer: for face in 0..faces {
        for mip in 0..mips_n {
            let w = (width >> mip).max(1);
            let h = (height >> mip).max(1);
            let Some(len) = format.surface_size(w, h) else {
                warnings.push(format!("формат {} не поддерживается", format.name()));
                break 'outer;
            };
            let slices = (info.depth >> mip).max(1) as usize;
            let len = len * slices;
            if off + len > data.len() {
                warnings.push(format!(
                    "данных не хватает: грань {face}, мип {mip} (нужно до 0x{:X}, есть 0x{:X})",
                    off + len,
                    data.len()
                ));
                break 'outer;
            }
            info.surfaces.push(Surface { face, mip, width: w, height: h, offset: off, len });
            off += len;
        }
    }
    if off < data.len() && warnings.is_empty() {
        warnings.push(format!("после поверхностей осталось {} байт", data.len() - off));
    }
    info.warnings = warnings;
    Ok(info)
}

/// Формат PVR v3 по 64-битному коду.
fn pvr3_format(code: u64) -> PixelFormat {
    use PixelFormat::*;
    if code >> 32 == 0 {
        match code as u32 {
            0 => Pvrtc2Rgb,
            1 => Pvrtc2Rgba,
            2 => Pvrtc4Rgb,
            3 => Pvrtc4Rgba,
            6 => Etc1,
            7 => Bc1,
            8 | 9 => Bc2,
            10 | 11 => Bc3,
            12 => Bc4,
            13 => Bc5,
            14 => Bc6hU,
            15 => Bc7,
            22 => Etc2Rgb,
            23 => Etc2Rgba,
            24 => Etc2RgbA1,
            25 => EacR11,
            26 => EacRg11,
            27 => Astc(4, 4),
            28 => Astc(5, 4),
            29 => Astc(5, 5),
            30 => Astc(6, 5),
            31 => Astc(6, 6),
            32 => Astc(8, 5),
            33 => Astc(8, 6),
            34 => Astc(8, 8),
            35 => Astc(10, 5),
            36 => Astc(10, 6),
            37 => Astc(10, 8),
            38 => Astc(10, 10),
            39 => Astc(12, 10),
            40 => Astc(12, 12),
            x => Unknown(x),
        }
    } else {
        // Младшие 4 байта — имена каналов, старшие — биты на канал.
        let names = (code as u32).to_le_bytes();
        let bits = ((code >> 32) as u32).to_le_bytes();
        let count = names.iter().take_while(|&&c| c != 0).count() as u8;
        if count > 0 && bits[..count as usize].iter().all(|&b| b == 8) {
            let mut order = [0u8; 4];
            order[..count as usize].copy_from_slice(&names[..count as usize]);
            return Channels8 { order, count };
        }
        let n: String = names.iter().take(count as usize).map(|&c| c as char).collect();
        let b: Vec<String> = bits.iter().take(count as usize).map(|x| x.to_string()).collect();
        match (n.as_str(), b.join(",").as_str()) {
            // В PVR упакованные форматы — как в OpenGL: первый канал в старших битах.
            ("rgb", "5,6,5") => B5G6R5,
            ("rgba", "5,5,5,1") => Rgba5551,
            ("rgba", "4,4,4,4") => Rgba4444,
            ("rgba", "16,16,16,16") => Rgba16,
            _ => Unknown((code >> 32) as u32),
        }
    }
}

pub fn parse_pvr(data: &[u8]) -> Result<TextureInfo> {
    let mut r = Reader::new(data);
    let version = r.u32()?;
    if version != 0x03525650 {
        if data.len() >= 52 && &data[44..48] == b"PVR!" {
            return parse_pvr2(data);
        }
        return Err(FormatError::invalid("нет сигнатуры PVR v3"));
    }
    let flags = r.u32()?;
    let pf = r.u64()?;
    let color_space = r.u32()?;
    let channel_type = r.u32()?;
    let height = r.u32()?;
    let width = r.u32()?;
    let depth = r.u32()?.max(1);
    let surfaces_n = r.u32()?.max(1);
    let faces_n = r.u32()?.max(1);
    let mips = r.u32()?.max(1);
    let meta = r.u32()? as usize;
    let format = pvr3_format(pf);
    let mut fields = vec![
        ("Контейнер".to_string(), "PVR v3".to_string()),
        ("Флаги".into(), format!("0x{flags:X}")),
        ("PixelFormat".into(), format!("0x{pf:016X}")),
        ("Цветовое пространство".into(), if color_space == 1 { "sRGB".into() } else { format!("{color_space} (линейное)") }),
        ("Тип каналов".into(), channel_type.to_string()),
        ("Размер".into(), format!("{width} × {height}")),
        ("Глубина".into(), depth.to_string()),
        ("Поверхностей".into(), surfaces_n.to_string()),
        ("Граней".into(), faces_n.to_string()),
        ("Мип-уровней".into(), mips.to_string()),
        ("Метаданные".into(), format!("{meta} байт")),
    ];
    // Метаданные: (fourcc u32, key u32, size u32, data)
    if meta > 0 && meta <= r.remaining() {
        let md = r.bytes(meta)?;
        let mut mr = Reader::new(md);
        while mr.remaining() >= 12 {
            let fc = mr.u32()?;
            let key = mr.u32()?;
            let sz = mr.u32()? as usize;
            let Ok(d) = mr.bytes(sz) else { break };
            let head: Vec<String> = d.iter().take(24).map(|x| format!("{x:02X}")).collect();
            fields.push((format!("meta {}#{key}", fourcc_str(fc)), format!("{sz} байт: {}", head.join(" "))));
        }
    } else {
        r.skip(meta.min(r.remaining()))?;
    }
    let data_offset = r.pos;
    let faces = faces_n * surfaces_n;
    let mut info = TextureInfo {
        container: "PVR",
        width,
        height,
        depth,
        mips,
        faces,
        is_cube: faces_n == 6,
        srgb: color_space == 1,
        format,
        surfaces: Vec::new(),
        fields,
        warnings: Vec::new(),
        data_offset,
    };
    // Раскладка PVR v3: мип → поверхность → грань → срез.
    let mut off = data_offset;
    'outer: for mip in 0..mips {
        let w = (width >> mip).max(1);
        let h = (height >> mip).max(1);
        let d = (depth >> mip).max(1);
        let Some(one) = format.surface_size(w, h) else {
            info.warnings.push(format!("формат {} не поддерживается", format.name()));
            break;
        };
        for face in 0..faces {
            let len = one * d as usize;
            if off + len > data.len() {
                info.warnings.push(format!("данных не хватает: мип {mip}, грань {face}"));
                break 'outer;
            }
            info.surfaces.push(Surface { face, mip, width: w, height: h, offset: off, len });
            off += len;
        }
    }
    if off < data.len() && info.warnings.is_empty() {
        info.warnings.push(format!("после поверхностей осталось {} байт", data.len() - off));
    }
    info.surfaces.sort_by_key(|s| (s.face, s.mip));
    Ok(info)
}

/// Старый заголовок PVR v2 (52 байта, "PVR!" по смещению 44).
fn parse_pvr2(data: &[u8]) -> Result<TextureInfo> {
    let mut r = Reader::new(data);
    let hsize = r.u32()? as usize;
    let height = r.u32()?;
    let width = r.u32()?;
    let mips = r.u32()? + 1;
    let flags = r.u32()?;
    let _data_size = r.u32()?;
    let bpp = r.u32()?;
    let (rm, gm, bm, am) = (r.u32()?, r.u32()?, r.u32()?, r.u32()?);
    let _tag = r.u32()?;
    let surfaces = r.u32()?.max(1);
    use PixelFormat::*;
    let format = match flags & 0xFF {
        0x0C => Pvrtc2Rgba,
        0x0D => Pvrtc4Rgba,
        0x18 => Pvrtc2Rgba,
        0x19 => Pvrtc4Rgba,
        0x36 => Etc1,
        0x20 => Bc1,
        0x22 => Bc2,
        0x24 => Bc3,
        0x10..=0x17 | 0x1A | 0x1B => Masked { bpp: bpp as u8, r: rm, g: gm, b: bm, a: am },
        x => Unknown(x),
    };
    let is_cube = flags & 0x1000 != 0;
    let faces = if is_cube { 6 } else { surfaces };
    let mut info = TextureInfo {
        container: "PVR v2",
        width,
        height,
        depth: 1,
        mips,
        faces,
        is_cube,
        srgb: false,
        format,
        surfaces: Vec::new(),
        fields: vec![
            ("Контейнер".into(), "PVR v2".into()),
            ("Флаги".into(), format!("0x{flags:X}")),
            ("Размер".into(), format!("{width} × {height}")),
            ("Мип-уровней".into(), mips.to_string()),
        ],
        warnings: Vec::new(),
        data_offset: hsize,
    };
    let mut off = hsize;
    'outer: for face in 0..faces {
        for mip in 0..mips {
            let w = (width >> mip).max(1);
            let h = (height >> mip).max(1);
            let Some(len) = format.surface_size(w, h) else { break 'outer };
            if off + len > data.len() {
                info.warnings.push("данных не хватает".into());
                break 'outer;
            }
            info.surfaces.push(Surface { face, mip, width: w, height: h, offset: off, len });
            off += len;
        }
    }
    Ok(info)
}

pub fn parse(data: &[u8]) -> Result<TextureInfo> {
    if is_dds(data) {
        parse_dds(data)
    } else if is_pvr(data) {
        parse_pvr(data)
    } else {
        Err(FormatError::invalid("не DDS и не PVR"))
    }
}
