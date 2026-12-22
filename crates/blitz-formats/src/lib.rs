//! Разбор форматов файлов World of Tanks Blitz. Только чтение исходных файлов;
//! запись — только в новые файлы, которые выбирает пользователь.

pub mod anim;
pub mod bcn;
pub mod dump;
pub mod dvpl;
pub mod export;
pub mod json;
pub mod ka;
pub mod keydiff;
pub mod lz4hc;
pub mod mesh;
pub mod model;
pub mod official;
pub mod picture;
pub mod play;
pub mod sc2;
pub mod scenario;
pub mod scg;
pub mod skeleton;
pub mod sprite;
#[cfg(any(test, feature = "test-files"))]
pub mod testdata;
pub mod texture;
pub mod util;
pub mod vfs;
pub mod wwise;

pub use util::{FormatError, Reader};
