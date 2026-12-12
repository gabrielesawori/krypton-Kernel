//! User mode: masuk ke ring 3, lalu kembali ke kernel saat trap.
//!
//! [`UserContext::enter_user`] adalah fungsi biasa yang "kembali" ketika
//! program user melakukan trap (syscall, exception, atau interrupt). Inilah
//! dasar model Krypton: thread pengguna adalah future yang memanggil
//! `enter_user` dalam loop, tanpa stack kernel per thread (ROADMAP §4.1).
//!
//! Cara kerjanya:
//! 1. `arch_enter_user` menyimpan register callee-saved kernel di stack,
//!    mencatat RSP itu di data per CPU (`kernel_rsp`) dan di `TSS.rsp0`,
//!    memuat register user, lalu `sysretq` atau `iretq`.
//! 2. `syscall` dari user masuk ke `arch_syscall_entry`, yang pindah ke
//!    `kernel_rsp`, menyimpan register user ke `UserContext`, lalu kembali
//!    ke kernel lewat `arch_return_to_kernel`.
//! 3. Interrupt dan exception dari user memakai stack di `TSS.rsp0` (tepat
//!    di bawah frame yang disimpan). Stub trap biasa menyimpan register,
//!    lalu [`save_trap`] menyalinnya ke `UserContext` dan kembali ke kernel
//!    dengan cara yang sama.
//!
//! Data per CPU diakses lewat GS. Saat kernel berjalan, GS base menunjuk ke
//! [`CpuLocal`]; `swapgs` menukarnya dengan GS base milik user setiap kali
//! melintasi batas ring.
//!
//! Kernel dikompilasi soft-float dan tidak pernah menyentuh register SSE,
//! jadi state SSE user cukup disimpan dan dipulihkan di `enter_user`.

use core::arch::{asm, global_asm};
use core::cell::UnsafeCell;
use core::mem::offset_of;
use core::ptr;

use super::gdt::{
    KERNEL_CODE_SELECTOR, KERNEL_DATA_SELECTOR, Tss, USER_CODE_SELECTOR, USER_DATA_SELECTOR,
};
use super::registers::{read_msr, write_msr};
use super::trap::{PageFaultError, TrapFrame};
use crate::cpu;

/// Alamat pertama di luar ruang user (separuh bawah ruang alamat 48 bit).
pub const USER_END: u64 = 0x0000_8000_0000_0000;

const MSR_EFER: u32 = 0xc000_0080;
const MSR_STAR: u32 = 0xc000_0081;
const MSR_LSTAR: u32 = 0xc000_0082;
const MSR_FMASK: u32 = 0xc000_0084;
const MSR_FS_BASE: u32 = 0xc000_0100;
const MSR_GS_BASE: u32 = 0xc000_0101;
const MSR_KERNEL_GS_BASE: u32 = 0xc000_0102;
const EFER_SYSCALL: u64 = 1 << 0;

const RFLAGS_RESERVED: u64 = 1 << 1;
const RFLAGS_INTERRUPT: u64 = 1 << 9;
/// Flag yang boleh diatur program user: CF, PF, AF, ZF, SF, TF, DF, OF, AC,
/// dan ID. IF selalu menyala dan IOPL selalu 0.
const RFLAGS_USER: u64 = 0x0024_0dd5;
/// Flag yang dimatikan saat masuk lewat `syscall`: TF, IF, DF, IOPL, NT, AC.
const SYSCALL_MASK: u64 = 0x0004_7700;

const CR0_MONITOR_FPU: u64 = 1 << 1;
const CR0_EMULATE_FPU: u64 = 1 << 2;
const CR0_TASK_SWITCHED: u64 = 1 << 3;
const CR4_OSFXSR: u64 = 1 << 9;
const CR4_OSXMMEXCPT: u64 = 1 << 10;
const CR4_SMEP: u64 = 1 << 20;
const CR4_SMAP: u64 = 1 << 21;

/// Nilai `UserContext::trap` untuk syscall (di luar rentang vektor).
const TRAP_SYSCALL: u64 = 0x100;
const VECTOR_PAGE_FAULT: u64 = 14;
const VECTOR_GENERAL_PROTECTION: u8 = 13;
/// Vektor pertama yang berupa interrupt, bukan exception.
const FIRST_INTERRUPT: u64 = 32;

