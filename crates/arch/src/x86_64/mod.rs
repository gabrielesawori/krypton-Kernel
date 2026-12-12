//! Dukungan x86_64.

pub mod apic;
pub mod cpu;
pub mod cpuid;
pub mod gdt;
pub mod idt;
pub mod ioapic;
pub mod paging;
pub mod pic;
pub mod port;
pub mod registers;
pub mod trap;
#[cfg(target_os = "none")]
pub mod user;

#[cfg(target_os = "none")]
mod entry;

/// Operand untuk `lgdt` dan `lidt`.
#[cfg(target_os = "none")]
#[repr(C, packed(2))]
struct DescriptorTablePointer {
    limit: u16,
    base: u64,
}

#[cfg(target_os = "none")]
impl DescriptorTablePointer {
    fn new<T>(table: &'static T) -> Self {
        Self {
            limit: (size_of::<T>() - 1) as u16,
            base: table as *const T as u64,
        }
    }
}

/// Guard page di bawah stack IST milik BSP, beserta nama stack-nya. Page
/// table kernel tidak boleh memetakan halaman-halaman ini.
#[cfg(target_os = "none")]
pub fn stack_guard_pages() -> [(&'static str, mm::VirtAddr); 3] {
    gdt::BSP_TABLES.guard_pages()
}

/// Menyiapkan bootstrap processor: GDT, TSS, IDT, data per CPU, dan MSR
/// untuk user mode (`syscall`, SSE, SMEP/SMAP).
///
/// Setelah ini exception ditangani oleh handler kernel. Interrupt eksternal
/// masih mati.
///
/// # Safety
///
/// Dipanggil tepat sekali, di BSP, dengan interrupt mati, sebelum CPU lain
/// dinyalakan.
#[cfg(target_os = "none")]
pub unsafe fn init_bsp() {
    // SAFETY: dijamin oleh pemanggil.
    unsafe {
        gdt::BSP_TABLES.load();
        idt::init();
        idt::load();
        user::init_cpu(&user::BSP_LOCAL, gdt::BSP_TABLES.tss_ptr());
    }
}
