//! Deteksi fitur CPU lewat `cpuid`.

use core::arch::x86_64::__cpuid;

const LEAF_FEATURES: u32 = 0x1;
const LEAF_EXTENDED_FEATURES: u32 = 0x7;
const LEAF_TSC: u32 = 0x15;
const LEAF_EXTENDED_MAX: u32 = 0x8000_0000;
const LEAF_POWER: u32 = 0x8000_0007;

const FEATURES_EDX_PAT: u32 = 1 << 16;
const FEATURES_ECX_RDRAND: u32 = 1 << 30;
const FEATURES_ECX_X2APIC: u32 = 1 << 21;
const FEATURES_ECX_TSC_DEADLINE: u32 = 1 << 24;
const POWER_EDX_INVARIANT_TSC: u32 = 1 << 8;
const EXTENDED_EBX_SMEP: u32 = 1 << 7;
const EXTENDED_EBX_SMAP: u32 = 1 << 20;

fn max_leaf() -> u32 {
    __cpuid(0).eax
}

fn max_extended_leaf() -> u32 {
    __cpuid(LEAF_EXTENDED_MAX).eax
}

/// CPU punya instruksi `rdrand`.
pub fn has_rdrand() -> bool {
    __cpuid(LEAF_FEATURES).ecx & FEATURES_ECX_RDRAND != 0
}

/// Bit fitur CPUID leaf 1 di EDX, untuk `AT_HWCAP`.
pub fn hwcap() -> u32 {
    __cpuid(LEAF_FEATURES).edx
}

/// CPU punya Page Attribute Table.
pub fn has_pat() -> bool {
    __cpuid(LEAF_FEATURES).edx & FEATURES_EDX_PAT != 0
}

/// CPU mendukung mode x2APIC.
pub fn has_x2apic() -> bool {
    __cpuid(LEAF_FEATURES).ecx & FEATURES_ECX_X2APIC != 0
}

/// Timer local APIC mendukung mode TSC-deadline.
pub fn has_tsc_deadline() -> bool {
    __cpuid(LEAF_FEATURES).ecx & FEATURES_ECX_TSC_DEADLINE != 0
}

/// TSC berdetak dengan laju tetap di semua P-state dan C-state, jadi bisa
/// dipakai sebagai jam.
pub fn has_invariant_tsc() -> bool {
    max_extended_leaf() >= LEAF_POWER && __cpuid(LEAF_POWER).edx & POWER_EDX_INVARIANT_TSC != 0
}

/// Frekuensi TSC menurut CPU (leaf 0x15), jika CPU melaporkannya lengkap.
pub fn tsc_frequency_hz() -> Option<u64> {
    if max_leaf() < LEAF_TSC {
        return None;
    }
    let leaf = __cpuid(LEAF_TSC);
    let (denominator, numerator, crystal_hz) = (leaf.eax, leaf.ebx, leaf.ecx);
    if denominator == 0 || numerator == 0 || crystal_hz == 0 {
        return None;
    }
    Some(u64::from(crystal_hz) * u64::from(numerator) / u64::from(denominator))
}

fn extended_features_ebx() -> u32 {
    if max_leaf() < LEAF_EXTENDED_FEATURES {
        return 0;
    }
    core::arch::x86_64::__cpuid_count(LEAF_EXTENDED_FEATURES, 0).ebx
}

/// Supervisor Mode Execution Prevention: kernel tidak bisa menjalankan kode
/// di halaman user.
pub fn has_smep() -> bool {
    extended_features_ebx() & EXTENDED_EBX_SMEP != 0
}

/// Supervisor Mode Access Prevention: kernel tidak bisa mengakses halaman
/// user tanpa izin eksplisit.
pub fn has_smap() -> bool {
    extended_features_ebx() & EXTENDED_EBX_SMAP != 0
}
