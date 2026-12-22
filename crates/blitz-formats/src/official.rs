//! Официальные списки файлов игры, с которыми сверяются моды:
//! - packs: таблица игры `local_copy_server_file_table.block` с подвалом `DVPM` — размер и CRC32
//!   каждого докачанного файла; тот же набор лежит текстом в `dvpl_file_info_cache.txt`;
//! - Data: список файлов версии, который Steam держит в `depotcache` — размер и SHA-1.
//!
//! Устройство проверено на 11.22: все 825 докачанных файлов совпали с таблицей по размеру и CRC.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::{dvpl, vfs};

/// Запись таблицы packs. Нулевой размер — файл не докачивается, он лежит в Data.
#[derive(Debug, Clone, PartialEq)]
pub struct PackFile {
    /// Имя в структуре игры, без «.dvpl».
    pub name: String,
    /// Размер и CRC32 сжатого содержимого (без 20 байт подвала DVPL).
    pub size: u32,
    pub crc: u32,
    pub unpacked: u32,
}

/// Ключ поиска: без «.dvpl», в нижнем регистре.
pub fn key(name: &str) -> String {
    dvpl::strip_dvpl_suffix(name).unwrap_or(name).replace('\\', "/").to_lowercase()
}

fn u32_at(b: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(i..i.checked_add(4)?)?.try_into().ok()?))
}

/// Подвал (44 байта): 8 нулей, CRC и размер метаданных, CRC остатка подвала, число файлов,
/// размеры имён (сжатый и полный), размер и CRC таблицы, «DVPM». Таблица: по 32 байта на файл
/// (смещение u64, сжатый и полный размер, CRC, тип, CRC распакованного, номер набора), затем
/// имена через ноль одним блоком LZ4 и его CRC.
pub fn parse_pack_table(footer: &[u8], table: &[u8]) -> Result<HashMap<String, PackFile>, String> {
    if footer.len() != 44 || !footer.ends_with(b"DVPM") {
        return Err("подвал таблицы packs незнакомого вида".into());
    }
    let f = |i: usize| u32_at(footer, i).unwrap_or(0) as usize;
    if crc32fast::hash(&footer[20..]) as usize != f(16) || table.len() != f(32) || crc32fast::hash(table) as usize != f(36) {
        return Err("таблица packs повреждена: размер или CRC не сходится".into());
    }
    let (count, packed, full) = (f(20), f(24), f(28));
    let start = count.checked_mul(32).ok_or("таблица packs: неверное число файлов")?;
    let block = table.get(start..start.saturating_add(packed)).ok_or("таблица packs: имена обрезаны")?;
    if full > 256 << 20 {
        return Err("таблица packs: слишком длинный список имён".into());
    }
    let names = lz4_flex::block::decompress(block, full).map_err(|e| format!("таблица packs: {e}"))?;
    let mut out = HashMap::with_capacity(count);
    for (i, n) in names.split(|&b| b == 0).take(count).enumerate() {
        let e = &table[i * 32..];
        let name = String::from_utf8_lossy(n).into_owned();
        let file = PackFile { size: u32_at(e, 8).unwrap_or(0), unpacked: u32_at(e, 12).unwrap_or(0), crc: u32_at(e, 16).unwrap_or(0), name };
        out.insert(key(&file.name), file);
    }
    if out.len() != count {
        return Err(format!("таблица packs: файлов {count}, а имён {}", out.len()));
    }
    Ok(out)
}

/// `dvpl_file_info_cache.txt`: по три строки на файл — имя, «сжатый полный», «crc crc_полного».
pub fn parse_info_cache(text: &str) -> HashMap<String, PackFile> {
    let lines: Vec<&str> = text.lines().collect();
    let mut out = HashMap::new();
    for t in lines.chunks_exact(3) {
        let two = |s: &str, radix: u32| -> Option<(u32, u32)> {
            let (a, b) = s.trim().split_once(' ')?;
            Some((u32::from_str_radix(a, radix).ok()?, u32::from_str_radix(b, radix).ok()?))
        };
        if let (Some((size, unpacked)), Some((crc, _))) = (two(t[1], 10), two(t[2], 16)) {
            let name = dvpl::strip_dvpl_suffix(t[0]).unwrap_or(t[0]).to_string();
            out.insert(key(&name), PackFile { name, size, crc, unpacked });
        }
    }
    out
}

