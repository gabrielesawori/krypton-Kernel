//! Informasi dari bootloader.
//!
//! Semua request Limine dideklarasikan di sini. [`BootInfo::get`] memeriksa
//! base revision dan mengumpulkan response yang wajib ada.

mod limine;

use core::fmt;

use self::limine::{
    BaseRevision, BootloaderInfoRequest, BootloaderInfoResponse, ExecutableAddressRequest,
    FirmwareType, FirmwareTypeRequest, FramebufferRequest, HhdmRequest, MemmapRequest,
    MemmapResponse, MemoryKind, MpRequest, RequestsEndMarker, RequestsStartMarker, RsdpRequest,
    StackSizeRequest,
};

/// Base revision Limine yang dipakai Krypton.
const BASE_REVISION: u64 = 6;

/// Ukuran stack kernel per CPU. Build debug Rust cukup boros stack.
const STACK_SIZE: u64 = 256 * 1024;

#[used]
#[unsafe(link_section = ".limine_requests_start")]
static REQUESTS_START: RequestsStartMarker = RequestsStartMarker::new();

#[used]
#[unsafe(link_section = ".limine_requests")]
static BASE_REVISION_TAG: BaseRevision = BaseRevision::new(BASE_REVISION);

#[used]
#[unsafe(link_section = ".limine_requests")]
static BOOTLOADER_INFO: BootloaderInfoRequest = BootloaderInfoRequest::new_request();

#[used]
#[unsafe(link_section = ".limine_requests")]
static FIRMWARE_TYPE: FirmwareTypeRequest = FirmwareTypeRequest::new_request();

#[used]
#[unsafe(link_section = ".limine_requests")]
static STACK_SIZE_REQUEST: StackSizeRequest = StackSizeRequest::new_request(STACK_SIZE);

#[used]
#[unsafe(link_section = ".limine_requests")]
static HHDM: HhdmRequest = HhdmRequest::new_request();

#[used]
#[unsafe(link_section = ".limine_requests")]
static MEMMAP: MemmapRequest = MemmapRequest::new_request();

#[used]
#[unsafe(link_section = ".limine_requests")]
static MP: MpRequest = MpRequest::new_request(limine::MP_REQUEST_X2APIC);

#[used]
#[unsafe(link_section = ".limine_requests")]
static FRAMEBUFFER: FramebufferRequest = FramebufferRequest::new_request();

#[used]
#[unsafe(link_section = ".limine_requests")]
static RSDP: RsdpRequest = RsdpRequest::new_request();

#[used]
#[unsafe(link_section = ".limine_requests")]
static EXECUTABLE_ADDRESS: ExecutableAddressRequest = ExecutableAddressRequest::new_request();

#[used]
#[unsafe(link_section = ".limine_requests_end")]
static REQUESTS_END: RequestsEndMarker = RequestsEndMarker::new();

/// Informasi boot yang wajib ada.
pub struct BootInfo {
    pub bootloader: &'static BootloaderInfoResponse,
    pub hhdm_offset: u64,
    pub memory_map: &'static MemmapResponse,
}

impl BootInfo {
    /// Memeriksa base revision dan mengambil response wajib dari bootloader.
    ///
    /// Panic jika bootloader terlalu lama atau response wajib tidak ada,
    /// karena kernel tidak bisa lanjut tanpa itu.
    pub fn get() -> Self {
        if !BASE_REVISION_TAG.is_supported() {
            panic!(
                "bootloader does not support Limine base revision {BASE_REVISION} \
                 (loaded revision: {:?}); please update Limine",
                BASE_REVISION_TAG.loaded()
            );
        }

        Self {
            bootloader: BOOTLOADER_INFO
                .response()
                .expect("no bootloader info response"),
            hhdm_offset: HHDM.response().expect("no HHDM response").offset(),
            memory_map: MEMMAP.response().expect("no memory map response"),
        }
    }

