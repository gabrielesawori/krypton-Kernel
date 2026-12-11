//! Antrean masuk run queue: list intrusif lock-free, seperti `llist` di Linux.
//!
//! Banyak produsen (waker dari task lain, CPU lain, atau handler interrupt)
//! menambah node dengan compare-exchange pada kepala list. Satu konsumen
//! (executor) mengambil seluruh list sekaligus dengan `swap`, lalu
//! membaliknya supaya urutannya FIFO.
//!
//! Tidak ada alokasi dan tidak ada lock, jadi `push` aman dipanggil dari
//! handler interrupt. Karena konsumen selalu mengambil seluruh list, tidak
//! ada masalah ABA: produsen hanya pernah menambah di kepala.

use core::marker::PhantomData;
use core::ptr::{self, NonNull};

use crate::sync::AtomicPtr;
use crate::sync::Ordering::{Acquire, Relaxed, Release};

/// Node yang bisa masuk [`Inbox`]: punya satu pointer `next` atomik.
pub(crate) trait Linked: Sized {
    fn link(&self) -> &AtomicPtr<Self>;
}

pub(crate) struct Inbox<T: Linked> {
    head: AtomicPtr<T>,
}

impl<T: Linked> Inbox<T> {
    #[cfg(not(loom))]
    pub(crate) const fn new() -> Self {
        Self {
            head: AtomicPtr::new(ptr::null_mut()),
        }
    }

    #[cfg(loom)]
    pub(crate) fn new() -> Self {
        Self {
            head: AtomicPtr::new(ptr::null_mut()),
        }
    }

    /// Menambah `node`.
    ///
    /// # Safety
    ///
    /// `node` valid sampai diambil konsumen, dan tidak sedang berada di list
    /// mana pun.
    pub(crate) unsafe fn push(&self, node: NonNull<T>) {
        // SAFETY: dijamin pemanggil.
        let link = unsafe { node.as_ref() }.link();
        let mut head = self.head.load(Relaxed);
        loop {
            link.store(head, Relaxed);
            match self
                .head
                .compare_exchange_weak(head, node.as_ptr(), Release, Relaxed)
            {
                Ok(_) => return,
                Err(actual) => head = actual,
            }
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.head.load(Acquire).is_null()
    }

    /// Mengambil semua node, dari yang paling lama masuk.
    pub(crate) fn take_all(&self) -> Batch<T> {
        // `Acquire` berpasangan dengan `Release` di `push`, sehingga pointer
        // `next` setiap node sudah terlihat.
        let mut node = self.head.swap(ptr::null_mut(), Acquire);
        let mut reversed = ptr::null_mut();
        while let Some(current) = NonNull::new(node) {
            // SAFETY: node di list valid sampai diambil (kontrak `push`), dan
            // list ini sekarang hanya milik kita.
            let link = unsafe { current.as_ref() }.link();
            node = link.load(Relaxed);
            link.store(reversed, Relaxed);
            reversed = current.as_ptr();
        }
        Batch {
            next: reversed,
            _marker: PhantomData,
        }
    }
}

/// Node yang diambil dari [`Inbox`], berurutan FIFO.
pub(crate) struct Batch<T: Linked> {
    next: *mut T,
    _marker: PhantomData<T>,
}

impl<T: Linked> Iterator for Batch<T> {
    type Item = NonNull<T>;

    fn next(&mut self) -> Option<NonNull<T>> {
        let current = NonNull::new(self.next)?;
        // `next` dibaca sebelum node diserahkan, karena penerima boleh
        // langsung memasukkan node ke list lain.
        // SAFETY: node di batch valid dan hanya milik batch ini.
        self.next = unsafe { current.as_ref() }.link().load(Relaxed);
        Some(current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Node {
        id: usize,
        next: AtomicPtr<Node>,
    }

    impl Linked for Node {
        fn link(&self) -> &AtomicPtr<Self> {
            &self.next
        }
    }

    fn node(id: usize) -> NonNull<Node> {
        NonNull::from(Box::leak(Box::new(Node {
            id,
            next: AtomicPtr::new(ptr::null_mut()),
        })))
    }

    fn ids(batch: Batch<Node>) -> Vec<usize> {
        batch
            // SAFETY: node dibuat oleh `node` dan dilepas tepat sekali di sini.
            .map(|n| unsafe { Box::from_raw(n.as_ptr()) }.id)
            .collect()
    }

    #[cfg(not(loom))]
    #[test]
    fn batches_come_out_in_push_order() {
        let inbox = Inbox::new();
        assert!(inbox.is_empty());
        for id in 0..5 {
            // SAFETY: node baru, belum di list mana pun.
            unsafe { inbox.push(node(id)) };
        }
        assert!(!inbox.is_empty());
        assert_eq!(ids(inbox.take_all()), [0, 1, 2, 3, 4]);
        assert!(inbox.is_empty());
        assert_eq!(ids(inbox.take_all()), [] as [usize; 0]);
    }

    /// Dua produsen dan satu konsumen: setiap node diterima tepat sekali, dan
    /// urutan dari setiap produsen tetap terjaga.
    #[cfg(loom)]
    #[test]
    fn concurrent_pushes_are_all_received_in_order() {
        loom::model(|| {
            let inbox = loom::sync::Arc::new(Inbox::new());
            let producers: Vec<_> = [10, 20]
                .into_iter()
                .map(|base| {
                    let inbox = inbox.clone();
                    loom::thread::spawn(move || {
                        // SAFETY: node baru, belum di list mana pun.
                        unsafe {
                            inbox.push(node(base));
                            inbox.push(node(base + 1));
                        }
                    })
                })
                .collect();

            let mut received = ids(inbox.take_all());
            for producer in producers {
                producer.join().unwrap();
            }
            received.extend(ids(inbox.take_all()));

            assert_eq!(received.len(), 4, "{received:?}");
            for base in [10, 20] {
                let first = received.iter().position(|&id| id == base).unwrap();
                let second = received.iter().position(|&id| id == base + 1).unwrap();
                assert!(first < second, "producer order broken: {received:?}");
            }
        });
    }
}
