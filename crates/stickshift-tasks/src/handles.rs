// Copyright (c) 2026 Parsa Bagheri
//
// This software is released under the Apache-2.0 License.

//! Generational handles that any thread can create, check and destroy: the
//! names the engine gives its resources and tasks, in Rust and through the C
//! API alike.
//!
//! A [`Handle`] is 64 bits:
//!
//! | Bits | Field | |
//! |---|---|---|
//! | 63..58 | kind | What it names (a mesh, a texture, a task…), 1 to 63 |
//! | 57..48 | tag | The context that issued it, 1 to 1023 ([`ContextTag`]) |
//! | 47..24 | generation | Bumped each time its slot is reused, from 1 |
//! | 23..0 | slot | Its index in its table |
//!
//! 0 is never a handle, so C can use it as "none" and Rust's `Option<Handle>`
//! is 8 bytes. A handle is **never reissued**: when a slot's generation would
//! wrap, the slot is retired for good.
//!
//! A [`HandleTable`] keeps one kind of handle's state, [`HandleState::Pending`],
//! [`Ready`](HandleState::Ready) or [`Failed`](HandleState::Failed), in one
//! atomic word per slot. Checking a state never locks. Allocating takes a short
//! lock, and so do failing and destroying; none waits on anything slow.
//!
//! The table holds no values. A resource's value (a GPU buffer, say) lives with
//! the thread that uses it, in a [`Slots`] keyed by handle, so it needs no lock
//! there. Destroying a handle invalidates it at once, but its slot is only
//! reused after the owner calls [`HandleTable::reclaim`], once nothing can still
//! be using the value (for a GPU resource: once the GPU has finished the frames
//! that drew with it).

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::num::NonZeroU64;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};

const SLOT_BITS: u32 = 24;
const GENERATION_BITS: u32 = 24;
const TAG_BITS: u32 = 10;
const KIND_BITS: u32 = 6;
const GENERATION_SHIFT: u32 = SLOT_BITS;
const TAG_SHIFT: u32 = GENERATION_SHIFT + GENERATION_BITS;
const KIND_SHIFT: u32 = TAG_SHIFT + TAG_BITS;
const _: () = assert!(KIND_SHIFT + KIND_BITS == 64);

/// The most slots a table can have: 16,777,215.
pub const MAX_SLOTS: u32 = (1 << SLOT_BITS) - 1;
/// The last generation a slot can have before it is retired.
pub const MAX_GENERATION: u32 = (1 << GENERATION_BITS) - 1;
/// The most contexts that can hold a tag at once.
pub const MAX_TAGS: u16 = (1 << TAG_BITS) - 1;
/// The largest kind number.
pub const MAX_KIND: u8 = (1 << KIND_BITS) - 1;

/// A generational handle. See the [module](self) docs for its layout.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(transparent)]
pub struct Handle(NonZeroU64);

impl Handle {
    fn new(kind: Kind, tag: u16, generation: u32, slot: u32) -> Self {
        debug_assert!((1..=MAX_GENERATION).contains(&generation));
        debug_assert!(slot <= MAX_SLOTS && (1..=MAX_TAGS).contains(&tag));
        let bits = (u64::from(kind.0) << KIND_SHIFT)
            | (u64::from(tag) << TAG_SHIFT)
            | (u64::from(generation) << GENERATION_SHIFT)
            | u64::from(slot);
        Self(NonZeroU64::new(bits).expect("a handle's kind and generation are never 0"))
    }

    /// The handle with these bits, or `None` for 0.
    pub fn from_bits(bits: u64) -> Option<Self> {
        NonZeroU64::new(bits).map(Self)
    }

    /// Its bits, as C sees it.
    pub fn to_bits(self) -> u64 {
        self.0.get()
    }

    /// What it names.
    pub fn kind(self) -> Kind {
        Kind((self.to_bits() >> KIND_SHIFT) as u8)
    }

    /// The tag of the context that issued it.
    pub fn tag(self) -> u16 {
        ((self.to_bits() >> TAG_SHIFT) & u64::from(MAX_TAGS)) as u16
    }

    /// Its slot's generation when it was issued.
    pub fn generation(self) -> u32 {
        ((self.to_bits() >> GENERATION_SHIFT) & u64::from(MAX_GENERATION)) as u32
    }