/// Data per CPU yang dibaca kode masuk/keluar user lewat GS.
#[repr(C)]
pub struct CpuLocal {
    /// Pointer ke struct ini sendiri, supaya Rust bisa membacanya dari `gs:0`.
    this: *mut CpuLocal,
    /// RSP user, disimpan sementara saat masuk lewat `syscall`.
    scratch: u64,
    /// RSP kernel saat `enter_user` dipanggil; tempat kembali.
    kernel_rsp: u64,
    user_context: *mut UserContext,
    tss: *mut Tss,
}

pub(crate) struct CpuLocalCell(UnsafeCell<CpuLocal>);

// SAFETY: setiap `CpuLocal` hanya dipakai oleh CPU pemiliknya.
unsafe impl Sync for CpuLocalCell {}

impl CpuLocalCell {
    pub(crate) const fn new() -> Self {
        Self(UnsafeCell::new(CpuLocal {
            this: ptr::null_mut(),
            scratch: 0,
            kernel_rsp: 0,
            user_context: ptr::null_mut(),
            tss: ptr::null_mut(),
        }))
    }
}

/// Data per CPU milik bootstrap processor.
pub(crate) static BSP_LOCAL: CpuLocalCell = CpuLocalCell::new();

fn current_local() -> *mut CpuLocal {
    let local: *mut CpuLocal;
    // SAFETY: GS base kernel selalu menunjuk `CpuLocal` yang valid setelah
    // `init_cpu`, dan field pertamanya menunjuk ke dirinya sendiri.
    unsafe { asm!("mov {}, gs:[0]", out(reg) local, options(nostack, readonly, preserves_flags)) };
    local
}

/// Menyiapkan CPU ini untuk user mode: data per CPU di GS, MSR `syscall`,
/// SSE untuk program user, dan proteksi SMEP/SMAP jika ada.
///
/// # Safety
///
/// Dipanggil sekali per CPU, setelah GDT dan TSS milik CPU itu dimuat,
/// dengan interrupt mati. `tss` adalah TSS yang sedang dimuat CPU ini.
pub(crate) unsafe fn init_cpu(local: &'static CpuLocalCell, tss: *mut Tss) {
    let local = local.0.get();
    // SAFETY: dijamin pemanggil; belum ada yang memakai `local`.
    unsafe {
        (*local).this = local;
        (*local).tss = tss;
        write_msr(MSR_GS_BASE, local as u64);
        write_msr(MSR_KERNEL_GS_BASE, 0);

        // `sysret` memuat CS = STAR[63:48] + 16 dan SS = STAR[63:48] + 8,
        // jadi basisnya selektor tepat di bawah data user (lihat `gdt`).
        let sysret_base = u64::from(USER_DATA_SELECTOR) - 8;
        write_msr(
            MSR_STAR,
            (sysret_base << 48) | (u64::from(KERNEL_CODE_SELECTOR) << 32),
        );
        write_msr(MSR_LSTAR, arch_syscall_entry as *const () as u64);
        write_msr(MSR_FMASK, SYSCALL_MASK);
        write_msr(MSR_EFER, read_msr(MSR_EFER) | EFER_SYSCALL);

        let mut cr0: u64;
        asm!("mov {}, cr0", out(reg) cr0, options(nomem, nostack, preserves_flags));
        cr0 = (cr0 | CR0_MONITOR_FPU) & !(CR0_EMULATE_FPU | CR0_TASK_SWITCHED);
        asm!("mov cr0, {}", in(reg) cr0, options(nostack, preserves_flags));

        let mut cr4 = super::registers::cr4() | CR4_OSFXSR | CR4_OSXMMEXCPT;
        if super::cpuid::has_smep() {
            cr4 |= CR4_SMEP;
        }
        if super::cpuid::has_smap() {
            cr4 |= CR4_SMAP;
        }
        asm!("mov cr4, {}", in(reg) cr4, options(nostack, preserves_flags));
    }
}

/// Proteksi yang aktif di CPU ini: `(SMEP, SMAP)`.
pub fn protections() -> (bool, bool) {
    let cr4 = super::registers::cr4();
    (cr4 & CR4_SMEP != 0, cr4 & CR4_SMAP != 0)
}

/// State FPU/SSE format FXSAVE.
#[repr(C, align(16))]
#[derive(Clone)]
pub struct FpuState([u8; 512]);

