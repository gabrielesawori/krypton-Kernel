# User mode di Krypton

Dokumen ini menjelaskan bagaimana kernel menjalankan program di ring 3 dan
kembali saat program melakukan trap. Konteksnya ada di
[model async](async-model.md): thread pengguna adalah future, dan kernel
tidak punya stack per thread.

## `enter_user`: fungsi yang kembali saat trap

Inti mekanismenya satu fungsi di `crates/arch` (`x86_64/user.rs`):

```rust
let trap = ctx.enter_user();   // jalan di ring 3 sampai ada trap
match trap {
    Trap::Syscall => { /* nomor dan argumen ada di ctx */ }
    Trap::PageFault { address, error } => { /* ... */ }
    Trap::Interrupt(vector) => { /* handler interrupt sudah berjalan */ }
    Trap::Exception { vector, .. } => { /* #GP, #UD, ... */ }
}
```

Dari sisi Rust, `enter_user` hanyalah pemanggilan fungsi yang lama. Di
baliknya:

1. `arch_enter_user` menyimpan register callee-saved kernel di stack, lalu
   mencatat RSP itu di data per CPU (`kernel_rsp`) dan di `TSS.rsp0`.
   Setelah itu register user dimuat dan CPU masuk ring 3 dengan `sysretq`
   atau `iretq`.
2. **Syscall** masuk ke `arch_syscall_entry`. Stub itu pindah ke
   `kernel_rsp`, menyimpan register user ke `UserContext`, lalu kembali ke
   kernel lewat `arch_return_to_kernel`.
3. **Interrupt dan exception** dari ring 3 memakai stack di `TSS.rsp0`, tepat
   di bawah frame yang disimpan. Stub trap biasa menyimpan register,
   `save_trap` menyalinnya ke `UserContext`, handler kernel dijalankan
   (hanya untuk interrupt), lalu kembali ke kernel dengan cara yang sama.
4. `arch_return_to_kernel` memulihkan register callee-saved, sehingga
   `enter_user` "kembali" dengan `Trap` yang sesuai.

Karena itu satu stack kernel per CPU cukup. Selama program user berjalan,
kernel tidak punya state di stack selain frame `enter_user` itu.

### `sysret` atau `iretq`

`sysret` lebih cepat, tetapi menimpa RCX dan R11. Ia hanya dipakai jika state
user datang dari `syscall` (register itu memang sudah dikorbankan ABI
syscall). State dari interrupt atau exception selalu kembali lewat `iretq`.
RIP atau RSP di luar ruang user tidak pernah dimuat: `sysret`/`iretq` ke
alamat seperti itu memicu #GP di ring 0, jadi `enter_user` langsung
melaporkannya sebagai #GP milik program.

### GS dan data per CPU

Saat kernel berjalan, GS base menunjuk ke `CpuLocal`. Setiap peralihan ring
diapit `swapgs`, sehingga program user melihat GS base miliknya sendiri. Stub
trap memeriksa RPL di CS yang disimpan CPU untuk tahu apakah perlu `swapgs`.

### Register segmen

`iretq` ke ring 3 mengosongkan DS/ES, dan interrupt dari ring 3 memuat SS
kosong. `arch_return_to_kernel` memuat ulang DS, ES, dan SS dengan segmen data
kernel. Tanpa itu, `sysret` berikutnya di CPU AMD meninggalkan atribut SS yang
tidak sah.

### SSE

Program user memakai SSE (musl memakainya untuk `memcpy` dan floating
point). Kernel dikompilasi soft-float dan tidak pernah menyentuh register
SSE, jadi `enter_user` cukup menjalankan `fxrstor64` sebelum masuk dan
`fxsave64` setelah kembali. Tes `fpu` menjalankan dua proses yang mengisi
`xmm0` dengan pola berbeda lalu terus mengalah, untuk membuktikan state SSE
tidak bocor antar proses.

## Thread user sebagai task

Setiap thread user adalah task kasync (`process::run_user_thread`):

```rust
loop {
    space.activate();
    match ctx.enter_user() {
        Trap::Syscall => syscall::dispatch(&process, &mut space, &mut ctx).await,
        Trap::Interrupt(_) => resched = true,
        Trap::PageFault { .. } | Trap::Exception { .. } => break, // dibunuh
    }
    if resched || time::ticks() != slice_start {
        yield_now().await;   // need_resched
    }
}
```

Syscall yang perlu menunggu cukup `.await`, dan task lain berjalan selama
itu. Preemption datang dari interrupt timer. Interrupt saat program berjalan
mengembalikan `Trap::Interrupt`. Detak timer yang datang saat kernel sedang
menangani syscall terlihat lewat `time::ticks()`. Keduanya membuat thread
mengalah paling lambat setiap milidetik.

## Address space

Setiap proses punya PML4 sendiri. Separuh bawah (0 sampai
`0x0000_7fff_ffff_ffff`) milik proses. Separuh atas berbagi tabel dengan page
table kernel: semua entri PML4 kernel dialokasikan saat boot, jadi pemetaan
kernel yang dibuat kemudian otomatis terlihat di semua proses.

Kernel **tidak pernah** mengakses memori user lewat alamat virtual user.
`copy_from_user` dan `copy_to_user` menerjemahkan alamat lewat page table
proses itu, lalu menyalin lewat direct map. Akibatnya:

- akses tetap benar walaupun CR3 sedang memuat address space proses lain
  (task proses lain bisa berjalan di antara dua `.await`);
- pointer yang tidak sah menghasilkan `EFAULT`, bukan page fault di kernel;
- SMEP dan SMAP bisa dinyalakan tanpa biaya.

Saat proses selesai, `AddressSpace` membebaskan semua halaman dan page table
separuh bawah. Tes `hello` memeriksa tidak ada frame yang bocor.

## Syscall

ABI syscall Linux x86_64: nomor di RAX, argumen di RDI, RSI, RDX, R10, R8,
R9, hasil di RAX (-1 sampai -4095 berarti `-errno`). Yang sudah ada:
`write` (stdout/stderr ke log kernel), `getpid`, `sched_yield`, `exit`, dan
`exit_group`. Syscall lain mengembalikan `ENOSYS`.

## Program dan initramfs

Program user ada di workspace terpisah `userland/`, dibangun untuk ring 3
(code model `small`, dimuat di 0x400000). `cargo xtask` membangunnya,
mengemasnya menjadi initramfs cpio newc (crate `cpio`), lalu memasang arsip
itu sebagai modul Limine. Kernel memuat ELF statis dari initramfs dengan
crate `elf`, memetakan segmennya dengan izin dari program header, dan
menyiapkan stack awal menurut ABI System V.

## Belum ada

- auxv lengkap, `brk`, `mmap`, `arch_prctl`, dan syscall lain yang dibutuhkan
  musl (putaran berikutnya di v0.3);
- `fork` dengan copy-on-write, `execve`, dan `wait4`;
- page fault user yang ditangani secara async (stack tumbuh, demand paging);
- sinyal.