    /// Its slot.
    pub fn slot(self) -> u32 {
        (self.to_bits() & u64::from(MAX_SLOTS)) as u32
    }
}

impl fmt::Debug for Handle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Handle(kind {}, tag {}, slot {}, generation {})",
            self.kind().0,
            self.tag(),
            self.slot(),
            self.generation()
        )
    }
}

/// What a handle names: a number from 1 to [`MAX_KIND`], one per table type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Kind(u8);

impl Kind {
    /// The kind numbered `n`.
    ///
    /// # Panics
    ///
    /// Unless `n` is 1 to [`MAX_KIND`] (at compile time, in a `const`).
    pub const fn new(n: u8) -> Self {
        assert!(n >= 1 && n <= MAX_KIND, "a kind is 1 to 63");
        Self(n)
    }

    /// Its number.
    pub const fn get(self) -> u8 {
        self.0
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The tags not in use, least recently released first, so a released tag
/// comes back as late as possible: a handle from a destroyed context is not
/// mistaken for one of a new context until every other free tag has been used.
fn free_tags() -> &'static Mutex<VecDeque<u16>> {
    static TAGS: OnceLock<Mutex<VecDeque<u16>>> = OnceLock::new();
    TAGS.get_or_init(|| Mutex::new((1..=MAX_TAGS).collect()))
}

/// A context's tag, which it stamps on every handle it issues so handles from
/// another context are refused. Released when dropped.
#[derive(Debug, PartialEq, Eq)]
pub struct ContextTag(u16);

impl ContextTag {
    /// A free tag, or `None` if [`MAX_TAGS`] contexts hold one.
    pub fn acquire() -> Option<Self> {
        lock(free_tags()).pop_front().map(Self)
    }

    /// Its number, 1 to [`MAX_TAGS`].
    pub fn get(&self) -> u16 {
        self.0
    }
}

impl Drop for ContextTag {
    fn drop(&mut self) {
        lock(free_tags()).push_back(self.0);
    }
}

/// Where a handle is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleState {
    /// Not a live handle: never issued, destroyed, another table's, or 0.
    Invalid,
    /// Issued; its work has not finished.
    Pending,
    /// Usable.
    Ready,
    /// Its work failed ([`HandleTable::failure`] says why). Still live, so it
    /// can be checked and destroyed.
    Failed,
}

/// Why a handle could not be issued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleError {
    /// Every slot is live or retired.
    Full,
}

impl fmt::Display for HandleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full => f.write_str("the handle table is full"),
        }
    }
}

impl std::error::Error for HandleError {}

// A slot's word: its generation above three bits of state.
const STATE_BITS: u32 = 3;
const STATE_MASK: u64 = (1 << STATE_BITS) - 1;
const FREE: u64 = 0;
const PENDING: u64 = 1;
const READY: u64 = 2;
const FAILED: u64 = 3;
const RETIRED: u64 = 4;

fn word(generation: u32, state: u64) -> u64 {
    (u64::from(generation) << STATE_BITS) | state
}

fn generation_of(word: u64) -> u32 {
    (word >> STATE_BITS) as u32
}

fn state_of(word: u64) -> u64 {
    word & STATE_MASK
}

// Slots live in pages that never move, so a slot can be read without a lock
// while the table grows. Page 0 holds the first FIRST_PAGE slots and each page
// after it doubles the table: 15 pages reach MAX_SLOTS, and a table with a few
// handles costs one 8 KiB page.
const FIRST_PAGE: u32 = 1024;
const PAGES: usize = 15;
const _: () = assert!((FIRST_PAGE as u64) << (PAGES - 1) > MAX_SLOTS as u64);

/// The page a slot is in, and its index there.
fn page_of(slot: u32) -> (usize, usize) {
    if slot < FIRST_PAGE {
        (0, slot as usize)
    } else {
        let page = (slot / FIRST_PAGE).ilog2() + 1;
        let start = FIRST_PAGE << (page - 1);
        (page as usize, (slot - start) as usize)
    }
}

fn page_len(page: usize) -> usize {
    if page == 0 {
        FIRST_PAGE as usize
    } else {
        (FIRST_PAGE as usize) << (page - 1)
    }
}

#[derive(Default)]
struct Allocator {
    /// Freed slots, least recently freed first.
    free: VecDeque<u32>,
    /// Slots ever handed out; the next new slot.
    fresh: u32,
}

