//! Antrean tunggu FIFO untuk primitif sinkronisasi.
//!
//! Setiap penunggu punya entri di [`Slab`] berisi waker dan data milik
//! primitifnya. Entri tetap ada setelah penunggu diberitahu (dikeluarkan dari
//! antrean) sampai future pemiliknya mengambilnya, sehingga future yang
//! dibatalkan tahu apakah ia sudah diberi giliran dan bisa meneruskannya.
//!
//! Antrean ini dipakai di bawah spinlock primitifnya. Waker dibangunkan
//! selagi lock dipegang: `wake` kasync hanya memasukkan task ke inbox, tanpa
//! lock lain.

use core::task::Waker;

use crate::slab::Slab;

const NIL: usize = usize::MAX;

/// Pengenal penunggu, dengan generasi supaya kunci lama tidak mengenai entri
/// baru di slot yang sama.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct WaitKey {
    index: usize,
    generation: u64,
}

pub(crate) struct Waiter<D> {
    waker: Waker,
    pub(crate) data: D,
    /// Sudah dikeluarkan dari antrean oleh pemberitahu.
    pub(crate) notified: bool,
    generation: u64,
    prev: usize,
    next: usize,
}

pub(crate) struct WaitList<D> {
    waiters: Slab<Waiter<D>>,
    head: usize,
    tail: usize,
    next_generation: u64,
}

impl<D> WaitList<D> {
    pub(crate) const fn new() -> Self {
        Self {
            waiters: Slab::new(),
            head: NIL,
            tail: NIL,
            next_generation: 0,
        }
    }

    /// Tidak ada penunggu yang masih antre.
    pub(crate) fn is_empty(&self) -> bool {
        self.head == NIL
    }

    pub(crate) fn push_back(&mut self, waker: &Waker, data: D) -> WaitKey {
        let generation = self.next_generation;
        self.next_generation += 1;
        let index = self.waiters.insert(Waiter {
            waker: waker.clone(),
            data,
            notified: false,
            generation,
            prev: self.tail,
            next: NIL,
        });
        match self.tail {
            NIL => self.head = index,
            tail => self.waiters[tail].next = index,
        }
        self.tail = index;
        WaitKey { index, generation }
    }

    pub(crate) fn get(&self, key: WaitKey) -> Option<&Waiter<D>> {
        self.waiters
            .get(key.index)
            .filter(|w| w.generation == key.generation)
    }

    pub(crate) fn update_waker(&mut self, key: WaitKey, waker: &Waker) {
        if let Some(waiter) = self
            .waiters
            .get_mut(key.index)
            .filter(|w| w.generation == key.generation)
            && !waiter.waker.will_wake(waker)
        {
            waiter.waker.clone_from(waker);
        }
    }

    /// Data penunggu terdepan yang masih antre.
    pub(crate) fn front_mut(&mut self) -> Option<&mut D> {
        match self.head {
            NIL => None,
            head => Some(&mut self.waiters[head].data),
        }
    }

    /// Mengeluarkan penunggu terdepan dari antrean, menandainya diberitahu,
    /// dan membangunkannya. `false` jika antrean kosong.
    pub(crate) fn notify_front(&mut self) -> bool {
        let head = self.head;
        if head == NIL {
            return false;
        }
        self.unlink(head);
        let waiter = &mut self.waiters[head];
        waiter.notified = true;
        waiter.waker.wake_by_ref();
        true
    }

    /// Menghapus entri penunggu (antre atau sudah diberitahu) dan
    /// mengembalikannya.
    pub(crate) fn remove(&mut self, key: WaitKey) -> Option<Waiter<D>> {
        let waiter = self.get(key)?;
        if !waiter.notified {
            self.unlink(key.index);
        }
        self.waiters.remove(key.index)
    }

    fn unlink(&mut self, index: usize) {
        let Waiter { prev, next, .. } = self.waiters[index];
        match prev {
            NIL => self.head = next,
            prev => self.waiters[prev].next = next,
        }
        match next {
            NIL => self.tail = prev,
            next => self.waiters[next].prev = prev,
        }
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use std::task::Waker;

    use super::*;

    #[test]
    fn waiters_leave_in_fifo_order() {
        let mut list = WaitList::new();
        let keys: Vec<_> = (0..4).map(|i| list.push_back(Waker::noop(), i)).collect();
        // Penunggu di tengah boleh pergi tanpa merusak urutan.
        assert_eq!(list.remove(keys[1]).map(|w| w.data), Some(1));
        let mut order = Vec::new();
        while let Some(&mut front) = list.front_mut() {
            order.push(front);
            assert!(list.notify_front());
        }
        assert_eq!(order, [0, 2, 3]);
        assert!(list.is_empty());
        // Entri yang sudah diberitahu tetap ada sampai pemiliknya mengambil.
        assert!(list.get(keys[0]).is_some_and(|w| w.notified));
        assert!(list.remove(keys[0]).is_some());
        assert!(list.get(keys[0]).is_none());
        // Slot dipakai ulang, tetapi kunci lama tidak mengenai entri baru.
        let fresh = list.push_back(Waker::noop(), 9);
        assert!(list.get(keys[0]).is_none());
        assert_eq!(list.get(fresh).map(|w| w.data), Some(9));
    }
}
