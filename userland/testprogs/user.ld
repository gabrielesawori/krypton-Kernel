/* Tata letak program user: kode di 0x400000, lalu data baca-saja, lalu
   data yang bisa ditulis. Setiap segmen di halaman sendiri dengan izin
   yang tepat. */
ENTRY(_start)

PHDRS
{
    text   PT_LOAD FLAGS(5);  /* r-x */
    rodata PT_LOAD FLAGS(4);  /* r-- */
    data   PT_LOAD FLAGS(6);  /* rw- */
}

SECTIONS
{
    . = 0x400000;
    .text : ALIGN(4K) { *(.text .text.*) } :text

    . = ALIGN(4K);
    .rodata : { *(.rodata .rodata.*) } :rodata

    . = ALIGN(4K);
    .data : { *(.data .data.*) } :data
    .bss : { *(.bss .bss.* COMMON) } :data

    /DISCARD/ : { *(.eh_frame*) *(.note*) *(.comment) }
}