/// The states of one kind of handle. See the [module](self) docs.
pub struct HandleTable {
    kind: Kind,
    tag: u16,
    max_slots: u32,
    max_generation: u32,
    pages: [OnceLock<Box<[AtomicU64]>>; PAGES],
    allocator: Mutex<Allocator>,
    /// Destroyed slots waiting for `reclaim`.
    retired: Mutex<Vec<u32>>,
    /// Why each failed slot failed.
    failures: Mutex<HashMap<u32, Arc<str>>>,
    live: AtomicUsize,
}

impl fmt::Debug for HandleTable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HandleTable")
            .field("kind", &self.kind)
            .field("tag", &self.tag)
            .field("live", &self.live())
            .finish()
    }
}

impl HandleTable {
    /// An empty table issuing handles of `kind` stamped with `tag`.
    pub fn new(kind: Kind, tag: &ContextTag) -> Self {
        Self::with_limits(kind, tag.get(), MAX_SLOTS, MAX_GENERATION)
    }

    /// A table with lower limits, to test running out.
    fn with_limits(kind: Kind, tag: u16, max_slots: u32, max_generation: u32) -> Self {
        Self {
            kind,
            tag,
            max_slots: max_slots.min(MAX_SLOTS),
            max_generation: max_generation.clamp(1, MAX_GENERATION),
            pages: Default::default(),
            allocator: Mutex::default(),
            retired: Mutex::default(),
            failures: Mutex::default(),
            live: AtomicUsize::new(0),
        }
    }

    /// The kind of handle it issues.
    pub fn kind(&self) -> Kind {
        self.kind
    }

    /// Handles issued and not destroyed.
    pub fn live(&self) -> usize {
        self.live.load(Ordering::Relaxed)
    }

    /// The word of a slot whose page exists.
    fn slot_word(&self, slot: u32) -> Option<&AtomicU64> {
        let (page, index) = page_of(slot);
        self.pages.get(page)?.get().map(|p| &p[index])
    }

    /// The word for `handle`, if the handle is this table's.
    fn word_for(&self, handle: Handle) -> Option<&AtomicU64> {
        if handle.kind() != self.kind || handle.tag() != self.tag || handle.slot() >= self.max_slots
        {
            return None;
        }
        self.slot_word(handle.slot())
    }

    /// Issues a new handle, [`Pending`](HandleState::Pending). Any thread.
    pub fn allocate(&self) -> Result<Handle, HandleError> {
        let mut a = lock(&self.allocator);
        let slot = match a.free.pop_front() {
            Some(slot) => slot,
            None if a.fresh < self.max_slots => {
                a.fresh += 1;
                a.fresh - 1
            }
            None => return Err(HandleError::Full),
        };
        let (page, index) = page_of(slot);
        let word = &self.pages[page]
            .get_or_init(|| (0..page_len(page)).map(|_| AtomicU64::new(0)).collect())[index];
        // A new slot's word is 0: generation 0, free. A reclaimed one already
        // carries its next generation.
        let generation = generation_of(word.load(Ordering::Relaxed)).max(1);
        word.store(self::word(generation, PENDING), Ordering::Release);
        drop(a);
        self.live.fetch_add(1, Ordering::Relaxed);
        Ok(Handle::new(self.kind, self.tag, generation, slot))
    }

    /// Where `handle` is. Any thread; never locks.
    pub fn state(&self, handle: Handle) -> HandleState {
        let Some(word) = self.word_for(handle) else {
            return HandleState::Invalid;
        };
        let w = word.load(Ordering::Acquire);
        if generation_of(w) != handle.generation() {
            return HandleState::Invalid;
        }
        match state_of(w) {
            PENDING => HandleState::Pending,
            READY => HandleState::Ready,
            FAILED => HandleState::Failed,
            _ => HandleState::Invalid,
        }
    }

