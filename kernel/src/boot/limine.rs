//! Binding minimal untuk Limine boot protocol, base revision 6.
//!
//! Spesifikasi: <https://github.com/Limine-Bootloader/limine-protocol/blob/trunk/PROTOCOL.md>
//!
//! Krypton memakai binding sendiri karena crate `limine` versi terbaru butuh
//! Rust nightly, sedangkan Krypton dibangun dengan Rust stable.
//!
//! Cara kerjanya: kernel menaruh struktur *request* di section
//! `.limine_requests`. Sebelum melompat ke kernel, bootloader mencari request
//! itu di image dan menulis pointer ke struktur *response* di field `response`.
//! Semua pointer di dalam response sudah berupa alamat virtual (HHDM).

use core::cell::UnsafeCell;
use core::ffi::{CStr, c_char};
use core::ptr;

const COMMON_MAGIC: [u64; 2] = [0xc7b1dd30df4c8b88, 0x0a82e883a194f07b];
const BASE_REVISION_MAGIC: [u64; 2] = [0xf9562b2d5c95a6c8, 0x6a7b384944536bdc];

/// Penanda awal area request. Bootloader hanya mencari request setelah penanda ini.
#[repr(C, align(8))]
pub struct RequestsStartMarker([u64; 4]);

impl RequestsStartMarker {
    pub const fn new() -> Self {
        Self([
            0xf6b8f4b39de7d1ae,
            0xfab91a6940fcb9cf,
            0x785c6ed015d3e316,
            0x181e920a7852b9d9,
        ])
    }
}

/// Penanda akhir area request.
#[repr(C, align(8))]
pub struct RequestsEndMarker([u64; 2]);

impl RequestsEndMarker {
    pub const fn new() -> Self {
        Self([0xadc0e0531bb10d03, 0x9572709f31764c62])
    }
}

/// Tag base revision. Bootloader menulis ulang tag ini untuk memberi tahu
/// revisi mana yang benar-benar dipakai.
#[repr(C, align(8))]
pub struct BaseRevision(UnsafeCell<[u64; 3]>);

// SAFETY: hanya bootloader yang menulis tag ini, dan itu terjadi sebelum kernel
// berjalan. Setelah itu kernel hanya membacanya.
unsafe impl Sync for BaseRevision {}

impl BaseRevision {
    pub const fn new(revision: u64) -> Self {
        Self(UnsafeCell::new([
            BASE_REVISION_MAGIC[0],
            BASE_REVISION_MAGIC[1],
            revision,
        ]))
    }

    /// Apakah bootloader mendukung revisi yang diminta.
    pub fn is_supported(&self) -> bool {
        self.read(2) == 0
    }

    /// Revisi yang dipakai bootloader, jika bootloader melaporkannya.
    pub fn loaded(&self) -> Option<u64> {
        let value = self.read(1);
        (value != BASE_REVISION_MAGIC[1]).then_some(value)
    }

    fn read(&self, index: usize) -> u64 {
        // SAFETY: `index` < 3 dan cell selalu valid. Pembacaan volatile mencegah
        // compiler memakai nilai awal karena bootloader menulis di luar
        // pengetahuan compiler.
        unsafe { ptr::read_volatile(self.0.get().cast::<u64>().add(index)) }
    }
}

/// Satu request Limine dengan response bertipe `R` dan field tambahan `E`.
#[repr(C, align(8))]
pub struct Request<R, E = ()> {
    id: [u64; 4],
    revision: u64,
    response: UnsafeCell<*const R>,
    extra: E,
}

// SAFETY: field `response` hanya ditulis oleh bootloader sebelum kernel
// berjalan. Setelah itu request hanya dibaca.
unsafe impl<R, E: Sync> Sync for Request<R, E> {}

impl<R> Request<R> {
    const fn new(id: [u64; 2]) -> Self {
        Self::with_extra(id, ())
    }
}

