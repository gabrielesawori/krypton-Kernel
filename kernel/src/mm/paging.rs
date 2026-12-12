//! Page table milik kernel.
//!
//! Saat boot, kernel masih memakai page table dari Limine, yang memetakan
//! seluruh image kernel sebagai satu kesatuan dan tidak tahu soal guard page.
//! Modul ini membangun hierarki baru:
//!
//! 1. direct map untuk semua RAM (bukan MMIO), `rw-`;
//! 2. image kernel per section dengan izin yang tepat: `.text` `r-x`,
//!    `.rodata` `r--`, `.data`/`.bss` `rw-`;
//! 3. tanpa guard page stack kernel;
//!
//! lalu memuatnya ke CR3. Sebelumnya PAT diprogram supaya tersedia tipe
//! cache write-combining, yang dipakai framebuffer (lewat [`super::mmio`]).

use arch::x86_64::paging::{self, Mapper, PageSize, PageTable, PagingFeatures, PhysMemory};
use mm::{PAGE_SIZE, PageFlags, PhysAddr, VirtAddr, align_down, align_up};

use super::{frame, phys_to_virt};
use crate::boot::{BootInfo, ExecutableAddressResponse, MemmapEntry, MemoryKind};
use crate::sync::SpinLock;
use crate::units::Bytes;

/// Akses memori fisik untuk [`Mapper`]: lewat direct map, dengan frame dari
/// allocator global.
pub(crate) struct KernelMemory;

impl PhysMemory for KernelMemory {
    fn table_ptr(&self, addr: PhysAddr) -> *mut PageTable {
        phys_to_virt(addr).as_mut_ptr()
    }

    fn alloc_table(&mut self) -> Option<PhysAddr> {
        frame::alloc_zeroed(0)
    }
}

/// Page table kernel yang sedang aktif.
static KERNEL_PAGE_TABLE: SpinLock<Option<Mapper<KernelMemory>>> = SpinLock::new(None);
/// Kemampuan paging CPU, untuk page table proses.
static FEATURES: crate::sync::Once<PagingFeatures> = crate::sync::Once::new();

// Batas section image kernel, didefinisikan di `kernel/linker-x86_64.ld`.
unsafe extern "C" {
    static __text_start: u8;
    static __text_end: u8;
    static __rodata_start: u8;
    static __rodata_end: u8;
    static __data_start: u8;
    static __data_end: u8;
}

pub(super) fn init(boot_info: &BootInfo) {
    let mut features = PagingFeatures::detect();
    // SAFETY: interrupt masih mati dan belum ada pemetaan write-combining.
    // Page table kernel diaktifkan sesudahnya, yang juga membuang TLB.
    features.write_combining = unsafe { paging::init_pat() };
    let free_before = frame::stats().free_frames;

    let root = frame::alloc_zeroed(0).expect("out of memory for the kernel page table");
    // SAFETY: `root` baru dialokasikan, berisi nol, dan hanya dipakai mapper ini.
    let mut mapper = unsafe { Mapper::new(root, KernelMemory, features) };

    map_direct(
        &mut mapper,
        boot_info.memory_map.entries(),
        boot_info.hhdm_offset,
    );
    map_kernel_image(&mut mapper, boot_info.executable);
    // Setiap address space proses menyalin entri PML4 separuh atas. Dengan
    // semua entri sudah menunjuk tabel, pemetaan kernel yang dibuat kemudian
    // (MMIO, misalnya) otomatis terlihat di semua proses.
    let preallocated = mapper
        .preallocate_kernel_half()
        .expect("out of memory for kernel page tables");
    log::debug!("paging: {preallocated} kernel PML4 entries preallocated");

    // SAFETY: hierarki baru memetakan semua yang dipakai setelah ini: kode
    // dan data kernel (termasuk GDT, IDT, dan stack boot) di alamat yang sama
    // seperti sebelumnya, serta semua RAM (termasuk response Limine) di
    // direct map dengan offset yang sama.
    unsafe { paging::activate(root) };
    paging::enable_global_pages();

    let tables = (free_before - frame::stats().free_frames) as u64;
    log::info!(
        "paging: kernel page table active (NX {}, 1 GiB pages {}, write-combining {}, {} of tables)",
        if features.no_execute { "on" } else { "off" },
        if features.huge_1g { "on" } else { "off" },
        if features.write_combining {
            "on"
        } else {
            "off"
        },
        Bytes(tables * PAGE_SIZE),
    );
    *KERNEL_PAGE_TABLE.lock() = Some(mapper);
    FEATURES.set(features);
}