impl FpuState {
    /// State awal seperti setelah `fninit`: semua exception float di-mask.
    pub const fn initial() -> Self {
        let mut bytes = [0; 512];
        // FCW = 0x037f.
        bytes[0] = 0x7f;
        bytes[1] = 0x03;
        // MXCSR = 0x1f80.
        bytes[24] = 0x80;
        bytes[25] = 0x1f;
        Self(bytes)
    }
}

/// Alasan program user kembali ke kernel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trap {
    /// Instruksi `syscall`. Nomor dan argumen ada di register context.
    Syscall,
    /// Interrupt perangkat atau timer. Handler kernel sudah berjalan.
    Interrupt(u8),
    PageFault {
        address: u64,
        error: PageFaultError,
    },
    /// Exception lain (misalnya #UD, #GP, #DE).
    Exception {
        vector: u8,
        error_code: u64,
    },
}

/// Register dan state sebuah thread user.
#[repr(C)]
#[derive(Clone)]
pub struct UserContext {
    pub rax: u64,
    pub rbx: u64,
    pub rcx: u64,
    pub rdx: u64,
    pub rsi: u64,
    pub rdi: u64,
    pub rbp: u64,
    pub r8: u64,
    pub r9: u64,
    pub r10: u64,
    pub r11: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    pub rsp: u64,
    pub rip: u64,
    pub rflags: u64,
    pub fs_base: u64,
    pub gs_base: u64,
    /// Bukan nol jika state datang dari `syscall`, sehingga boleh kembali
    /// lewat `sysret` (yang menimpa RCX dan R11).
    sysret: u64,
    trap: u64,
    error_code: u64,
    fault_address: u64,
    fpu: FpuState,
}

impl UserContext {
    /// Thread baru yang mulai di `entry` dengan stack `stack_top`.
    pub fn new(entry: u64, stack_top: u64) -> Self {
        Self {
            rax: 0,
            rbx: 0,
            rcx: 0,
            rdx: 0,
            rsi: 0,
            rdi: 0,
            rbp: 0,
            r8: 0,
            r9: 0,
            r10: 0,
            r11: 0,
            r12: 0,
            r13: 0,
            r14: 0,
            r15: 0,
            rsp: stack_top,
            rip: entry,
            rflags: RFLAGS_INTERRUPT | RFLAGS_RESERVED,
            fs_base: 0,
            gs_base: 0,
            sysret: 0,
            trap: 0,
            error_code: 0,
            fault_address: 0,
            fpu: FpuState::initial(),
        }
    }

    /// Nomor syscall dan enam argumennya, menurut ABI Linux x86_64.
    pub fn syscall_args(&self) -> (u64, [u64; 6]) {
        (
            self.rax,
            [self.rdi, self.rsi, self.rdx, self.r10, self.r8, self.r9],
        )
    }

    pub fn set_syscall_result(&mut self, value: u64) {
        self.rax = value;
    }

    /// Menjalankan thread di user mode sampai ia melakukan trap.
    ///
    /// Page table proses harus sudah aktif. Interrupt dimatikan selama
    /// peralihan dan dipulihkan sebelum fungsi ini kembali.
    pub fn enter_user(&mut self) -> Trap {
        // `sysret`/`iretq` ke alamat di luar ruang user memicu #GP di ring 0,
        // jadi kasus itu diperlakukan sebagai #GP milik program.
        if self.rip >= USER_END || self.rsp >= USER_END {
            return Trap::Exception {
                vector: VECTOR_GENERAL_PROTECTION,
                error_code: 0,
            };
        }
        self.rflags = (self.rflags & RFLAGS_USER) | RFLAGS_INTERRUPT | RFLAGS_RESERVED;
        if self.fs_base >= USER_END {
            self.fs_base = 0;
        }
        if self.gs_base >= USER_END {
            self.gs_base = 0;
        }

        let interrupts = cpu::save_and_disable_interrupts();
        // SAFETY: interrupt mati sampai CPU masuk ring 3; nilai MSR sudah
        // divalidasi kanonik; `fpu` rata 16 byte. `arch_enter_user` kembali ke
        // sini dengan register callee-saved utuh saat program melakukan trap.
        unsafe {
            write_msr(MSR_FS_BASE, self.fs_base);
            write_msr(MSR_KERNEL_GS_BASE, self.gs_base);
            asm!("fxrstor64 [{}]", in(reg) &raw const self.fpu, options(nostack, preserves_flags));
            arch_enter_user(self);
            asm!("fxsave64 [{}]", in(reg) &raw mut self.fpu, options(nostack, preserves_flags));
        }
        let trap = self.decode_trap();
        cpu::restore_interrupts(interrupts);
        trap
    }