/// Официальный список packs: таблица игры, а если её нет или она испорчена — текстовый кэш.
/// Возвращает и название источника.
pub fn read_pack_list(packs: &Path) -> Result<(HashMap<String, PackFile>, &'static str), String> {
    let read = |n: &str| std::fs::read(packs.join(n)).map_err(|e| format!("{n}: {e}"));
    let table = read("local_copy_server_footer.footer").and_then(|f| parse_pack_table(&f, &read("local_copy_server_file_table.block")?));
    let why = match table {
        Ok(t) => return Ok((t, "таблица игры")),
        Err(e) => e,
    };
    let cache = parse_info_cache(&String::from_utf8_lossy(&read("dvpl_file_info_cache.txt").map_err(|_| why.clone())?));
    if cache.is_empty() { Err(why) } else { Ok((cache, "dvpl_file_info_cache.txt")) }
}

/// Файл из списка Steam.
#[derive(Debug, Clone, PartialEq)]
pub struct SteamFile {
    pub size: u64,
    pub sha1: [u8; 20],
}

struct Proto<'a>(&'a [u8]);

impl<'a> Proto<'a> {
    fn varint(&mut self) -> Option<u64> {
        let (mut v, mut shift) = (0u64, 0);
        loop {
            let (&b, rest) = self.0.split_first()?;
            self.0 = rest;
            v |= ((b & 127) as u64).checked_shl(shift)?;
            if b < 128 {
                return Some(v);
            }
            shift += 7;
        }
    }

    /// Следующее поле: (номер, число, байты). `None` — конец или мусор.
    fn field(&mut self) -> Option<(u64, u64, &'a [u8])> {
        let tag = self.varint()?;
        let take = |s: &mut Self, n: usize| {
            let b = s.0.get(..n)?;
            s.0 = &s.0[n..];
            Some(b)
        };
        Some(match tag & 7 {
            0 => (tag >> 3, self.varint()?, &[]),
            1 => (tag >> 3, 0, take(self, 8)?),
            2 => {
                let n = usize::try_from(self.varint()?).ok()?;
                (tag >> 3, 0, take(self, n)?)
            }
            5 => (tag >> 3, 0, take(self, 4)?),
            _ => return None,
        })
    }
}

/// Список файлов Steam (`depotcache/<депо>_<номер>.manifest`): куски «метка, длина, данные»,
/// внутри protobuf. Ключи — пути от папки игры в нижнем регистре, вместе с «data/» и «.dvpl».
pub fn parse_steam_manifest(data: &[u8]) -> Result<HashMap<String, SteamFile>, String> {
    let (mut files, mut encrypted, mut pos) = (HashMap::new(), false, 0usize);
    while let (Some(magic), Some(len)) = (u32_at(data, pos), u32_at(data, pos + 4)) {
        let body = data.get(pos + 8..(pos + 8).saturating_add(len as usize)).ok_or("список Steam обрезан")?;
        let mut p = Proto(body);
        match magic {
            0x71F617D0 => {
                while let Some((id, _, b)) = p.field() {
                    if id != 1 {
                        continue;
                    }
                    let (mut name, mut size, mut flags, mut sha) = (String::new(), 0, 0, [0u8; 20]);
                    let mut f = Proto(b);
                    while let Some((id, n, b)) = f.field() {
                        match id {
                            1 => name = String::from_utf8_lossy(b).replace('\\', "/").to_lowercase(),
                            2 => size = n,
                            3 => flags = n,
                            5 if b.len() == 20 => sha.copy_from_slice(b),
                            _ => {}
                        }
                    }
                    // 64 — папка.
                    if flags & 64 == 0 && !name.is_empty() {
                        files.insert(name, SteamFile { size, sha1: sha });
                    }
                }
            }
            0x1F4812BE => {
                while let Some((id, n, _)) = p.field() {
                    encrypted |= id == 4 && n != 0;
                }
            }
            0x32C415AB => break,
            _ => {}
        }
        pos += 8 + len as usize;
    }
    if encrypted {
        return Err("имена в списке Steam зашифрованы".into());
    }
    if files.is_empty() {
        return Err("список Steam пустой или незнакомого вида".into());
    }
    Ok(files)
}

/// Установленные депо из `appmanifest_<игра>.acf`: (депо, номер списка).
fn installed_depots(acf: &str) -> Vec<(String, String)> {
    let Some(i) = acf.find("\"InstalledDepots\"") else { return Vec::new() };
    let mut out = Vec::new();
    let (mut depth, mut depot) = (0, String::new());
    let mut words = Vec::new();
    for line in acf[i..].lines().skip(1) {
        match line.trim() {
            "{" => depth += 1,
            "}" => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            l => {
                words.clear();
                words.extend(l.split('"').filter(|s| !s.trim().is_empty()));
                match words.as_slice() {
                    [d] if depth == 1 => depot = d.to_string(),
                    ["manifest", m] => out.push((depot.clone(), m.to_string())),
                    _ => {}
                }
            }
        }
    }
    out
}

