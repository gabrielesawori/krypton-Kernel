//! Driver perangkat.
//!
//! Driver akan dipindah ke crate sendiri di `crates/drivers/` begitu jumlahnya
//! bertambah (lihat ROADMAP §5).

pub mod framebuffer;
pub mod hpet;
pub mod i8042;
pub mod pit;
pub mod uart16550;