    /// Moves a pending handle from `from` to `to`.
    fn finish(&self, handle: Handle, to: u64) -> bool {
        self.word_for(handle).is_some_and(|word| {
            let g = handle.generation();
            word.compare_exchange(
                self::word(g, PENDING),
                self::word(g, to),
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
        })
    }

    /// Marks a pending handle ready. `false` if it is not pending (destroyed
    /// first, say). Any thread.
    pub fn set_ready(&self, handle: Handle) -> bool {
        self.finish(handle, READY)
    }

    /// Marks a pending handle failed, for `reason`. `false` if it is not
    /// pending. Any thread.
    pub fn set_failed(&self, handle: Handle, reason: impl Into<Arc<str>>) -> bool {
        let mut failures = lock(&self.failures);
        let failed = self.finish(handle, FAILED);
        if failed {
            failures.insert(handle.slot(), reason.into());
        }
        failed
    }

    /// Why a failed handle failed; `None` unless it is failed. Any thread.
    pub fn failure(&self, handle: Handle) -> Option<Arc<str>> {
        let failures = lock(&self.failures);
        (self.state(handle) == HandleState::Failed)
            .then(|| failures.get(&handle.slot()).cloned())
            .flatten()
    }

    /// Destroys a live handle: it is invalid from now on, everywhere. Its slot
    /// waits for [`reclaim`](Self::reclaim). `false` if it was not live. Any
    /// thread.
    pub fn destroy(&self, handle: Handle) -> bool {
        let Some(word) = self.word_for(handle) else {
            return false;
        };
        let g = handle.generation();
        let mut current = word.load(Ordering::Acquire);
        loop {
            if generation_of(current) != g || !matches!(state_of(current), PENDING | READY | FAILED)
            {
                return false;
            }
            match word.compare_exchange_weak(
                current,
                self::word(g, RETIRED),
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => break,
                Err(now) => current = now,
            }
        }
        lock(&self.retired).push(handle.slot());
        self.live.fetch_sub(1, Ordering::Relaxed);
        true
    }

    /// Makes every slot destroyed so far reusable, calling `released` with each
    /// destroyed handle first so its owner can drop the value. Call it only
    /// once nothing can still be using those values. A slot whose generation
    /// would wrap is retired for good instead. Returns how many it reclaimed.
    pub fn reclaim(&self, mut released: impl FnMut(Handle)) -> usize {
        let slots = std::mem::take(&mut *lock(&self.retired));
        if slots.is_empty() {
            return 0;
        }
        let mut failures = lock(&self.failures);
        let mut allocator = lock(&self.allocator);
        for &slot in &slots {
            let word = self.slot_word(slot).expect("a retired slot's page exists");
            let generation = generation_of(word.load(Ordering::Acquire));
            failures.remove(&slot);
            released(Handle::new(self.kind, self.tag, generation, slot));
            if generation < self.max_generation {
                word.store(self::word(generation + 1, FREE), Ordering::Release);
                allocator.free.push_back(slot);
            }
        }
        slots.len()
    }
}

/// Values kept by handle, by the one thread that uses them: no locks, and a
/// stale handle finds nothing.
pub struct Slots<T> {
    entries: Vec<Option<(Handle, T)>>,
    len: usize,
}

impl<T> Default for Slots<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            len: 0,
        }
    }
}

impl<T> fmt::Debug for Slots<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Slots").field("len", &self.len).finish()
    }
}

impl<T> Slots<T> {
    /// No values.
    pub fn new() -> Self {
        Self::default()
    }

    /// Values held.
    pub fn len(&self) -> usize {
        self.len
    }

    /// Whether it holds none.
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Keeps `value` for `handle`, returning what its slot held before, under
    /// this handle or an older one.
    pub fn insert(&mut self, handle: Handle, value: T) -> Option<T> {
        let i = handle.slot() as usize;
        if i >= self.entries.len() {
            self.entries.resize_with(i + 1, || None);
        }
        let old = self.entries[i].replace((handle, value)).map(|(_, v)| v);
        if old.is_none() {
            self.len += 1;
        }
        old
    }

    /// The value for exactly this handle.
    pub fn get(&self, handle: Handle) -> Option<&T> {
        match self.entries.get(handle.slot() as usize)? {
            Some((h, v)) if *h == handle => Some(v),
            _ => None,
        }
    }

    /// The value for exactly this handle, to change.
    pub fn get_mut(&mut self, handle: Handle) -> Option<&mut T> {
        match self.entries.get_mut(handle.slot() as usize)? {
            Some((h, v)) if *h == handle => Some(v),
            _ => None,
        }
    }

