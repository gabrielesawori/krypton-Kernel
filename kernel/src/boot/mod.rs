//! Informasi dari bootloader.
//!
//! Semua request Limine dideklarasikan di sini. [`BootInfo::get`] memeriksa
//! base revision dan mengumpulkan response yang wajib ada.

mod limine;

use self::limine::{
    BaseRevision, BootloaderInfoRequest, BootloaderInfoResponse, ExecutableAddressRequest,
    FirmwareType, FirmwareTypeRequest, FramebufferRequest, HhdmRequest, MemmapRequest,
    MemmapResponse, ModuleRequest, MpRequest, RequestsEndMarker, RequestsStartMarker, RsdpRequest,
};
pub use self::limine::{ExecutableAddressResponse, MemmapEntry, MemoryKind};
use ::mm::PhysAddr;

use crate::units::Bytes;

/// Base revision Limine yang dipakai Krypton.
const BASE_REVISION: u64 = 6;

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
#[unsafe(link_section = ".limine_requests")]
static MODULES: ModuleRequest = ModuleRequest::new_request();

/// Nama file initramfs di antara modul Limine (lihat `kernel/limine.conf`).
const INITRAMFS_NAME: &str = "initramfs.cpio";

#[used]
#[unsafe(link_section = ".limine_requests_end")]
static REQUESTS_END: RequestsEndMarker = RequestsEndMarker::new();

/// Informasi boot yang wajib ada.
pub struct BootInfo {
    pub bootloader: &'static BootloaderInfoResponse,
    pub hhdm_offset: u64,
    pub memory_map: &'static MemmapResponse,
    /// Lokasi fisik dan virtual image kernel.
    pub executable: &'static ExecutableAddressResponse,
    /// Alamat fisik RSDP ACPI, jika firmware menyediakannya.
    pub rsdp: Option<PhysAddr>,
    /// Framebuffer pertama, jika ada layar.
    pub framebuffer: Option<FramebufferInfo>,
    /// Arsip initramfs (cpio newc) yang dimuat bootloader.
    pub initramfs: Option<&'static [u8]>,
}

/// Framebuffer linear dari bootloader.
#[derive(Clone, Copy, Debug)]
pub struct FramebufferInfo {
    pub address: PhysAddr,
    pub width: usize,
    pub height: usize,
    /// Byte per baris piksel.
    pub pitch: usize,
    pub bpp: u16,
    /// 1 berarti RGB, satu-satunya model yang didefinisikan Limine.
    pub memory_model: u8,
    /// `(ukuran, geser)` setiap komponen warna, dalam bit.
    pub red: (u8, u8),
    pub green: (u8, u8),
    pub blue: (u8, u8),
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

        let hhdm_offset = HHDM.response().expect("no HHDM response").offset();
        // Limine memberi alamat di direct map (HHDM). Alamat di bawah offset
        // HHDM diperlakukan sebagai alamat fisik, untuk berjaga-jaga jika
        // perilaku ini berubah.
        let physical =
            |address: u64| PhysAddr::new(address.checked_sub(hhdm_offset).unwrap_or(address));
        let rsdp = RSDP.response().map(|r| physical(r.address() as u64));
        let framebuffer = FRAMEBUFFER
            .response()
            .and_then(|r| r.framebuffers().first())
            .map(|fb| FramebufferInfo {
                address: physical(fb.address as u64),
                width: fb.width as usize,
                height: fb.height as usize,
                pitch: fb.pitch as usize,
                bpp: fb.bpp,
                memory_model: fb.memory_model,
                red: (fb.red_mask_size, fb.red_mask_shift),
                green: (fb.green_mask_size, fb.green_mask_shift),
                blue: (fb.blue_mask_size, fb.blue_mask_shift),
            });

        Self {
            bootloader: BOOTLOADER_INFO
                .response()
                .expect("no bootloader info response"),
            hhdm_offset,
            memory_map: MEMMAP.response().expect("no memory map response"),
            executable: EXECUTABLE_ADDRESS
                .response()
                .expect("no executable address response"),
            rsdp,
            framebuffer,
            initramfs: MODULES.response().and_then(|r| {
                r.modules()
                    .iter()
                    .find(|m| m.path().ends_with(INITRAMFS_NAME))
                    .map(|m| m.bytes())
            }),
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

        log::info!(
            "kernel: physical base {:#x}, virtual base {:#x}",
            self.executable.physical_base,
            self.executable.virtual_base,
        );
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

        match &self.framebuffer {
            Some(fb) => log::info!(
                "framebuffer: {}x{}, {} bpp at physical {:#x}",
                fb.width,
                fb.height,
                fb.bpp,
                fb.address
            ),
            None => log::info!("framebuffer: none"),
        }

        match self.rsdp {
            Some(rsdp) => log::info!("ACPI RSDP at physical {rsdp:#x}"),
            None => log::warn!("ACPI RSDP not found"),
        }

        match self.initramfs {
            Some(archive) => log::info!("initramfs: {}", Bytes(archive.len() as u64)),
            None => log::warn!("no initramfs module; user programs cannot start"),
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
            Bytes(usable),
            Bytes(reclaimable),
        );
    }
}