impl<R, E> Request<R, E> {
    const fn with_extra(id: [u64; 2], extra: E) -> Self {
        Self {
            id: [COMMON_MAGIC[0], COMMON_MAGIC[1], id[0], id[1]],
            revision: 0,
            response: UnsafeCell::new(ptr::null()),
            extra,
        }
    }

    /// Response dari bootloader, atau `None` jika request tidak dipenuhi.
    pub fn response(&self) -> Option<&'static R> {
        // SAFETY: field ini selalu valid untuk dibaca. Pembacaan volatile
        // diperlukan karena nilainya ditulis oleh bootloader.
        let response = unsafe { ptr::read_volatile(self.response.get()) };
        // SAFETY: jika tidak null, bootloader menjamin pointer ini menunjuk ke
        // response yang valid di memori bootloader-reclaimable. Kernel tidak
        // memakai ulang memori itu selama info boot masih dibutuhkan.
        unsafe { response.as_ref() }
    }
}

/// Mengubah string C dari bootloader menjadi `&str`.
///
/// # Safety
///
/// `ptr` harus menunjuk ke string berakhiran nol yang valid selamanya.
unsafe fn c_str(ptr: *const c_char) -> &'static str {
    // SAFETY: dijamin oleh pemanggil.
    let s = unsafe { CStr::from_ptr(ptr) };
    s.to_str().unwrap_or("<invalid utf-8>")
}

/// Mengubah array pointer dari bootloader menjadi slice.
///
/// # Safety
///
/// `ptr` harus menunjuk ke `len` pointer non-null yang valid selamanya.
unsafe fn ptr_array<T>(ptr: *const *const T, len: u64) -> &'static [&'static T] {
    // SAFETY: `&T` dan `*const T` non-null punya representasi yang sama, dan
    // sisanya dijamin oleh pemanggil.
    unsafe { core::slice::from_raw_parts(ptr.cast::<&T>(), len as usize) }
}

// ---------------------------------------------------------------------------
// Bootloader info

pub type BootloaderInfoRequest = Request<BootloaderInfoResponse>;

impl BootloaderInfoRequest {
    pub const fn new_request() -> Self {
        Self::new([0xf55038d8e2a1202f, 0x279426fcf5f59740])
    }
}

#[repr(C)]
pub struct BootloaderInfoResponse {
    revision: u64,
    name: *const c_char,
    version: *const c_char,
}

impl BootloaderInfoResponse {
    pub fn name(&self) -> &'static str {
        // SAFETY: spesifikasi menjamin string berakhiran nol di memori bootloader.
        unsafe { c_str(self.name) }
    }

    pub fn version(&self) -> &'static str {
        // SAFETY: sama seperti `name`.
        unsafe { c_str(self.version) }
    }
}

// ---------------------------------------------------------------------------
// Firmware type

pub type FirmwareTypeRequest = Request<FirmwareTypeResponse>;

impl FirmwareTypeRequest {
    pub const fn new_request() -> Self {
        Self::new([0x8c2f75d90bef28a8, 0x7045a4688eac00c3])
    }
}

