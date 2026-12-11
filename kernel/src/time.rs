//! Waktu: kalibrasi, detak timer periodik, dan jam monoton.
//!
//! Frekuensi timer local APIC dan TSC berbeda di setiap mesin, jadi saat boot
//! keduanya diukur terhadap jam rujukan yang frekuensinya diketahui: HPET,
//! atau PIT jika tidak ada HPET. Setelah itu timer local APIC dijalankan
//! periodik pada [`HZ`] detak per detik.
//!
//! Jam monoton ([`uptime`]) memakai sumber terbaik yang tersedia:
//! 1. TSC, jika invariant (berdetak dengan laju tetap);
//! 2. main counter HPET 64 bit;
//! 3. hitungan detak timer, dengan resolusi 1/[`HZ`] detik.

use alloc::format;
use core::sync::atomic::{AtomicU64, Ordering};
use core::time::Duration;

use arch::x86_64::apic::LocalApic;
use arch::x86_64::{cpuid, registers};

use crate::drivers::hpet::Hpet;
use crate::drivers::pit;
use crate::irq::{self, vector};
use crate::sync::Once;

/// Detak timer per detik.
pub const HZ: u64 = 1000;
/// Lama satu putaran kalibrasi. PIT hanya bisa menunggu sampai 54 ms.
const CALIBRATION_NANOS: u64 = 10_000_000;
const CALIBRATION_ROUNDS: usize = 3;
const NANOS_PER_SECOND: u64 = 1_000_000_000;

static TICKS: AtomicU64 = AtomicU64::new(0);
static CLOCK: Once<Clock> = Once::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Tsc,
    Hpet,
    Ticks,
}

struct Clock {
    source: Source,
    hpet: Option<Hpet>,
    tsc_hz: u64,
    /// Nilai sumber jam saat `uptime` bernilai nol.
    start: u64,
}

/// Mengkalibrasi timer dan menjalankan detak periodik. Interrupt harus masih
/// mati; detak pertama datang setelah interrupt dinyalakan.
pub fn init(hpet: Option<&::acpi::Hpet>) {
    let hpet = hpet.and_then(|table| {
        Hpet::new(table)
            .inspect_err(|error| log::warn!("time: HPET unusable: {error}; using the PIT"))
            .ok()
    });
    let apic = irq::local_apic();

    // Setiap putaran menghasilkan frekuensi timer APIC dan TSC; median dari
    // beberapa putaran membuang gangguan sesaat (misalnya VM yang dijeda).
    let mut samples = [(0, 0); CALIBRATION_ROUNDS];
    for sample in &mut samples {
        apic.start_timer(None, u32::MAX, false);
        let (nanos, apic_ticks, tsc_ticks) = match &hpet {
            Some(hpet) => measure_with_hpet(hpet, apic),
            None => measure_with_pit(apic),
        };
        *sample = (
            scale(apic_ticks, NANOS_PER_SECOND, nanos),
            scale(tsc_ticks, NANOS_PER_SECOND, nanos),
        );
    }
    apic.stop_timer();

    let apic_timer_hz = median(samples.map(|(apic, _)| apic));
    let measured_tsc_hz = median(samples.map(|(_, tsc)| tsc));
    // Frekuensi dari CPUID tepat, bukan hasil ukur, jadi didahulukan.
    let tsc_hz = cpuid::tsc_frequency_hz().unwrap_or(measured_tsc_hz);
    let initial = u32::try_from(apic_timer_hz / HZ)
        .ok()
        .filter(|&count| count > 0)
        .unwrap_or_else(|| panic!("local APIC timer at {apic_timer_hz} Hz cannot tick at {HZ} Hz"));

    let source = if cpuid::has_invariant_tsc() {
        Source::Tsc
    } else if hpet.as_ref().is_some_and(Hpet::is_64bit) {
        Source::Hpet
    } else {
        Source::Ticks
    };
    let start = match source {
        Source::Tsc => registers::rdtsc(),
        Source::Hpet => hpet.as_ref().map_or(0, Hpet::counter),
        Source::Ticks => 0,
    };
    let reference = match &hpet {
        Some(hpet) => format!("HPET ({})", Mhz(hpet.frequency_hz())),
        None => format!("PIT ({})", Mhz(pit::FREQUENCY_HZ)),
    };
    CLOCK.set(Clock {
        source,
        hpet,
        tsc_hz,
        start,
    });

    irq::register(vector::TIMER, tick);
    apic.start_timer(Some(vector::TIMER), initial, true);
    log::info!(
        "time: calibrated against {reference}: APIC timer {} (bus/16), TSC {}{}; \
         ticking at {HZ} Hz, clock source {source:?}",
        Mhz(apic_timer_hz),
        Mhz(tsc_hz),
        if cpuid::has_invariant_tsc() {
            " invariant"
        } else {
            ""
        },
    );
}

