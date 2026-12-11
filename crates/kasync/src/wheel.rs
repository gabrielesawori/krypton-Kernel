//! Timer wheel hierarkis.
//!
//! Waktu dihitung dalam detak (1 ms di kernel). Ada [`LEVELS`] level dengan
//! 64 slot; satu slot di level `l` mencakup `64^l` detak, sehingga seluruh
//! wheel menjangkau `64^6` detak (sekitar 2,2 tahun). Timer yang lebih jauh
//! dipotong ke batas itu, dan pemiliknya ([`crate::time::Sleep`]) mendaftar
//! ulang jika ternyata belum waktunya.
//!
//! Sebuah timer disimpan di level tempat bit tenggatnya pertama kali berbeda
//! dari waktu sekarang. Saat waktu maju, slot yang jatuh tempo diambil:
//! timer yang tenggatnya sudah lewat dibangunkan, sisanya turun ke level yang
//! lebih halus. Bitmap slot terisi per level membuat slot kosong dilewati
//! tanpa diperiksa satu per satu.
//!
//! Entri disimpan di slab dengan daftar kosong, jadi menyisipkan dan
//! membatalkan timer O(1) dan tidak pernah mengalokasi kecuali slab harus
//! tumbuh. Slab terdiri dari potongan [`CHUNK`] entri: ratusan ribu timer
//! tidak butuh satu alokasi raksasa (heap kernel paling banyak memberi 4 MiB
//! bersebelahan), dan entri tidak pernah disalin saat slab tumbuh.

use alloc::vec::Vec;
use core::task::Waker;

pub(crate) const LEVELS: usize = 6;
const SLOT_BITS: u32 = 6;
const SLOTS: usize = 1 << SLOT_BITS;
/// Jarak tenggat terjauh yang bisa disimpan.
pub(crate) const MAX_DELAY: u64 = (1 << (SLOT_BITS * LEVELS as u32)) - 1;
const NIL: usize = usize::MAX;
/// Jumlah entri per potongan slab.
const CHUNK: usize = 1024;

/// Pengenal timer. `generation` mencegah kunci lama (dari timer yang sudah
/// dibangunkan) mengenai entri baru di indeks yang sama.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TimerKey {
    index: usize,
    generation: u64,
}

struct Entry {
    /// Tenggat yang disimpan, sudah dipotong ke [`MAX_DELAY`].
    deadline: u64,
    waker: Option<Waker>,
    generation: u64,
    prev: usize,
    /// Tetangga di slot, atau entri kosong berikutnya jika tidak dipakai.
    next: usize,
    level: u8,
    slot: u8,
}

/// Slab entri dalam potongan berukuran tetap.
struct Entries {
    chunks: Vec<Vec<Entry>>,
    len: usize,
}

impl Entries {
    const fn new() -> Self {
        Self {
            chunks: Vec::new(),
            len: 0,
        }
    }

    fn push(&mut self, entry: Entry) -> usize {
        if self.len.is_multiple_of(CHUNK) {
            self.chunks.push(Vec::with_capacity(CHUNK));
        }
        self.chunks.last_mut().expect("chunk").push(entry);
        self.len += 1;
        self.len - 1
    }

    fn get(&self, index: usize) -> Option<&Entry> {
        self.chunks.get(index / CHUNK)?.get(index % CHUNK)
    }
}

impl core::ops::Index<usize> for Entries {
    type Output = Entry;

    fn index(&self, index: usize) -> &Entry {
        &self.chunks[index / CHUNK][index % CHUNK]
    }
}

impl core::ops::IndexMut<usize> for Entries {
    fn index_mut(&mut self, index: usize) -> &mut Entry {
        &mut self.chunks[index / CHUNK][index % CHUNK]
    }
}

pub(crate) struct TimerWheel {
    /// Waktu yang sudah diproses.
    elapsed: u64,
    entries: Entries,
    free: usize,
    heads: [[usize; SLOTS]; LEVELS],
    occupied: [u64; LEVELS],
    len: usize,
    next_generation: u64,
}

/// Slot yang jatuh tempo paling awal.
struct Expiration {
    level: usize,
    slot: usize,
    deadline: u64,
}