#[repr(C)]
pub struct FirmwareTypeResponse {
    revision: u64,
    firmware_type: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirmwareType {
    Bios,
    Efi32,
    Efi64,
    Sbi,
    Unknown(u64),
}

impl FirmwareTypeResponse {
    pub fn firmware_type(&self) -> FirmwareType {
        match self.firmware_type {
            0 => FirmwareType::Bios,
            1 => FirmwareType::Efi32,
            2 => FirmwareType::Efi64,
            3 => FirmwareType::Sbi,
            other => FirmwareType::Unknown(other),
        }
    }
}

// ---------------------------------------------------------------------------
// HHDM (higher half direct map)

pub type HhdmRequest = Request<HhdmResponse>;

impl HhdmRequest {
    pub const fn new_request() -> Self {
        Self::new([0x48dcf1cb8ad2b852, 0x63984e959a98244b])
    }
}

#[repr(C)]
pub struct HhdmResponse {
    revision: u64,
    offset: u64,
}

impl HhdmResponse {
    /// Alamat virtual tempat alamat fisik 0 dipetakan.
    pub fn offset(&self) -> u64 {
        self.offset
    }
}

// ---------------------------------------------------------------------------
// Memory map

pub type MemmapRequest = Request<MemmapResponse>;

impl MemmapRequest {
    pub const fn new_request() -> Self {
        Self::new([0x67cf3d9d378a806f, 0xe304acdfc50c3c62])
    }
}

#[repr(C)]
pub struct MemmapResponse {
    revision: u64,
    entry_count: u64,
    entries: *const *const MemmapEntry,
}

impl MemmapResponse {
    /// Entri memory map, terurut berdasarkan alamat dan tidak saling tumpang tindih.
    pub fn entries(&self) -> &'static [&'static MemmapEntry] {
        // SAFETY: spesifikasi menjamin `entries` menunjuk ke `entry_count`
        // pointer yang valid.
        unsafe { ptr_array(self.entries, self.entry_count) }
    }
}

#[repr(C)]
pub struct MemmapEntry {
    pub base: u64,
    pub length: u64,
    kind: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryKind {
    Usable,
    Reserved,
    AcpiReclaimable,
    AcpiNvs,
    BadMemory,
    BootloaderReclaimable,
    ExecutableAndModules,
    Framebuffer,
    ReservedMapped,
    Unknown(u64),
}

impl MemmapEntry {
    pub fn kind(&self) -> MemoryKind {
        match self.kind {
            0 => MemoryKind::Usable,
            1 => MemoryKind::Reserved,
            2 => MemoryKind::AcpiReclaimable,
            3 => MemoryKind::AcpiNvs,
            4 => MemoryKind::BadMemory,
            5 => MemoryKind::BootloaderReclaimable,
            6 => MemoryKind::ExecutableAndModules,
            7 => MemoryKind::Framebuffer,
            8 => MemoryKind::ReservedMapped,
            other => MemoryKind::Unknown(other),
        }
    }
}

// ---------------------------------------------------------------------------
// MP (multiprocessor), x86_64

/// Minta bootloader menyalakan mode x2APIC jika tersedia.
pub const MP_REQUEST_X2APIC: u64 = 1 << 0;
const MP_RESPONSE_X2APIC: u32 = 1 << 0;

pub type MpRequest = Request<MpResponse, u64>;

impl MpRequest {
    pub const fn new_request(flags: u64) -> Self {
        Self::with_extra([0x95a67b819a1b857e, 0xa0b61b723b6a73e0], flags)
    }
}

#[repr(C)]
pub struct MpResponse {
    revision: u64,
    flags: u32,
    bsp_lapic_id: u32,
    cpu_count: u64,
    cpus: *const *const MpInfo,
}

impl MpResponse {
    pub fn x2apic(&self) -> bool {
        self.flags & MP_RESPONSE_X2APIC != 0
    }

    pub fn bsp_lapic_id(&self) -> u32 {
        self.bsp_lapic_id
    }

    /// Semua CPU, termasuk bootstrap processor (BSP).
    pub fn cpus(&self) -> &'static [&'static MpInfo] {
        // SAFETY: spesifikasi menjamin `cpus` menunjuk ke `cpu_count` pointer
        // yang valid.
        unsafe { ptr_array(self.cpus, self.cpu_count) }
    }
}

/// Info satu CPU. Field `goto_address` dipakai untuk menyalakan AP (mulai v0.5).
#[repr(C)]
pub struct MpInfo {
    pub processor_id: u32,
    pub lapic_id: u32,
    reserved: u64,
    goto_address: u64,
    extra_argument: u64,
}

// ---------------------------------------------------------------------------
// Framebuffer

pub type FramebufferRequest = Request<FramebufferResponse>;

impl FramebufferRequest {
    pub const fn new_request() -> Self {
        Self::new([0x9d5827dcd881dd75, 0xa3148604f6fab11b])
    }
}