    fn decode_trap(&self) -> Trap {
        match self.trap {
            TRAP_SYSCALL => Trap::Syscall,
            VECTOR_PAGE_FAULT => Trap::PageFault {
                address: self.fault_address,
                error: PageFaultError::new(self.error_code),
            },
            vector if vector >= FIRST_INTERRUPT => Trap::Interrupt(vector as u8),
            vector => Trap::Exception {
                vector: vector as u8,
                error_code: self.error_code,
            },
        }
    }
}

/// Menyalin state user dari frame trap ke `UserContext` yang sedang
/// berjalan di CPU ini.
///
/// # Safety
///
/// `frame` berasal dari trap di ring 3, yang terjadi selama `enter_user`.
pub(crate) unsafe fn save_trap(frame: &TrapFrame) {
    // SAFETY: selama program user berjalan, `user_context` menunjuk context
    // yang sedang dipakai `enter_user`, dan tidak ada akses lain kepadanya.
    let ctx = unsafe { &mut *(*current_local()).user_context };
    ctx.rax = frame.rax;
    ctx.rbx = frame.rbx;
    ctx.rcx = frame.rcx;
    ctx.rdx = frame.rdx;
    ctx.rsi = frame.rsi;
    ctx.rdi = frame.rdi;
    ctx.rbp = frame.rbp;
    ctx.r8 = frame.r8;
    ctx.r9 = frame.r9;
    ctx.r10 = frame.r10;
    ctx.r11 = frame.r11;
    ctx.r12 = frame.r12;
    ctx.r13 = frame.r13;
    ctx.r14 = frame.r14;
    ctx.r15 = frame.r15;
    ctx.rsp = frame.rsp;
    ctx.rip = frame.rip;
    ctx.rflags = frame.rflags;
    // RCX dan R11 user masih hidup, jadi harus kembali lewat `iretq`.
    ctx.sysret = 0;
    ctx.trap = frame.vector;
    ctx.error_code = frame.error_code;
    if frame.vector == VECTOR_PAGE_FAULT {
        ctx.fault_address = super::registers::cr2();
    }
}

unsafe extern "C" {
    fn arch_enter_user(ctx: *mut UserContext);
    fn arch_syscall_entry();
    /// Kembali ke `enter_user` yang sedang menunggu di CPU ini.
    pub(crate) fn arch_return_to_kernel() -> !;
}