/// Mengukur detak timer APIC dan TSC selama sekitar [`CALIBRATION_NANOS`]
/// menurut HPET: `(nanodetik, detak APIC, detak TSC)`.
///
/// Lama pengukuran diambil dari selisih counter HPET yang sebenarnya, bukan
/// dari target. APIC dan TSC selalu dibaca tepat setelah HPET, di awal
/// maupun di akhir, sehingga jeda membaca register (mahal di dalam VM)
/// muncul di kedua ujung dan saling meniadakan.
fn measure_with_hpet(hpet: &Hpet, apic: &LocalApic) -> (u64, u64, u64) {
    let target = hpet.nanos_to_ticks(CALIBRATION_NANOS);
    let hpet_start = hpet.counter();
    let apic_start = apic.timer_current();
    let tsc_start = registers::rdtsc();
    loop {
        let hpet_now = hpet.counter();
        let apic_now = apic.timer_current();
        let tsc_now = registers::rdtsc();
        let elapsed = hpet.elapsed(hpet_start, hpet_now);
        if elapsed >= target {
            return (
                hpet.ticks_to_nanos(elapsed),
                u64::from(apic_start - apic_now),
                tsc_now - tsc_start,
            );
        }
    }
}

/// Seperti [`measure_with_hpet`], dengan PIT. Lama penantian PIT tetap,
/// jadi dipakai apa adanya.
fn measure_with_pit(apic: &LocalApic) -> (u64, u64, u64) {
    let apic_start = apic.timer_current();
    let tsc_start = registers::rdtsc();
    pit::wait_micros(CALIBRATION_NANOS / 1000);
    let apic_end = apic.timer_current();
    let tsc_end = registers::rdtsc();
    (
        CALIBRATION_NANOS,
        u64::from(apic_start - apic_end),
        tsc_end - tsc_start,
    )
}

fn median<const N: usize>(mut values: [u64; N]) -> u64 {
    values.sort_unstable();
    values[N / 2]
}

/// `value * multiplier / divisor` tanpa overflow di tengah perhitungan.
fn scale(value: u64, multiplier: u64, divisor: u64) -> u64 {
    (u128::from(value) * u128::from(multiplier) / u128::from(divisor)) as u64
}

struct Mhz(u64);

impl core::fmt::Display for Mhz {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}.{:02} MHz", self.0 / 1_000_000, self.0 / 10_000 % 100)
    }
}

/// Handler interrupt timer.
fn tick() {
    TICKS.fetch_add(1, Ordering::Relaxed);
}

/// Jumlah detak timer sejak interrupt dinyalakan.
pub fn ticks() -> u64 {
    TICKS.load(Ordering::Relaxed)
}

/// Waktu sejak kalibrasi selesai. Tidak pernah mundur.
pub fn uptime() -> Duration {
    let Some(clock) = CLOCK.get() else {
        return Duration::ZERO;
    };
    let nanos = match (clock.source, &clock.hpet) {
        (Source::Tsc, _) => scale(
            registers::rdtsc().wrapping_sub(clock.start),
            NANOS_PER_SECOND,
            clock.tsc_hz,
        ),
        (Source::Hpet, Some(hpet)) => {
            hpet.ticks_to_nanos(hpet.elapsed(clock.start, hpet.counter()))
        }
        _ => ticks() * (NANOS_PER_SECOND / HZ),
    };
    Duration::from_nanos(nanos)
}

