//! Memory for small things. A shell makes and drops thousands of short
//! strings and lists for every script line, and Windows' heap takes about
//! 30 ns for each: two thirds of the time of a loop.
//!
//! Blocks of up to 1 KiB come from chunks, by size class. A freed block goes
//! on a list of its thread, and the next one of that size is taken from
//! there. What a thread has too many of, or leaves behind when it ends, goes
//! to lists for all threads. Such blocks are used again and never given back
//! to Windows; larger ones are Windows' own, as before.
//!
//! Rust says the size when it frees something, so a block needs no header.

use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::{Cell, UnsafeCell};
use std::ptr::{null_mut, NonNull};
use std::sync::Mutex;

pub struct Small;

/// Steps of 16 bytes up to 128, then four for each doubling.
const CLASSES: usize = 20;
const MAX: usize = 1024;
const CHUNK: usize = 64 * 1024;
/// A thread keeps up to this many free bytes of a class.
const KEEP: usize = 32 * 1024;

const fn class_size(c: usize) -> usize {
    if c < 8 {
        (c + 1) * 16
    } else {
        let step = (c - 8) / 4;
        (128 << step) + ((c - 8) % 4 + 1) * (32 << step)
    }
}

const SIZES: [usize; CLASSES] = {
    let mut s = [0; CLASSES];
    let mut c = 0;
    while c < CLASSES {
        s[c] = class_size(c);
        c += 1;
    }
    s
};

/// The class for each number of 16-byte units.
const CLASS: [u8; MAX / 16 + 1] = {
    let mut t = [0; MAX / 16 + 1];
    let mut units = 1;
    let mut c = 0;
    while units < t.len() {
        while SIZES[c] < units * 16 {
            c += 1;
        }
        t[units] = c as u8;
        units += 1;
    }
    t
};

/// A free block: the next of its list, and the next list when it is the
/// first one of a list that a thread has given away.
struct Free {
    next: List,
    list: List,
}

type List = Option<NonNull<Free>>;

struct Cache {
    free: [Cell<List>; CLASSES],
    count: [Cell<u32>; CLASSES],
    /// The rest of the chunk that new blocks are cut from.
    at: Cell<*mut u8>,
    end: Cell<*mut u8>,
    state: Cell<State>,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    New,
    /// [`Leave`] will run at the thread's end.
    Used,
    Ended,
}

thread_local! {
    // Without a destructor: found without a check, and there until the end.
    static CACHE: Cache = const {
        Cache {
            free: [const { Cell::new(None) }; CLASSES],
            count: [const { Cell::new(0) }; CLASSES],
            at: Cell::new(null_mut()),
            end: Cell::new(null_mut()),
            state: Cell::new(State::New),
        }
    };
    static LEAVE: Leave = const { Leave };
}

struct Leave;

impl Drop for Leave {
    fn drop(&mut self) {
        CACHE.with(|t| {
            t.state.set(State::Ended);
            for c in 0..CLASSES {
                t.count[c].set(0);
                if let Some(l) = t.free[c].take() {
                    give(c, l);
                }
            }
            leave_chunk(t.at.replace(null_mut()), t.end.replace(null_mut()));
        });
    }
}

/// Lists for all threads.
struct Shared(UnsafeCell<[List; CLASSES]>);
// SAFETY: only used with LOCK held.
unsafe impl Sync for Shared {}
static LISTS: Shared = Shared(UnsafeCell::new([None; CLASSES]));
static LOCK: Mutex<()> = Mutex::new(());

/// Give a list of blocks to all threads.
fn give(c: usize, list: NonNull<Free>) {
    let _l = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: the lock is held, and `list` is a list of free blocks that
    // nobody else has.
    unsafe {
        let all = &mut *LISTS.0.get();
        (*list.as_ptr()).list = all[c];
        all[c] = Some(list);
    }
}

/// Take such a list.
fn take(c: usize) -> List {
    let _l = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: the lock is held, and what is in the lists are free blocks.
    unsafe {
        let all = &mut *LISTS.0.get();
        let l = all[c]?;
        all[c] = (*l.as_ptr()).list;
        Some(l)
    }
}

