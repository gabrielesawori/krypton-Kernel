//! Slab berpotongan: penyimpanan dengan indeks stabil dan daftar kosong.
//!
//! Dipakai timer wheel dan antrean tunggu. Slot yang dilepas dipakai ulang,
//! jadi memasukkan dan mengeluarkan O(1) dan tidak mengalokasi kecuali slab
//! harus tumbuh. Slab terdiri dari potongan [`CHUNK`] slot: ratusan ribu
//! entri tidak butuh satu alokasi raksasa (heap kernel paling banyak memberi
//! 4 MiB bersebelahan).
//!
//! Potongan pertama tumbuh bertahap seperti `Vec` biasa, karena kebanyakan
//! slab kecil: setiap proses punya beberapa antrean tunggu yang jarang berisi
//! lebih dari satu-dua penunggu, dan potongan penuh (puluhan KiB) untuk
//! masing-masing akan memboroskan memori. Potongan berikutnya dialokasikan
//! penuh sekaligus, jadi entri di luar potongan pertama tidak pernah disalin
//! saat slab tumbuh.
//!
//! Slab tidak mencatat generasi. Pemakai yang menyimpan indeks lebih lama
//! dari entrinya menyimpan generasi sendiri di dalam entri.

use alloc::vec::Vec;
use core::ops::{Index, IndexMut};

/// Jumlah slot per potongan.
pub(crate) const CHUNK: usize = 1024;
const NIL: usize = usize::MAX;

enum Slot<T> {
    Occupied(T),
    Vacant { next: usize },
}

pub(crate) struct Slab<T> {
    chunks: Vec<Vec<Slot<T>>>,
    /// Jumlah slot yang pernah dibuat.
    slots: usize,
    /// Slot kosong pertama.
    free: usize,
    len: usize,
}

impl<T> Slab<T> {
    pub(crate) const fn new() -> Self {
        Self {
            chunks: Vec::new(),
            slots: 0,
            free: NIL,
            len: 0,
        }
    }

    /// Jumlah entri yang tersimpan.
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    fn slot_mut(&mut self, index: usize) -> Option<&mut Slot<T>> {
        self.chunks.get_mut(index / CHUNK)?.get_mut(index % CHUNK)
    }

    pub(crate) fn insert(&mut self, value: T) -> usize {
        self.len += 1;
        if self.free != NIL {
            let index = self.free;
            let slot = self.slot_mut(index).expect("free slot exists");
            match core::mem::replace(slot, Slot::Occupied(value)) {
                Slot::Vacant { next } => self.free = next,
                Slot::Occupied(_) => unreachable!("occupied slot on the free list"),
            }
            return index;
        }
        if self.slots.is_multiple_of(CHUNK) {
            self.chunks.push(if self.chunks.is_empty() {
                // Kapasitas berlipat dua sampai tepat `CHUNK`.
                Vec::new()
            } else {
                Vec::with_capacity(CHUNK)
            });
        }
        self.chunks
            .last_mut()
            .expect("chunk")
            .push(Slot::Occupied(value));
        self.slots += 1;
        self.slots - 1
    }

    /// Mengeluarkan entri di `index`; `None` jika slot itu kosong.
    pub(crate) fn remove(&mut self, index: usize) -> Option<T> {
        let free = self.free;
        let slot = self.slot_mut(index)?;
        if matches!(slot, Slot::Vacant { .. }) {
            return None;
        }
        let Slot::Occupied(value) = core::mem::replace(slot, Slot::Vacant { next: free }) else {
            unreachable!()
        };
        self.free = index;
        self.len -= 1;
        Some(value)
    }

    pub(crate) fn get(&self, index: usize) -> Option<&T> {
        match self.chunks.get(index / CHUNK)?.get(index % CHUNK)? {
            Slot::Occupied(value) => Some(value),
            Slot::Vacant { .. } => None,
        }
    }

    pub(crate) fn get_mut(&mut self, index: usize) -> Option<&mut T> {
        match self.slot_mut(index)? {
            Slot::Occupied(value) => Some(value),
            Slot::Vacant { .. } => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn chunk_count(&self) -> usize {
        self.chunks.len()
    }

    #[cfg(test)]
    fn chunk_capacities(&self) -> Vec<usize> {
        self.chunks.iter().map(Vec::capacity).collect()
    }
}

impl<T> Index<usize> for Slab<T> {
    type Output = T;

    fn index(&self, index: usize) -> &T {
        self.get(index).expect("vacant slab slot")
    }
}

impl<T> IndexMut<usize> for Slab<T> {
    fn index_mut(&mut self, index: usize) -> &mut T {
        self.get_mut(index).expect("vacant slab slot")
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use super::*;

    #[test]
    fn slots_are_reused() {
        let mut slab = Slab::new();
        let a = slab.insert("a");
        let b = slab.insert("b");
        assert_eq!((slab.len(), slab[a], slab[b]), (2, "a", "b"));
        assert_eq!(slab.remove(a), Some("a"));
        assert_eq!(slab.remove(a), None, "double remove");
        assert_eq!(slab.get(a), None);
        assert_eq!(slab.insert("c"), a, "freed slot reused");
        assert_eq!(slab.len(), 2);
    }

    #[test]
    fn small_slabs_stay_small_and_later_chunks_never_move() {
        let mut slab = Slab::new();
        for _ in 0..3 {
            slab.insert(0u64);
        }
        let small = slab.chunk_capacities();
        assert!(small[0] < 16, "three entries reserved {small:?} slots");

        // Potongan pertama tumbuh tepat sampai `CHUNK`.
        for _ in 3..CHUNK + 1 {
            slab.insert(1);
        }
        assert_eq!(slab.chunk_capacities(), [CHUNK, CHUNK]);

        let later = &raw const slab[CHUNK];
        for _ in 0..2 * CHUNK {
            slab.insert(2);
        }
        assert_eq!(slab.chunk_count(), 4);
        assert!(
            core::ptr::eq(later, &slab[CHUNK]),
            "later chunks are never moved"
        );
        assert_eq!(slab[CHUNK], 1);
        assert_eq!(slab.len(), 3 * CHUNK + 1);
    }
}