/// Mengubah selisih TSC menjadi nanodetik, memakai frekuensi hasil
/// kalibrasi.
#[cfg(feature = "ktest")]
pub fn tsc_to_nanos(cycles: u64) -> u64 {
    let clock = CLOCK.get().expect("time not initialized");
    scale(cycles, NANOS_PER_SECOND, clock.tsc_hz)
}

/// HPET yang dipakai sebagai jam rujukan, untuk tes yang perlu memicu
/// interrupt perangkat.
#[cfg(feature = "ktest")]
pub fn hpet() -> Option<&'static Hpet> {
    CLOCK.get()?.hpet.as_ref()
}

/// Menunggu sampai `done` benar, paling lama `ticks` detak timer. Butuh
/// interrupt menyala.
#[cfg(feature = "ktest")]
pub fn wait_until(ticks: u64, done: impl Fn() -> bool) -> bool {
    let deadline = self::ticks() + ticks;
    while !done() {
        if self::ticks() >= deadline {
            return false;
        }
        core::hint::spin_loop();
    }
    true
}

#[cfg(feature = "ktest")]
mod tests {
    use core::sync::atomic::AtomicU32;

    use arch::cpu;

    use super::*;

    fn clock() -> &'static Clock {
        CLOCK.get().expect("time initialized")
    }

    /// Menunggu sampai `n` detak timer berikutnya selesai.
    fn sleep_ticks(n: u64) {
        let target = ticks() + n;
        while ticks() < target {
            cpu::halt();
        }
    }

    fn tsc_micros(start: u64, end: u64) -> u64 {
        scale(end - start, 1_000_000, clock().tsc_hz)
    }

    static HPET_IRQS: AtomicU32 = AtomicU32::new(0);

    fn count_hpet_irq() {
        HPET_IRQS.fetch_add(1, Ordering::Relaxed);
    }

    ktest::ktest! {
        fn timer_ticks_at_the_configured_rate() {
            // Mulai tepat di batas detak.
            sleep_ticks(1);
            let tsc_start = registers::rdtsc();
            sleep_ticks(100);
            let millis = tsc_micros(tsc_start, registers::rdtsc()) / 1000;
            // Detak tidak boleh lebih cepat dari waktu nyata. Di VM yang
            // sibuk, detak boleh terlambat, jadi batas atasnya longgar.
            assert!(
                (95..=300).contains(&millis),
                "100 ticks at {HZ} Hz took {millis} ms"
            );
        }

        fn uptime_is_monotonic_and_matches_ticks() {
            let mut last = uptime();
            for _ in 0..10_000 {
                let now = uptime();
                assert!(now >= last, "uptime went backwards: {last:?} -> {now:?}");
                last = now;
            }
            let start = uptime();
            sleep_ticks(50);
            let elapsed = (uptime() - start).as_millis();
            assert!((45..=300).contains(&elapsed), "50 ticks took {elapsed} ms of uptime");
        }

        fn pit_wait_matches_the_tsc() {
            let interrupts = cpu::save_and_disable_interrupts();
            let tsc_start = registers::rdtsc();
            pit::wait_micros(10_000);
            let micros = tsc_micros(tsc_start, registers::rdtsc());
            cpu::restore_interrupts(interrupts);
            assert!((9_000..=15_000).contains(&micros), "10 ms PIT wait took {micros} us");
        }

        fn hpet_interrupt_arrives_through_the_io_apic() {
            let Some(hpet) = clock().hpet.as_ref() else {
                log::warn!("no HPET; skipping");
                return;
            };
            let vector = irq::allocate_vector();
            irq::register(vector, count_hpet_irq);
            // Mode legacy replacement menyambungkan comparator 0 ke IRQ ISA 0,
            // yang menurut MADT QEMU masuk ke GSI 2.
            irq::route_isa_irq(0, vector);
            hpet.fire_legacy_timer0(1_000_000);
            let arrived = wait_until(100, || HPET_IRQS.load(Ordering::Relaxed) > 0);
            hpet.stop_legacy_timer0();
            irq::mask_isa_irq(0);
            irq::unregister(vector);
            assert!(arrived, "HPET interrupt did not arrive through the I/O APIC");
        }
    }
}