/// What is left of a chunk becomes free blocks, the largest that fit.
fn leave_chunk(mut at: *mut u8, end: *mut u8) {
    let mut c = CLASSES;
    while c > 0 {
        c -= 1;
        let mut list: List = None;
        while end as usize - at as usize >= SIZES[c] {
            let Some(b) = NonNull::new(at as *mut Free) else { return };
            // SAFETY: at..end belongs to this thread and is aligned to 16.
            unsafe {
                (*b.as_ptr()).next = list;
                at = at.add(SIZES[c]);
            }
            list = Some(b);
        }
        if let Some(l) = list {
            give(c, l);
        }
    }
}

/// A block when the thread's list is empty.
#[cold]
#[inline(never)]
fn more(t: &Cache, c: usize) -> *mut u8 {
    match t.state.get() {
        State::Used => {}
        State::New => {
            // (Set first: this may need memory itself.)
            t.state.set(State::Used);
            let _ = LEAVE.try_with(|_| {});
        }
        State::Ended => {
            // The last destructors of a thread: one block at a time.
            let Some(l) = take(c) else {
                // SAFETY: a valid layout. Its origin doesn't matter: it isn't
                // given back.
                return unsafe { System.alloc(Layout::from_size_align_unchecked(SIZES[c], 16)) };
            };
            // SAFETY: a list that is ours now.
            if let Some(rest) = unsafe { (*l.as_ptr()).next } {
                give(c, rest);
            }
            return l.as_ptr() as *mut u8;
        }
    }
    let size = SIZES[c];
    if t.end.get() as usize - t.at.get() as usize >= size {
        let p = t.at.get();
        // SAFETY: within the chunk.
        t.at.set(unsafe { p.add(size) });
        return p;
    }
    if let Some(l) = take(c) {
        // SAFETY: a list that is ours now.
        unsafe {
            let (mut n, mut b) = (0, (*l.as_ptr()).next);
            t.free[c].set(b);
            while let Some(x) = b {
                n += 1;
                b = (*x.as_ptr()).next;
            }
            t.count[c].set(n);
        }
        return l.as_ptr() as *mut u8;
    }
    // SAFETY: a valid layout.
    let chunk = unsafe { System.alloc(Layout::from_size_align_unchecked(CHUNK, 16)) };
    if chunk.is_null() {
        return chunk;
    }
    let (at, end) = (t.at.get(), t.end.get());
    // SAFETY: within the chunk.
    unsafe {
        t.at.set(chunk.add(size));
        t.end.set(chunk.add(CHUNK));
    }
    leave_chunk(at, end);
    chunk
}

/// The thread has too many free blocks of a class: half of them are for all.
#[cold]
#[inline(never)]
fn fewer(t: &Cache, c: usize) {
    let Some(first) = t.free[c].take() else { return };
    let mut rest = None;
    let mut left = 0;
    if t.state.get() != State::Ended {
        let half = t.count[c].get() / 2;
        // SAFETY: free blocks of this thread's list.
        unsafe {
            let mut b = first;
            for _ in 1..half {
                let Some(x) = (*b.as_ptr()).next else { break };
                b = x;
            }
            rest = (*b.as_ptr()).next.take();
        }
        left = t.count[c].get() - half;
    }
    t.free[c].set(rest);
    t.count[c].set(left);
    give(c, first);
}

const LIMIT: [u32; CLASSES] = {
    let mut l = [0; CLASSES];
    let mut c = 0;
    while c < CLASSES {
        l[c] = (KEEP / SIZES[c]) as u32;
        c += 1;
    }
    l
};

#[inline(always)]
fn small(l: &Layout) -> bool {
    l.size() <= MAX && l.align() <= 16
}

#[inline(always)]
fn class(size: usize) -> usize {
    CLASS[size.div_ceil(16)] as usize
}