/// Page table baru untuk sebuah proses: separuh bawah kosong, separuh atas
/// berbagi tabel dengan page table kernel. `None` jika memori habis.
pub(crate) fn new_user_mapper() -> Option<Mapper<KernelMemory>> {
    let root = frame::alloc_zeroed(0)?;
    let features = *FEATURES.get().expect("paging not initialized");
    // SAFETY: `root` baru dialokasikan, berisi nol, dan hanya dipakai mapper
    // ini.
    let mut mapper = unsafe { Mapper::new(root, KernelMemory, features) };
    mapper.share_kernel_half(kernel_root());
    Some(mapper)
}

/// PML4 page table kernel.
pub(crate) fn kernel_root() -> PhysAddr {
    KERNEL_PAGE_TABLE
        .lock()
        .as_ref()
        .expect("paging not initialized")
        .root()
}

/// Memetakan region baru di page table kernel.
pub(super) fn map_range(
    virt: VirtAddr,
    phys: PhysAddr,
    len: u64,
    flags: PageFlags,
) -> Result<(), paging::MapError> {
    KERNEL_PAGE_TABLE
        .lock()
        .as_mut()
        .expect("paging not initialized")
        .map_range(virt, phys, len, flags)
}

/// Terjemahan `virt` di page table kernel.
pub(super) fn translate(virt: VirtAddr) -> Option<paging::Translation> {
    KERNEL_PAGE_TABLE
        .lock()
        .as_ref()
        .expect("paging not initialized")
        .translate(virt)
}

/// Memetakan semua RAM ke direct map. Region yang bersebelahan digabung
/// supaya bisa memakai halaman besar; lubang (MMIO) tidak pernah dipetakan.
fn map_direct(mapper: &mut Mapper<KernelMemory>, memory_map: &[&MemmapEntry], hhdm_offset: u64) {
    let mut map = |start: u64, end: u64| {
        let virt = VirtAddr::new(hhdm_offset + start);
        mapper
            .map_range(
                virt,
                PhysAddr::new(start),
                end - start,
                PageFlags::WRITE | PageFlags::GLOBAL,
            )
            .unwrap_or_else(|e| panic!("direct map of {start:#x}..{end:#x} failed: {e:?}"));
    };

    let mut current: Option<(u64, u64)> = None;
    let mut mapped = 0;
    for entry in memory_map.iter().filter(|e| is_ram(e.kind())) {
        let start = align_down(entry.base, PAGE_SIZE);
        let end = align_up(entry.base + entry.length, PAGE_SIZE);
        current = match current {
            Some((s, e)) if start <= e => Some((s, e.max(end))),
            Some((s, e)) => {
                map(s, e);
                mapped += e - s;
                Some((start, end))
            }
            None => Some((start, end)),
        };
    }
    if let Some((s, e)) = current {
        map(s, e);
        mapped += e - s;
    }
    log::debug!("paging: direct map covers {}", Bytes(mapped));
}

/// Region memory map yang berisi RAM biasa dan aman dipetakan write-back.
fn is_ram(kind: MemoryKind) -> bool {
    matches!(
        kind,
        MemoryKind::Usable
            | MemoryKind::BootloaderReclaimable
            | MemoryKind::ExecutableAndModules
            | MemoryKind::AcpiReclaimable
            | MemoryKind::AcpiNvs
            | MemoryKind::ReservedMapped
    )
}

fn map_kernel_image(mapper: &mut Mapper<KernelMemory>, executable: &ExecutableAddressResponse) {
    let text = (&raw const __text_start, &raw const __text_end);
    let rodata = (&raw const __rodata_start, &raw const __rodata_end);
    let data = (&raw const __data_start, &raw const __data_end);

    let to_phys = |virt: VirtAddr| {
        PhysAddr::new(executable.physical_base + (virt.as_u64() - executable.virtual_base))
    };
    let bounds = |(start, end): (*const u8, *const u8)| {
        let start = VirtAddr::from_ptr(start);
        (start, VirtAddr::from_ptr(end).align_up(PAGE_SIZE) - start)
    };

    for (name, section, flags) in [
        ("text", text, PageFlags::EXECUTE | PageFlags::GLOBAL),
        ("rodata", rodata, PageFlags::GLOBAL),
    ] {
        let (start, len) = bounds(section);
        mapper
            .map_range(start, to_phys(start), len, flags)
            .unwrap_or_else(|e| panic!("mapping kernel .{name} failed: {e:?}"));
        log::debug!(
            "paging: kernel .{name} {start:#x}..{:#x} {flags:?}",
            start + len
        );
    }

    // `.data`/`.bss` dipetakan per halaman 4 KiB supaya guard page stack
    // (yang berada di `.bss`) bisa dilewati.
    let (start, len) = bounds(data);
    let flags = PageFlags::WRITE | PageFlags::GLOBAL;
    let mut guards = 0;
    for offset in (0..len).step_by(PAGE_SIZE as usize) {
        let page = start + offset;
        if super::stack_guard_pages().any(|(_, guard)| guard == page) {
            guards += 1;
            continue;
        }
        mapper
            .map(page, to_phys(page), PageSize::Size4K, flags)
            .unwrap_or_else(|e| panic!("mapping kernel .data page {page:#x} failed: {e:?}"));
    }
    let expected = super::stack_guard_pages().count();
    assert_eq!(
        guards, expected,
        "some stack guard pages are outside the kernel .data/.bss"
    );
    log::debug!(
        "paging: kernel .data {start:#x}..{:#x} {flags:?}, {guards} guard pages",
        start + len
    );
}