fn level_for(elapsed: u64, deadline: u64) -> usize {
    // Tenggat yang dipotong ke `elapsed + MAX_DELAY` bisa melewati batas blok
    // 2^36 (karena carry), sehingga bit tertinggi yang berbeda ada di luar
    // jangkauan. Entri seperti itu tetap di level teratas dan "melingkar"
    // satu putaran; lihat `next_expiration`.
    let masked = ((elapsed ^ deadline) | (SLOTS as u64 - 1)).min(MAX_DELAY - 1);
    let significant = 63 - masked.leading_zeros();
    (significant / SLOT_BITS) as usize
}

fn slot_for(deadline: u64, level: usize) -> usize {
    ((deadline >> (SLOT_BITS as usize * level)) & (SLOTS as u64 - 1)) as usize
}

impl TimerWheel {
    pub(crate) const fn new() -> Self {
        Self {
            elapsed: 0,
            entries: Entries::new(),
            free: NIL,
            heads: [[NIL; SLOTS]; LEVELS],
            occupied: [0; LEVELS],
            len: 0,
            next_generation: 0,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Menyimpan timer yang membangunkan `waker` pada `deadline`. Jika
    /// tenggatnya sudah lewat, waker dikembalikan dan pemanggil harus
    /// membangunkannya sendiri.
    pub(crate) fn insert(&mut self, deadline: u64, waker: Waker) -> Result<TimerKey, Waker> {
        if deadline <= self.elapsed {
            return Err(waker);
        }
        let deadline = deadline.min(self.elapsed + MAX_DELAY);
        let generation = self.next_generation;
        self.next_generation += 1;
        let entry = Entry {
            deadline,
            waker: Some(waker),
            generation,
            prev: NIL,
            next: NIL,
            level: 0,
            slot: 0,
        };
        let index = if self.free == NIL {
            self.entries.push(entry)
        } else {
            let index = self.free;
            self.free = self.entries[index].next;
            self.entries[index] = entry;
            index
        };
        self.link(index);
        self.len += 1;
        Ok(TimerKey { index, generation })
    }

    fn is_live(&self, key: TimerKey) -> bool {
        self.entries
            .get(key.index)
            .is_some_and(|e| e.generation == key.generation && e.waker.is_some())
    }

    /// Mengganti waker timer. `false` jika timer sudah dibangunkan atau
    /// dibatalkan.
    pub(crate) fn update_waker(&mut self, key: TimerKey, waker: &Waker) -> bool {
        if !self.is_live(key) {
            return false;
        }
        let slot = &mut self.entries[key.index].waker;
        if !slot.as_ref().is_some_and(|w| w.will_wake(waker)) {
            *slot = Some(waker.clone());
        }
        true
    }

    /// Membatalkan timer. `false` jika timer sudah dibangunkan.
    pub(crate) fn remove(&mut self, key: TimerKey) -> bool {
        if !self.is_live(key) {
            return false;
        }
        self.unlink(key.index);
        drop(self.release(key.index));
        true
    }

    /// Memajukan waktu ke `now` dan membangunkan semua timer yang tenggatnya
    /// sudah lewat lewat `fire`.
    pub(crate) fn advance(&mut self, now: u64, mut fire: impl FnMut(Waker)) {
        while let Some(expiration) = self.next_expiration() {
            if expiration.deadline > now {
                break;
            }
            self.elapsed = expiration.deadline;
            let mut index = self.heads[expiration.level][expiration.slot];
            self.heads[expiration.level][expiration.slot] = NIL;
            self.occupied[expiration.level] &= !(1 << expiration.slot);
            while index != NIL {
                let next = self.entries[index].next;
                if self.entries[index].deadline <= self.elapsed {
                    if let Some(waker) = self.release(index) {
                        fire(waker);
                    }
                } else {
                    // Turun ke level yang lebih halus, relatif ke waktu baru.
                    self.link(index);
                }
                index = next;
            }
        }
        self.elapsed = self.elapsed.max(now);
    }

    /// Waktu paling awal wheel perlu diproses lagi: batas bawah tenggat timer
    /// terdekat (awal slot-nya). Dipakai untuk menentukan berapa lama CPU
    /// boleh tidur.
    pub(crate) fn next_deadline(&self) -> Option<u64> {
        self.next_expiration().map(|e| e.deadline)
    }

    fn next_expiration(&self) -> Option<Expiration> {
        (0..LEVELS)
            .filter(|&level| self.occupied[level] != 0)
            .map(|level| {
                let shift = SLOT_BITS as usize * level;
                let slot_range = 1u64 << shift;
                let level_range = slot_range << SLOT_BITS;
                let now_slot = slot_for(self.elapsed, level);
                let rotated = self.occupied[level].rotate_right(now_slot as u32);
                let slot = (rotated.trailing_zeros() as usize + now_slot) % SLOTS;
                let level_start = self.elapsed & !(level_range - 1);
                let mut deadline = level_start + slot as u64 * slot_range;
                // Entri di level >= 1 selalu berada di slot setelah slot
                // sekarang, kecuali entri yang melingkar (lihat `level_for`):
                // slotnya milik putaran berikutnya.
                if level > 0 && slot <= now_slot {
                    deadline += level_range;
                }
                Expiration {
                    level,
                    slot,
                    deadline,
                }
            })
            .min_by_key(|e| e.deadline)
    }

    fn link(&mut self, index: usize) {
        let deadline = self.entries[index].deadline;
        let level = level_for(self.elapsed, deadline);
        let slot = slot_for(deadline, level);
        let head = self.heads[level][slot];
        let entry = &mut self.entries[index];
        entry.level = level as u8;
        entry.slot = slot as u8;
        entry.prev = NIL;
        entry.next = head;
        if head != NIL {
            self.entries[head].prev = index;
        }
        self.heads[level][slot] = index;
        self.occupied[level] |= 1 << slot;
    }

    fn unlink(&mut self, index: usize) {
        let Entry {
            prev,
            next,
            level,
            slot,
            ..
        } = self.entries[index];
        let (level, slot) = (usize::from(level), usize::from(slot));
        if prev == NIL {
            self.heads[level][slot] = next;
            if next == NIL {
                self.occupied[level] &= !(1 << slot);
            }
        } else {
            self.entries[prev].next = next;
        }
        if next != NIL {
            self.entries[next].prev = prev;
        }
    }

    /// Mengembalikan entri ke daftar kosong dan menyerahkan waker-nya.
    fn release(&mut self, index: usize) -> Option<Waker> {
        let entry = &mut self.entries[index];
        let waker = entry.waker.take();
        entry.next = self.free;
        self.free = index;
        self.len -= 1;
        waker
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::task::Wake;

    use super::*;

    /// Waker yang mencatat id-nya ke daftar saat dibangunkan.
    struct Recorder {
        id: u64,
        fired: Arc<std::sync::Mutex<Vec<u64>>>,
    }

    impl Wake for Recorder {
        fn wake(self: Arc<Self>) {
            self.fired.lock().unwrap().push(self.id);
        }
    }

    struct Harness {
        wheel: TimerWheel,
        fired: Arc<std::sync::Mutex<Vec<u64>>>,
        next_id: u64,
    }

    impl Harness {
        fn new() -> Self {
            Self {
                wheel: TimerWheel::new(),
                fired: Arc::default(),
                next_id: 0,
            }
        }

        fn insert(&mut self, deadline: u64) -> (u64, Result<TimerKey, Waker>) {
            let id = self.next_id;
            self.next_id += 1;
            let waker = Waker::from(Arc::new(Recorder {
                id,
                fired: self.fired.clone(),
            }));
            (id, self.wheel.insert(deadline, waker))
        }

        fn advance(&mut self, now: u64) -> Vec<u64> {
            self.wheel.advance(now, Waker::wake);
            let mut fired = std::mem::take(&mut *self.fired.lock().unwrap());
            fired.sort_unstable();
            fired
        }
    }

    #[test]
    fn levels_follow_the_highest_differing_bits() {
        assert_eq!(level_for(0, 1), 0);
        assert_eq!(level_for(0, 63), 0);
        assert_eq!(level_for(0, 64), 1);
        assert_eq!(level_for(70, 100), 0);
        assert_eq!(level_for(0, 4095), 1);
        assert_eq!(level_for(0, 4096), 2);
        assert_eq!(level_for(0, MAX_DELAY), LEVELS - 1);
    }

    #[test]
    fn timers_fire_at_their_deadline_not_before() {
        let mut h = Harness::new();
        let (a, _) = h.insert(5);
        let (b, _) = h.insert(100);
        let (c, _) = h.insert(5000);
        assert_eq!(h.wheel.next_deadline(), Some(5));
        assert_eq!(h.advance(4), [] as [u64; 0]);
        assert_eq!(h.advance(5), [a]);
        assert_eq!(h.advance(99), [] as [u64; 0]);
        assert_eq!(h.advance(150), [b]);
        assert_eq!(h.wheel.len(), 1);
        assert_eq!(h.advance(4999), [] as [u64; 0]);
        assert_eq!(h.advance(5000), [c]);
        assert_eq!(h.wheel.len(), 0);
        assert_eq!(h.wheel.next_deadline(), None);
    }

    #[test]
    fn past_deadlines_are_returned_and_removal_cancels() {
        let mut h = Harness::new();
        h.advance(10);
        assert!(h.insert(10).1.is_err(), "deadline already reached");
        let (_, key) = h.insert(20);
        let key = key.unwrap();
        assert!(h.wheel.remove(key));
        assert!(!h.wheel.remove(key), "second removal is a no-op");
        assert_eq!(h.advance(30), [] as [u64; 0]);

        // Indeks yang dipakai ulang tidak boleh terkena kunci lama.
        let (id, new_key) = h.insert(40);
        assert_eq!(new_key.unwrap().index, key.index);
        assert!(!h.wheel.remove(key));
        assert_eq!(h.advance(40), [id]);
    }

    #[test]
    fn far_deadlines_are_clamped_to_the_wheel_range() {
        let mut h = Harness::new();
        let (id, _) = h.insert(u64::MAX);
        assert!(h.wheel.next_deadline().unwrap() <= MAX_DELAY);
        assert_eq!(h.advance(MAX_DELAY - 1), [] as [u64; 0]);
        assert_eq!(h.advance(MAX_DELAY), [id]);

        // Tenggat terjauh yang melewati batas blok 2^36 karena carry.
        let mut h = Harness::new();
        h.advance(100);
        let (id, _) = h.insert(u64::MAX);
        assert_eq!(h.advance(100 + MAX_DELAY - 1), [] as [u64; 0]);
        assert_eq!(h.advance(100 + MAX_DELAY), [id]);
    }

    #[test]
    fn many_timers_span_several_slab_chunks() {
        let mut h = Harness::new();
        let ids: Vec<u64> = (0..3 * CHUNK as u64)
            .map(|i| h.insert(1 + i % 10).0)
            .collect();
        assert_eq!(h.wheel.len(), 3 * CHUNK);
        let mut fired = Vec::new();
        for now in 1..=10 {
            fired.extend(h.advance(now));
        }
        fired.sort_unstable();
        assert_eq!(fired, ids);
        // Entri kosong dipakai ulang; slab tidak tumbuh lagi.
        for _ in 0..3 * CHUNK {
            h.insert(20).1.expect("future deadline");
        }
        assert_eq!(h.wheel.entries.chunks.len(), 3);
    }

    /// Operasi acak dibandingkan dengan model sederhana (`BTreeMap`).
    #[test]
    fn random_operations_match_a_reference_model() {
        let mut rng = 0x853c_49e6_748f_ea9b_u64;
        let mut random = move |n: u64| {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng % n
        };
        let mut h = Harness::new();
        let mut now = 0;
        // id -> (tenggat yang sudah dipotong, kunci)
        let mut model: BTreeMap<u64, (u64, TimerKey)> = BTreeMap::new();
        let removed = AtomicU64::new(0);

        for _ in 0..20_000 {
            match random(10) {
                0..=4 => {
                    let delay = match random(4) {
                        0 => random(64),
                        1 => random(4096),
                        2 => random(1 << 20),
                        _ => random(MAX_DELAY * 2),
                    };
                    let deadline = now + delay;
                    let (id, result) = h.insert(deadline);
                    match result {
                        Ok(key) => {
                            model.insert(id, (deadline.min(now + MAX_DELAY), key));
                        }
                        Err(_) => assert!(deadline <= now),
                    }
                }
                5 => {
                    if let Some((&id, &(_, key))) =
                        model.iter().nth(random(model.len() as u64 + 1) as usize)
                    {
                        assert!(h.wheel.remove(key));
                        model.remove(&id);
                        removed.fetch_add(1, Ordering::Relaxed);
                    }
                }
                _ => {
                    now += match random(3) {
                        0 => random(8),
                        1 => random(500),
                        _ => random(100_000),
                    };
                    let fired = h.advance(now);
                    let expected: Vec<u64> = model
                        .iter()
                        .filter(|(_, (deadline, _))| *deadline <= now)
                        .map(|(&id, _)| id)
                        .collect();
                    assert_eq!(fired, expected, "at time {now}");
                    model.retain(|_, (deadline, _)| *deadline > now);
                    assert_eq!(h.wheel.len(), model.len());
                }
            }
        }
        assert!(removed.load(Ordering::Relaxed) > 0);
    }
}
