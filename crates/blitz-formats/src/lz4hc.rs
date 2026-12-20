//! Сжатие LZ4HC в формате LZ4 block (эталонная библиотека liblz4).

/// Уровень по умолчанию. Проверено на файлах 11.22: подавляющее большинство
/// .dvpl игры совпадает байт в байт при пересжатии именно с уровнем 12 (максимум).
pub const DEFAULT_LEVEL: i32 = 12;

pub fn compress_hc(data: &[u8], level: i32) -> Result<Vec<u8>, String> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    lz4::block::compress(data, Some(lz4::block::CompressionMode::HIGHCOMPRESSION(level)), false)
        .map_err(|e| e.to_string())
}