// SAFETY: a block is given out once until it is freed, is as large as its
// class, which is at least the size asked for, and aligned to 16. Which memory
// is ours follows from the layout alone, the same in each function.
unsafe impl GlobalAlloc for Small {
    #[inline]
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        if !small(&l) {
            return unsafe { System.alloc(l) };
        }
        let c = class(l.size());
        CACHE.with(|t| {
            let Some(b) = t.free[c].get() else { return more(t, c) };
            t.free[c].set(unsafe { (*b.as_ptr()).next });
            t.count[c].set(t.count[c].get() - 1);
            b.as_ptr() as *mut u8
        })
    }

    #[inline]
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        if !small(&l) {
            return unsafe { System.dealloc(p, l) };
        }
        let c = class(l.size());
        CACHE.with(|t| {
            // SAFETY: what is freed was given out, and so isn't null.
            let b = unsafe { NonNull::new_unchecked(p as *mut Free) };
            unsafe { (*b.as_ptr()).next = t.free[c].get() };
            t.free[c].set(Some(b));
            let n = t.count[c].get() + 1;
            t.count[c].set(n);
            if n > LIMIT[c] || t.state.get() == State::Ended {
                fewer(t, c);
            }
        })
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        if !small(&l) {
            return unsafe { System.alloc_zeroed(l) };
        }
        let p = unsafe { self.alloc(l) };
        if !p.is_null() {
            unsafe { p.write_bytes(0, l.size()) };
        }
        p
    }

    #[inline]
    unsafe fn realloc(&self, p: *mut u8, l: Layout, size: usize) -> *mut u8 {
        let new = unsafe { Layout::from_size_align_unchecked(size, l.align()) };
        match (small(&l), small(&new)) {
            (false, false) => return unsafe { System.realloc(p, l, size) },
            (true, true) if class(l.size()) == class(size) => return p,
            _ => {}
        }
        let q = unsafe { self.alloc(new) };
        if !q.is_null() {
            unsafe {
                q.copy_from_nonoverlapping(p, l.size().min(size));
                self.dealloc(p, l);
            }
        }
        q
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classes() {
        assert_eq!((SIZES[0], SIZES[7], SIZES[8], SIZES[11], SIZES[12], SIZES[CLASSES - 1]), (16, 128, 160, 256, 320, MAX));
        for n in 1..=MAX {
            let c = class(n);
            assert!(SIZES[c] >= n && (c == 0 || SIZES[c - 1] < n) && SIZES[c] % 16 == 0, "{n}");
        }
    }

    /// Blocks of all sizes, made in one thread and dropped in another, with
    /// their contents checked: nothing is given out twice.
    #[test]
    fn many_threads() {
        fn fill(n: usize, seed: u8) -> (*mut u8, Layout, u8) {
            let l = Layout::from_size_align(n, if seed % 5 == 0 { 64 } else { 8 }).unwrap();
            // SAFETY: a new block of n bytes.
            unsafe {
                let p = if seed % 3 == 0 { Small.alloc_zeroed(l) } else { Small.alloc(l) };
                assert!(!p.is_null() && p as usize % l.align() == 0);
                assert!(seed % 3 != 0 || std::slice::from_raw_parts(p, n).iter().all(|&b| b == 0));
                p.write_bytes(seed, n);
                (p, l, seed)
            }
        }
        fn check((p, l, seed): (*mut u8, Layout, u8)) {
            // SAFETY: made by `fill`, freed once.
            unsafe {
                assert!(std::slice::from_raw_parts(p, l.size()).iter().all(|&b| b == seed));
                Small.dealloc(p, l);
            }
        }
        struct Block((*mut u8, Layout, u8));
        // SAFETY: one thread has it at a time.
        unsafe impl Send for Block {}
        let threads: Vec<_> = (0..8u64)
            .map(|t| {
                let (tx, rx) = std::sync::mpsc::channel::<Block>();
                let other = std::thread::spawn(move || rx.into_iter().for_each(|b| check(b.0)));
                let own = std::thread::spawn(move || {
                    let mut x = t * 0x9E37_79B9 + 1;
                    let mut kept = Vec::new();
                    for i in 0..60_000u64 {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        let mut b = fill((x % 1400 + 1) as usize, i as u8);
                        if i % 7 == 0 {
                            let n = (x >> 20) as usize % 1400 + 1;
                            // SAFETY: the block is ours.
                            unsafe {
                                let q = Small.realloc(b.0, b.1, n);
                                assert!(std::slice::from_raw_parts(q, n.min(b.1.size())).iter().all(|&c| c == b.2));
                                q.write_bytes(b.2, n);
                                b = (q, Layout::from_size_align(n, b.1.align()).unwrap(), b.2);
                            }
                        }
                        match i % 3 {
                            0 => tx.send(Block(b)).unwrap(),
                            1 => kept.push(b),
                            _ => check(b),
                        }
                        if kept.len() > 500 {
                            kept.drain(..400).for_each(check);
                        }
                    }
                    kept.into_iter().for_each(check);
                });
                (own, other)
            })
            .collect();
        for (a, b) in threads {
            a.join().unwrap();
            b.join().unwrap();
        }
    }
}
