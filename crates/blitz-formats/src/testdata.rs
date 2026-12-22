//! Искусственные файлы для тестов: настоящие файлы игры в репозиторий не кладутся.

/// DDS с заголовком DX10 и полной цепочкой мипов (данные — нули).
pub fn dds(dxgi: u32, w: u32, h: u32, block: u32, faces: u32) -> Vec<u8> {
    let mips = 32 - w.max(h).leading_zeros();
    let mut d = Vec::new();
    d.extend(b"DDS ");
    for v in [124u32, 0x21007, h, w, 0, 1, mips] {
        d.extend(v.to_le_bytes());
    }
    d.extend([0u8; 44]);
    d.extend([32u32, 4].iter().flat_map(|v| v.to_le_bytes()));
    d.extend(b"DX10");
    d.extend([0u8; 20]);
    for v in [0x401008u32, if faces == 6 { 0xFE00 } else { 0 }, 0, 0, 0] {
        d.extend(v.to_le_bytes());
    }
    for v in [dxgi, 3, if faces == 6 { 4 } else { 0 }, 1, 0] {
        d.extend(v.to_le_bytes());
    }
    for _ in 0..faces {
        for m in 0..mips {
            let (mw, mh) = ((w >> m).max(1), (h >> m).max(1));
            d.extend(vec![0u8; (mw.div_ceil(4) * mh.div_ceil(4) * block) as usize]);
        }
    }
    d
}

/// Собрать таблицу packs: (имя, сжатый размер, CRC).
pub fn pack_table(files: &[(&str, u32, u32)]) -> (Vec<u8>, Vec<u8>) {
    let mut table = Vec::new();
    for (_, size, crc) in files {
        table.extend(0u64.to_le_bytes());
        for v in [*size, *size, *crc, 0, *crc, 1] {
            table.extend(v.to_le_bytes());
        }
    }
    let names: Vec<u8> = files.iter().flat_map(|f| f.0.bytes().chain([0])).collect();
    let packed = lz4_flex::block::compress(&names);
    table.extend(&packed);
    table.extend(crc32fast::hash(&packed).to_le_bytes());
    let mut info = Vec::new();
    for v in [files.len() as u32, packed.len() as u32, names.len() as u32, table.len() as u32, crc32fast::hash(&table)] {
        info.extend(v.to_le_bytes());
    }
    info.extend(b"DVPM");
    let mut footer = vec![0u8; 16];
    footer.extend(crc32fast::hash(&info).to_le_bytes());
    footer.extend(info);
    (footer, table)
}

/// Собрать список Steam: (путь, размер, SHA-1).
pub fn steam_manifest(files: &[(&str, u64, [u8; 20])]) -> Vec<u8> {
    fn varint(mut v: u64, o: &mut Vec<u8>) {
        while v >= 128 {
            o.push(v as u8 | 128);
            v >>= 7;
        }
        o.push(v as u8);
    }
    let mut body = Vec::new();
    for (name, size, sha) in files {
        let mut f = vec![0x0A];
        varint(name.len() as u64, &mut f);
        f.extend(name.bytes());
        f.push(0x10);
        varint(*size, &mut f);
        f.extend([0x18, 0, 0x2A, 20]);
        f.extend(sha);
        body.push(0x0A);
        varint(f.len() as u64, &mut body);
        body.extend(f);
    }
    let mut out = Vec::new();
    for (magic, b) in [(0x71F617D0u32, body.as_slice()), (0x1F4812BE, &[0x20, 0]), (0x32C415AB, &[])] {
        out.extend(magic.to_le_bytes());
        out.extend((b.len() as u32).to_le_bytes());
        out.extend(b);
    }
    out
}

/// DVPL типа 4 «LZ4 по блокам»: у игры такого нет, встречается в модах.
pub fn block_dvpl(data: &[u8], block: usize) -> Vec<u8> {
    let parts: Vec<(&[u8], Vec<u8>)> = data.chunks(block).map(|c| (c, lz4_flex::block::compress(c))).collect();
    let mut body = (parts.len() as u32).to_le_bytes().to_vec();
    let mut at = 4 + parts.len() * 24;
    for (raw, packed) in &parts {
        body.extend((at as u64).to_le_bytes());
        for v in [crc32fast::hash(packed), packed.len() as u32, crc32fast::hash(raw), raw.len() as u32] {
            body.extend(v.to_le_bytes());
        }
        at += packed.len();
    }
    body.extend(parts.iter().flat_map(|p| p.1.iter().copied()));
    let tail = [data.len() as u32, body.len() as u32, crc32fast::hash(&body), 4];
    body.extend(tail.iter().flat_map(|v| v.to_le_bytes()));
    body.extend(b"DVPL");
    body
}