#[cfg(feature = "ktest")]
mod tests {
    use mm::PAGE_SIZE;

    use super::*;

    static READ_ONLY_VALUE: u64 = 0x5eed;
    static WRITABLE_VALUE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

    ktest::ktest! {
        fn framebuffer_is_mapped_write_combining() {
            const MSR_PAT: u32 = 0x277;
            // SAFETY: MSR PAT ada di CPU yang mendukung PAT, dan kernel hanya
            // berjalan di CPU seperti itu di QEMU.
            assert_eq!(unsafe { arch::x86_64::registers::read_msr(MSR_PAT) }, paging::PAT_LAYOUT);
            let Some(virt) = crate::drivers::framebuffer::mapping() else {
                log::warn!("no framebuffer; skipping");
                return;
            };
            let flags = translate(virt).expect("framebuffer mapped").flags;
            assert!(flags.contains(PageFlags::WRITE_COMBINING), "framebuffer mapped {flags:?}");
            assert!(!flags.contains(PageFlags::EXECUTE));
        }
    }

    ktest::ktest! {
        fn kernel_page_table_is_active() {
            let root = KERNEL_PAGE_TABLE.lock().as_ref().expect("paging initialized").root();
            assert_eq!(paging::active_root(), root);
        }
    }

    ktest::ktest! {
        fn kernel_sections_have_expected_permissions() {
            let text = translate(VirtAddr::from_ptr(init as *const ())).expect("text mapped");
            assert!(text.flags.contains(PageFlags::EXECUTE) && !text.flags.contains(PageFlags::WRITE));

            let rodata = translate(VirtAddr::from_ptr(&READ_ONLY_VALUE)).expect("rodata mapped");
            assert!(!rodata.flags.contains(PageFlags::EXECUTE) && !rodata.flags.contains(PageFlags::WRITE));

            let data = translate(VirtAddr::from_ptr(&WRITABLE_VALUE)).expect("data mapped");
            assert!(data.flags.contains(PageFlags::WRITE) && !data.flags.contains(PageFlags::EXECUTE));
            assert!(data.flags.contains(PageFlags::GLOBAL));
        }
    }

    ktest::ktest! {
        fn stack_guard_pages_are_unmapped() {
            for (name, guard) in crate::mm::stack_guard_pages() {
                assert_eq!(translate(guard), None, "guard page of {name} is mapped");
                assert!(translate(guard + PAGE_SIZE).is_some(), "bottom of {name} is not mapped");
                assert_eq!(crate::mm::stack_overflowed_into(guard + 8), Some(name));
            }
        }
    }

    ktest::ktest! {
        fn new_mapping_aliases_direct_map() {
            // Wilayah alamat yang belum dipakai apa pun.
            let virt = VirtAddr::new(0xffff_c000_0000_0000);
            let phys = frame::alloc_zeroed(0).expect("one frame");
            {
                let mut table = KERNEL_PAGE_TABLE.lock();
                let mapper = table.as_mut().expect("paging initialized");
                mapper.map(virt, phys, PageSize::Size4K, PageFlags::WRITE).expect("map");
            }

            // SAFETY: `virt` dan alamat direct map-nya menunjuk ke frame yang
            // sama, yang baru dialokasikan untuk tes ini.
            unsafe {
                virt.as_mut_ptr::<u64>().write_volatile(0xfeed_face);
                assert_eq!(phys_to_virt(phys).as_ptr::<u64>().read_volatile(), 0xfeed_face);
            }

            let old = KERNEL_PAGE_TABLE.lock().as_mut().expect("paging initialized").unmap(virt);
            paging::flush(virt);
            assert_eq!(old.map(|t| t.phys), Ok(phys));
            assert_eq!(translate(virt), None);
            // SAFETY: pemetaan sudah dihapus dan TLB dibersihkan.
            unsafe { frame::free(phys, 0) };
        }
    }
}