#[repr(C)]
pub struct FramebufferResponse {
    revision: u64,
    framebuffer_count: u64,
    framebuffers: *const *const Framebuffer,
}

impl FramebufferResponse {
    pub fn framebuffers(&self) -> &'static [&'static Framebuffer] {
        // SAFETY: spesifikasi menjamin `framebuffers` menunjuk ke
        // `framebuffer_count` pointer yang valid.
        unsafe { ptr_array(self.framebuffers, self.framebuffer_count) }
    }
}

/// Framebuffer linear. Hanya field revisi 0 yang dideklarasikan; kernel tidak
/// pernah membaca melewati field ini.
#[repr(C)]
pub struct Framebuffer {
    pub address: *mut u8,
    pub width: u64,
    pub height: u64,
    pub pitch: u64,
    pub bpp: u16,
    pub memory_model: u8,
    pub red_mask_size: u8,
    pub red_mask_shift: u8,
    pub green_mask_size: u8,
    pub green_mask_shift: u8,
    pub blue_mask_size: u8,
    pub blue_mask_shift: u8,
    unused: [u8; 7],
    pub edid_size: u64,
    pub edid: *const u8,
}

// ---------------------------------------------------------------------------
// RSDP (ACPI)

pub type RsdpRequest = Request<RsdpResponse>;

impl RsdpRequest {
    pub const fn new_request() -> Self {
        Self::new([0xc5e77b6b397e7b43, 0x27637845accdcf3c])
    }
}

#[repr(C)]
pub struct RsdpResponse {
    revision: u64,
    address: *const u8,
}

impl RsdpResponse {
    /// Alamat tabel RSDP. Limine (base revision 6) memberi alamat di HHDM.
    pub fn address(&self) -> *const u8 {
        self.address
    }
}

// ---------------------------------------------------------------------------
// Module: file yang dimuat bootloader bersama kernel (misalnya initramfs)

pub type ModuleRequest = Request<ModuleResponse>;

impl ModuleRequest {
    pub const fn new_request() -> Self {
        Self::new([0x3e7e279702be32af, 0xca1c4f3bd1280cee])
    }
}

#[repr(C)]
pub struct ModuleResponse {
    revision: u64,
    module_count: u64,
    modules: *const *const File,
}

impl ModuleResponse {
    pub fn modules(&self) -> &'static [&'static File] {
        // SAFETY: spesifikasi menjamin `modules` menunjuk ke `module_count`
        // pointer yang valid.
        unsafe { ptr_array(self.modules, self.module_count) }
    }
}

/// File yang dimuat bootloader. Hanya field awal yang dideklarasikan; kernel
/// tidak pernah membaca melewati field ini.
#[repr(C)]
pub struct File {
    revision: u64,
    address: *const u8,
    size: u64,
    path: *const c_char,
    string: *const c_char,
}

impl File {
    pub fn path(&self) -> &'static str {
        // SAFETY: spesifikasi menjamin `path` string berakhiran nol yang valid.
        unsafe { c_str(self.path) }
    }

    /// Isi file. Alamatnya di direct map (HHDM), yang juga dipetakan page
    /// table kernel, dan memorinya (`ExecutableAndModules`) tidak pernah
    /// dipakai ulang.
    pub fn bytes(&self) -> &'static [u8] {
        // SAFETY: bootloader menjamin `address` menunjuk `size` byte isi file
        // yang hidup selama kernel berjalan.
        unsafe { core::slice::from_raw_parts(self.address, self.size as usize) }
    }
}

// ---------------------------------------------------------------------------
// Executable address

pub type ExecutableAddressRequest = Request<ExecutableAddressResponse>;

impl ExecutableAddressRequest {
    pub const fn new_request() -> Self {
        Self::new([0x71ba76863cc55f63, 0xb2644a48c516a487])
    }
}

#[repr(C)]
pub struct ExecutableAddressResponse {
    revision: u64,
    pub physical_base: u64,
    pub virtual_base: u64,
}