    /// Takes the value for exactly this handle.
    pub fn remove(&mut self, handle: Handle) -> Option<T> {
        let entry = self.entries.get_mut(handle.slot() as usize)?;
        match entry {
            Some((h, _)) if *h == handle => {
                self.len -= 1;
                entry.take().map(|(_, v)| v)
            }
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::sync::Barrier;
    use std::thread;

    const MESH: Kind = Kind::new(1);
    const TEXTURE: Kind = Kind::new(2);

    #[test]
    fn the_bits_round_trip() {
        let h = Handle::new(Kind::new(MAX_KIND), MAX_TAGS, MAX_GENERATION, MAX_SLOTS);
        assert_eq!(h.to_bits(), u64::MAX);
        assert_eq!(
            (h.kind().get(), h.tag(), h.generation(), h.slot()),
            (MAX_KIND, MAX_TAGS, MAX_GENERATION, MAX_SLOTS)
        );
        let h = Handle::new(MESH, 7, 1, 0);
        assert_eq!(Handle::from_bits(h.to_bits()), Some(h));
        assert_eq!(Handle::from_bits(0), None);
        assert_eq!(std::mem::size_of::<Option<Handle>>(), 8);
    }

    #[test]
    fn pages_cover_every_slot_exactly_once() {
        let mut expected_start = 0u64;
        for page in 0..PAGES {
            let first = expected_start as u32;
            assert_eq!(page_of(first), (page, 0));
            let len = page_len(page) as u64;
            let last = (expected_start + len - 1).min(u64::from(MAX_SLOTS)) as u32;
            assert_eq!(page_of(last), (page, (last - first) as usize));
            expected_start += len;
        }
        assert!(expected_start > u64::from(MAX_SLOTS));
    }

    #[test]
    fn a_handle_goes_pending_ready_then_invalid() {
        let tag = ContextTag::acquire().unwrap();
        let t = HandleTable::new(MESH, &tag);
        let h = t.allocate().unwrap();
        assert_eq!((h.kind(), h.tag(), h.generation()), (MESH, tag.get(), 1));
        assert_eq!(t.state(h), HandleState::Pending);
        assert_eq!(t.live(), 1);
        assert!(t.set_ready(h));
        assert!(!t.set_ready(h), "ready once");
        assert_eq!(t.state(h), HandleState::Ready);
        assert!(t.destroy(h));
        assert!(!t.destroy(h), "destroyed once");
        assert_eq!(t.state(h), HandleState::Invalid);
        assert!(!t.set_ready(h));
        assert_eq!(t.live(), 0);
    }

    #[test]
    fn a_failure_keeps_its_reason_until_destroyed() {
        let tag = ContextTag::acquire().unwrap();
        let t = HandleTable::new(MESH, &tag);
        let h = t.allocate().unwrap();
        assert_eq!(t.failure(h), None);
        assert!(t.set_failed(h, "not a glTF file"));
        assert!(!t.set_failed(h, "again"));
        assert_eq!(t.state(h), HandleState::Failed);
        assert_eq!(t.failure(h).as_deref(), Some("not a glTF file"));
        assert!(t.destroy(h));
        assert_eq!(t.failure(h), None);
        t.reclaim(|_| {});
        let again = t.allocate().unwrap();
        assert_eq!(again.slot(), h.slot());
        assert_eq!(t.failure(again), None);
    }

    #[test]
    fn a_slot_is_reused_only_after_reclaim_and_never_under_an_old_handle() {
        let tag = ContextTag::acquire().unwrap();
        let t = HandleTable::new(MESH, &tag);
        let a = t.allocate().unwrap();
        t.destroy(a);
        let b = t.allocate().unwrap();
        assert_ne!(b.slot(), a.slot(), "not reclaimed yet");
        let mut released = Vec::new();
        assert_eq!(t.reclaim(|h| released.push(h)), 1);
        assert_eq!(released, [a]);
        let c = t.allocate().unwrap();
        assert_eq!((c.slot(), c.generation()), (a.slot(), 2));
        assert_eq!(t.state(a), HandleState::Invalid);
        assert_eq!(t.state(c), HandleState::Pending);
        assert!(!t.destroy(a), "the old handle cannot destroy the new one");
        assert_eq!(t.state(c), HandleState::Pending);
    }

    #[test]
    fn another_tables_or_contexts_handle_is_invalid() {
        let (one, two) = (
            ContextTag::acquire().unwrap(),
            ContextTag::acquire().unwrap(),
        );
        let meshes = HandleTable::new(MESH, &one);
        let textures = HandleTable::new(TEXTURE, &one);
        let other = HandleTable::new(MESH, &two);
        let m = meshes.allocate().unwrap();
        let tex = textures.allocate().unwrap();
        let o = other.allocate().unwrap();
        // Same slot and generation in each, but not the same handle.
        assert_eq!((m.slot(), m.generation()), (tex.slot(), tex.generation()));
        assert_eq!(meshes.state(tex), HandleState::Invalid);
        assert_eq!(meshes.state(o), HandleState::Invalid);
        assert!(!meshes.destroy(o));
        assert!(!meshes.set_ready(tex));
        assert_eq!(other.state(o), HandleState::Pending);
    }

    #[test]
    fn running_out_of_slots_or_generations() {
        let t = HandleTable::with_limits(MESH, 1, 2, 3);
        let a = t.allocate().unwrap();
        let _b = t.allocate().unwrap();
        assert_eq!(t.allocate(), Err(HandleError::Full));
        // Slot a lives three generations, then is retired for good.
        let mut h = a;
        for generation in 1..=3 {
            assert_eq!(h.generation(), generation);
            t.destroy(h);
            t.reclaim(|_| {});
            if generation < 3 {
                h = t.allocate().unwrap();
                assert_eq!(h.slot(), a.slot());
            }
        }
        assert_eq!(t.allocate(), Err(HandleError::Full));
    }

    #[test]
    fn a_released_tag_comes_back_last() {
        let a = ContextTag::acquire().unwrap();
        let first = a.get();
        drop(a);
        let b = ContextTag::acquire().unwrap();
        assert_ne!(b.get(), first);
        assert!((1..=MAX_TAGS).contains(&b.get()));
    }

    #[test]
    fn slots_hold_values_for_exact_handles() {
        let tag = ContextTag::acquire().unwrap();
        let t = HandleTable::new(MESH, &tag);
        let mut values = Slots::new();
        let a = t.allocate().unwrap();
        assert_eq!(values.insert(a, "first"), None);
        assert_eq!(values.get(a), Some(&"first"));
        t.destroy(a);
        t.reclaim(|h| assert_eq!(values.remove(h), Some("first")));
        assert!(values.is_empty());
        let b = t.allocate().unwrap();
        assert_eq!(b.slot(), a.slot());
        values.insert(b, "second");
        assert_eq!(values.get(a), None, "a stale handle finds nothing");
        *values.get_mut(b).unwrap() = "changed";
        assert_eq!(values.get(b), Some(&"changed"));
        assert_eq!(values.remove(a), None);
        assert_eq!(values.len(), 1);
    }

    #[test]
    fn many_threads_never_share_a_live_handle() {
        const THREADS: usize = 8;
        const ROUNDS: usize = 5_000;
        let tag = ContextTag::acquire().unwrap();
        let t = HandleTable::new(MESH, &tag);
        let live = Mutex::new(HashSet::new());
        let start = Barrier::new(THREADS + 1);
        let finished = AtomicUsize::new(0);
        thread::scope(|s| {
            for _ in 0..THREADS {
                s.spawn(|| {
                    start.wait();
                    for i in 0..ROUNDS {
                        let h = t.allocate().unwrap();
                        assert!(live.lock().unwrap().insert(h), "{h:?} issued twice");
                        if i % 3 == 0 {
                            assert!(t.set_failed(h, "test"));
                        } else {
                            assert!(t.set_ready(h));
                        }
                        assert_ne!(t.state(h), HandleState::Invalid);
                        assert!(live.lock().unwrap().remove(&h));
                        assert!(t.destroy(h));
                        assert_eq!(t.state(h), HandleState::Invalid);
                    }
                    finished.fetch_add(1, Ordering::SeqCst);
                });
            }
            // A reclaimer running alongside, as the render thread would.
            s.spawn(|| {
                start.wait();
                while finished.load(Ordering::SeqCst) < THREADS {
                    t.reclaim(|_| {});
                    thread::yield_now();
                }
            });
        });
        t.reclaim(|_| {});
        assert_eq!(t.live(), 0);
        // Slots were reused across threads, not one per allocation.
        let fresh = lock(&t.allocator).fresh as usize;
        assert!(
            fresh < THREADS * ROUNDS,
            "{fresh} slots for {} handles",
            THREADS * ROUNDS
        );
    }
}