/// Официальный список папки Data (её путь — `…/steamapps/common/World of Tanks Blitz/Data`).
/// Ключи — пути внутри Data в нижнем регистре, как на диске (с «.dvpl»).
pub fn read_steam_list(data_dir: &Path) -> Result<HashMap<String, SteamFile>, String> {
    let steamapps = data_dir.ancestors().find(|a| a.file_name().is_some_and(|n| n.eq_ignore_ascii_case("steamapps"))).ok_or("папка Data — не из Steam")?;
    let acf = steamapps.join(format!("appmanifest_{}.acf", vfs::STEAM_APP_ID));
    let acf = std::fs::read_to_string(&acf).map_err(|e| format!("{}: {e}", acf.display()))?;
    // Библиотека может быть на другом диске, а depotcache — только у самого Steam.
    let mut places: Vec<PathBuf> = steamapps.parent().map(|p| p.to_path_buf()).into_iter().collect();
    places.extend(vfs::steam_dirs());
    let mut files = HashMap::new();
    let mut why = "в Steam нет списка файлов этой версии".to_string();
    for (depot, manifest) in installed_depots(&acf) {
        let name = format!("{depot}_{manifest}.manifest");
        let Some(raw) = places.iter().find_map(|p| std::fs::read(p.join("depotcache").join(&name)).ok()) else { continue };
        match parse_steam_manifest(&raw) {
            Ok(m) => files.extend(m.into_iter().filter_map(|(k, v)| Some((k.strip_prefix("data/")?.to_string(), v)))),
            Err(e) => why = e,
        }
    }
    if files.is_empty() { Err(why) } else { Ok(files) }
}

/// SHA-1 файла (только чтение).
pub fn sha1_file(path: &Path) -> std::io::Result<[u8; 20]> {
    use std::io::Read;
    let mut f = std::fs::File::open(path)?;
    let mut h = sha1_smol::Sha1::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        match f.read(&mut buf)? {
            0 => return Ok(h.digest().bytes()),
            n => h.update(&buf[..n]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testdata::{pack_table, steam_manifest};

    #[test]
    fn pack_table_roundtrip_and_damage() {
        let (footer, table) = pack_table(&[("Gfx/UI/A.packed.webp", 120, 0xAABBCCDD), ("3d/Maps/x.sc2", 0, 0)]);
        let t = parse_pack_table(&footer, &table).unwrap();
        assert_eq!(t[&key("gfx\\ui\\a.PACKED.webp.dvpl")], PackFile { name: "Gfx/UI/A.packed.webp".into(), size: 120, crc: 0xAABBCCDD, unpacked: 120 });
        assert_eq!(t["3d/maps/x.sc2"].size, 0);
        let mut bad = table.clone();
        bad[9] ^= 1;
        assert!(parse_pack_table(&footer, &bad).unwrap_err().contains("повреждена"));
        assert!(parse_pack_table(&footer[..40], &table).is_err());
    }

    #[test]
    fn info_cache_text() {
        let t = parse_info_cache("UI/a.yaml.dvpl\r\n87663 897206\r\ned5b9ec3 2808ecbb\r\n3d/b.sc2.dvpl\r\n0 0\r\n0 0\r\nмусор\r\n");
        assert_eq!(t.len(), 2);
        assert_eq!(t["ui/a.yaml"], PackFile { name: "UI/a.yaml".into(), size: 87663, crc: 0xed5b9ec3, unpacked: 897206 });
    }

    #[test]
    fn steam_manifest_and_acf() {
        let m = steam_manifest(&[("Data\\UI\\A.yaml.dvpl", 300, [7; 20]), ("wotblitz.exe", 5, [1; 20])]);
        let f = parse_steam_manifest(&m).unwrap();
        assert_eq!(f["data/ui/a.yaml.dvpl"], SteamFile { size: 300, sha1: [7; 20] });
        assert!(parse_steam_manifest(&m[..m.len() / 2]).is_err());
        assert!(parse_steam_manifest(b"PK").is_err());
        let acf = "\"AppState\"\n{\n\t\"appid\"\t\"444200\"\n\t\"InstalledDepots\"\n\t{\n\t\t\"444202\"\n\t\t{\n\t\t\t\"manifest\"\t\t\"703\"\n\t\t\t\"size\"\t\t\"22\"\n\t\t}\n\t}\n\t\"SharedDepots\"\n\t{\n\t\t\"1\"\t\t\"2\"\n\t}\n}\n";
        assert_eq!(installed_depots(acf), [("444202".to_string(), "703".to_string())]);
    }
}
