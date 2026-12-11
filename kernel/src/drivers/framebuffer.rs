//! Framebuffer linear dari bootloader, dipakai sebagai konsol teks.

use core::fmt;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use ::console::{Channel, Console, Framebuffer, PixelFormat};
use ::mm::PageFlags;
use arch::x86_64::paging::MapError;

use crate::boot::FramebufferInfo;
use crate::mm::mmio;

/// Model memori RGB, satu-satunya yang didefinisikan protokol Limine.
const MEMORY_MODEL_RGB: u8 = 1;

static TAKEN: AtomicBool = AtomicBool::new(false);
/// Alamat virtual framebuffer setelah dipetakan, untuk tes.
static MAPPED_AT: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub enum Error {
    UnsupportedModel(u8),
    UnsupportedDepth(u16),
    Map(MapError),
    Console(::console::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedModel(model) => write!(f, "unsupported memory model {model}"),
            Self::UnsupportedDepth(bpp) => write!(f, "unsupported depth of {bpp} bits per pixel"),
            Self::Map(error) => write!(f, "cannot map it ({error:?})"),
            Self::Console(error) => write!(f, "unusable geometry ({error:?})"),
        }
    }
}

/// Memetakan framebuffer dengan write-combining dan membuat konsol di
/// atasnya. Hanya boleh berhasil sekali, karena konsol memegang `&mut` ke
/// seluruh memori framebuffer.
pub fn init(info: &FramebufferInfo) -> Result<Console<'static>, Error> {
    if info.memory_model != MEMORY_MODEL_RGB {
        return Err(Error::UnsupportedModel(info.memory_model));
    }
    if !info.bpp.is_multiple_of(8) {
        return Err(Error::UnsupportedDepth(info.bpp));
    }
    let channel = |(size, shift): (u8, u8)| Channel { shift, size };
    let format = PixelFormat {
        bytes_per_pixel: usize::from(info.bpp / 8),
        red: channel(info.red),
        green: channel(info.green),
        blue: channel(info.blue),
    };
    let len = info.pitch * info.height;
    assert!(
        !TAKEN.swap(true, Ordering::Relaxed),
        "framebuffer console created twice"
    );

    let virt = mmio::map_physical(
        info.address,
        len as u64,
        PageFlags::WRITE | PageFlags::WRITE_COMBINING,
    )
    .map_err(Error::Map)?;
    MAPPED_AT.store(virt.as_u64(), Ordering::Relaxed);
    // SAFETY: `virt` baru saja dipetakan secara permanen dan mencakup
    // `pitch * height` byte framebuffer. Page table Limine sudah tidak aktif,
    // dan `TAKEN` menjamin slice ini satu-satunya akses ke memori itu.
    let bytes = unsafe { core::slice::from_raw_parts_mut(virt.as_mut_ptr::<u8>(), len) };
    let framebuffer = Framebuffer::new(bytes, info.width, info.height, info.pitch, format)
        .map_err(Error::Console)?;
    Ok(Console::new(framebuffer))
}

/// Alamat virtual framebuffer, jika sudah dipetakan.
#[cfg(feature = "ktest")]
pub fn mapping() -> Option<::mm::VirtAddr> {
    Some(MAPPED_AT.load(Ordering::Relaxed))
        .filter(|&address| address != 0)
        .map(::mm::VirtAddr::new)
}