global_asm!(
    r#"
    .pushsection .text.arch_user, "ax"

    .global arch_enter_user
    arch_enter_user:
        push rbp
        push rbx
        push r12
        push r13
        push r14
        push r15
        mov gs:[{kernel_rsp}], rsp
        mov gs:[{user_context}], rdi
        mov rax, gs:[{tss}]
        mov [rax + {tss_rsp0}], rsp
        cmp qword ptr [rdi + {sysret}], 0
        je 2f

        // Kembali lewat sysret: RIP dari RCX, RFLAGS dari R11.
        mov rcx, [rdi + {rip}]
        mov r11, [rdi + {rflags}]
        mov rax, [rdi + {rax}]
        mov rbx, [rdi + {rbx}]
        mov rdx, [rdi + {rdx}]
        mov rsi, [rdi + {rsi}]
        mov rbp, [rdi + {rbp}]
        mov r8, [rdi + {r8}]
        mov r9, [rdi + {r9}]
        mov r10, [rdi + {r10}]
        mov r12, [rdi + {r12}]
        mov r13, [rdi + {r13}]
        mov r14, [rdi + {r14}]
        mov r15, [rdi + {r15}]
        mov rsp, [rdi + {rsp}]
        mov rdi, [rdi + {rdi}]
        swapgs
        sysretq

    2:
        // Kembali lewat iretq: semua register user dipulihkan.
        push {user_ss}
        push qword ptr [rdi + {rsp}]
        push qword ptr [rdi + {rflags}]
        push {user_cs}
        push qword ptr [rdi + {rip}]
        mov rax, [rdi + {rax}]
        mov rbx, [rdi + {rbx}]
        mov rcx, [rdi + {rcx}]
        mov rdx, [rdi + {rdx}]
        mov rsi, [rdi + {rsi}]
        mov rbp, [rdi + {rbp}]
        mov r8, [rdi + {r8}]
        mov r9, [rdi + {r9}]
        mov r10, [rdi + {r10}]
        mov r11, [rdi + {r11}]
        mov r12, [rdi + {r12}]
        mov r13, [rdi + {r13}]
        mov r14, [rdi + {r14}]
        mov r15, [rdi + {r15}]
        mov rdi, [rdi + {rdi}]
        swapgs
        iretq

    .global arch_syscall_entry
    arch_syscall_entry:
        swapgs
        mov gs:[{scratch}], rsp
        mov rsp, gs:[{kernel_rsp}]
        push rdi
        mov rdi, gs:[{user_context}]
        mov [rdi + {rax}], rax
        mov [rdi + {rbx}], rbx
        mov [rdi + {rcx}], rcx
        mov [rdi + {rdx}], rdx
        mov [rdi + {rsi}], rsi
        mov [rdi + {rbp}], rbp
        mov [rdi + {r8}], r8
        mov [rdi + {r9}], r9
        mov [rdi + {r10}], r10
        mov [rdi + {r11}], r11
        mov [rdi + {r12}], r12
        mov [rdi + {r13}], r13
        mov [rdi + {r14}], r14
        mov [rdi + {r15}], r15
        pop rax
        mov [rdi + {rdi}], rax
        mov [rdi + {rip}], rcx
        mov [rdi + {rflags}], r11
        mov rax, gs:[{scratch}]
        mov [rdi + {rsp}], rax
        mov qword ptr [rdi + {trap}], {trap_syscall}
        mov qword ptr [rdi + {sysret}], 1

    .global arch_return_to_kernel
    arch_return_to_kernel:
        mov rsp, gs:[{kernel_rsp}]
        // `iretq` ke ring 3 mengosongkan DS/ES (segmen ring 0 tidak boleh
        // dipakai user), dan interrupt dari ring 3 memuat SS kosong. Muat
        // ulang semuanya: SS kosong membuat `sysret` berikutnya meninggalkan
        // atribut SS yang tidak sah di CPU AMD.
        mov eax, {kernel_ds}
        mov ds, eax
        mov es, eax
        mov ss, eax
        pop r15
        pop r14
        pop r13
        pop r12
        pop rbx
        pop rbp
        ret

    .popsection
    "#,
    kernel_rsp = const offset_of!(CpuLocal, kernel_rsp),
    user_context = const offset_of!(CpuLocal, user_context),
    tss = const offset_of!(CpuLocal, tss),
    scratch = const offset_of!(CpuLocal, scratch),
    tss_rsp0 = const offset_of!(Tss, privilege_stacks),
    user_ss = const USER_DATA_SELECTOR,
    kernel_ds = const KERNEL_DATA_SELECTOR,
    user_cs = const USER_CODE_SELECTOR,
    trap_syscall = const TRAP_SYSCALL,
    rax = const offset_of!(UserContext, rax),
    rbx = const offset_of!(UserContext, rbx),
    rcx = const offset_of!(UserContext, rcx),
    rdx = const offset_of!(UserContext, rdx),
    rsi = const offset_of!(UserContext, rsi),
    rdi = const offset_of!(UserContext, rdi),
    rbp = const offset_of!(UserContext, rbp),
    r8 = const offset_of!(UserContext, r8),
    r9 = const offset_of!(UserContext, r9),
    r10 = const offset_of!(UserContext, r10),
    r11 = const offset_of!(UserContext, r11),
    r12 = const offset_of!(UserContext, r12),
    r13 = const offset_of!(UserContext, r13),
    r14 = const offset_of!(UserContext, r14),
    r15 = const offset_of!(UserContext, r15),
    rsp = const offset_of!(UserContext, rsp),
    rip = const offset_of!(UserContext, rip),
    rflags = const offset_of!(UserContext, rflags),
    sysret = const offset_of!(UserContext, sysret),
    trap = const offset_of!(UserContext, trap),
);