    /// Mencetak ringkasan informasi boot ke log.
    pub fn log_summary(&self) {
        log::info!(
            "bootloader: {} {} (base revision {})",
            self.bootloader.name(),
            self.bootloader.version(),
            BASE_REVISION_TAG.loaded().unwrap_or(BASE_REVISION),
        );

        if let Some(firmware) = FIRMWARE_TYPE.response() {
            let name = match firmware.firmware_type() {
                FirmwareType::Bios => "BIOS",
                FirmwareType::Efi32 => "UEFI (32-bit)",
                FirmwareType::Efi64 => "UEFI (64-bit)",
                FirmwareType::Sbi => "SBI",
                FirmwareType::Unknown(_) => "unknown",
            };
            log::info!("firmware: {name}");
        }

        if let Some(address) = EXECUTABLE_ADDRESS.response() {
            log::info!(
                "kernel: physical base {:#x}, virtual base {:#x}",
                address.physical_base,
                address.virtual_base,
            );
        }
        log::info!("HHDM offset: {:#x}", self.hhdm_offset);

        self.log_memory_map();

        if let Some(mp) = MP.response() {
            log::info!(
                "CPUs: {} (BSP LAPIC id {}, x2APIC {})",
                mp.cpus().len(),
                mp.bsp_lapic_id(),
                if mp.x2apic() { "on" } else { "off" },
            );
        }

        match FRAMEBUFFER
            .response()
            .and_then(|r| r.framebuffers().first())
        {
            Some(fb) => log::info!("framebuffer: {}x{}, {} bpp", fb.width, fb.height, fb.bpp),
            None => log::info!("framebuffer: none"),
        }

        match RSDP.response() {
            Some(rsdp) => log::info!("ACPI RSDP at {:p}", rsdp.address()),
            None => log::warn!("ACPI RSDP not found"),
        }
    }

    fn log_memory_map(&self) {
        let entries = self.memory_map.entries();
        let mut usable = 0;
        let mut reclaimable = 0;

        log::debug!("memory map ({} entries):", entries.len());
        for entry in entries {
            let kind = entry.kind();
            match kind {
                MemoryKind::Usable => usable += entry.length,
                MemoryKind::BootloaderReclaimable => reclaimable += entry.length,
                _ => {}
            }
            log::debug!(
                "  [{:#018x}-{:#018x}] {:?}",
                entry.base,
                entry.base + entry.length - 1,
                kind,
            );
        }

        log::info!(
            "memory: {} usable, {} bootloader-reclaimable",
            Size(usable),
            Size(reclaimable),
        );
    }
}

/// Menampilkan jumlah byte dalam satuan biner (KiB, MiB, GiB).
struct Size(u64);

impl fmt::Display for Size {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        const UNITS: [&str; 4] = ["B", "KiB", "MiB", "GiB"];
        let mut unit = 0;
        while unit + 1 < UNITS.len() && self.0 >= 1 << (10 * (unit + 1)) {
            unit += 1;
        }
        let divisor = 1u64 << (10 * unit);
        let whole = self.0 / divisor;
        // Satu angka desimal, dibulatkan ke bawah.
        let tenths = (self.0 % divisor) * 10 / divisor;
        if tenths == 0 {
            write!(f, "{whole} {}", UNITS[unit])
        } else {
            write!(f, "{whole}.{tenths} {}", UNITS[unit])
        }
    }
}

#[cfg(feature = "ktest")]
mod tests {
    use super::Size;
    use core::fmt::Write;

    /// Buffer kecil untuk menguji `Display` tanpa alokasi.
    struct Buf {
        data: [u8; 32],
        len: usize,
    }

    impl Write for Buf {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let end = self.len + s.len();
            self.data
                .get_mut(self.len..end)
                .ok_or(core::fmt::Error)?
                .copy_from_slice(s.as_bytes());
            self.len = end;
            Ok(())
        }
    }

    fn render(bytes: u64) -> Buf {
        let mut buf = Buf {
            data: [0; 32],
            len: 0,
        };
        write!(buf, "{}", Size(bytes)).unwrap();
        buf
    }

    fn assert_renders(bytes: u64, expected: &str) {
        let buf = render(bytes);
        assert_eq!(
            core::str::from_utf8(&buf.data[..buf.len]).unwrap(),
            expected
        );
    }

    ktest::ktest! {
        fn size_formats_exact_units() {
            assert_renders(0, "0 B");
            assert_renders(512, "512 B");
            assert_renders(4096, "4 KiB");
            assert_renders(512 * 1024 * 1024, "512 MiB");
            assert_renders(2 * 1024 * 1024 * 1024, "2 GiB");
        }
    }

    ktest::ktest! {
        fn size_formats_fractional_units() {
            assert_renders(1536, "1.5 KiB");
            assert_renders(1024 * 1024 + 512 * 1024, "1.5 MiB");
        }
    }
}
