//! The single file page cache, owned by the VFS domain.
//!
//! Pages are keyed by `(PageKey, page_idx)` and hold 4 KiB frames. `read()`,
//! mmap and (later) prefetch all resolve to the same frame, so a file page has
//! exactly one copy in the VFS. The block cache below the filesystem may still
//! hold a block-level copy while a page is being filled; that is a separate
//! layer and is not used to satisfy mmap directly.
//!
//! A page is loaded at most once: concurrent faults on a `Loading` entry sleep
//! until the loader publishes `Ready` or `Failed`. Mapped pages are pinned
//! (`map_refs > 0`) and are never evicted; unmapped pages are evicted in
//! least-recently-used order once the cache exceeds its budget.
//!
//! A write cannot free a frame that a task has mapped. Instead, the mapped
//! entry is *retired*: it leaves the keyed map (so later reads load the new
//! file contents) but keeps its frame in a side table until the last mapping
//! calls `put` with the matching generation.

use alloc::{
    collections::BTreeMap,
    vec::Vec,
};
use core::{
    cmp::min,
    sync::atomic::{AtomicBool, Ordering},
};

use basic::{
    config::FRAME_SIZE, sync::Mutex, vm::frame::FrameTracker, AlienError, AlienResult,
};
use interface::{PageCacheStats, PageKey};
use shared_heap::DVec;
use spin::Lazy;

use crate::kfile::File;

/// 8192 pages, i.e. 32 MiB. Pages that are actually mapped stay resident
/// regardless of this budget.
const MAX_CACHED_PAGES: usize = 8192;

/// A synchronous `WILLNEED` blocks the caller. Keep one call bounded so a
/// large hint cannot stall the process for an unbounded amount of I/O.
const MAX_PREFETCH_PAGES: u64 = 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
enum PageState {
    Loading,
    Ready,
    Failed,
}

struct CachedPage {
    state: PageState,
    frame: Option<FrameTracker>,
    waiters: Vec<usize>,
    /// Number of references handed out by `get_page` and not yet returned by
    /// `put_page`. A mapped page keeps this above zero.
    map_refs: usize,
    last_used: u64,
    /// Set when an invalidation hits a page that is still loading. The loader
    /// discards the result instead of publishing stale data.
    invalidated: bool,
    /// Identifies this cached instance. A retired page keeps its generation so
    /// an old mapping's `put` cannot touch a newer page for the same offset.
    generation: u64,
}

struct PageCache {
    pages: BTreeMap<(PageKey, u64), CachedPage>,
    /// Pages removed from `pages` by a write while they were still mapped.
    /// Keyed by `(file, page, generation)`; they are freed when the last
    /// mapping releases its reference.
    retired: BTreeMap<(PageKey, u64, u64), CachedPage>,
    clock: u64,
    next_generation: u64,
    hits: u64,
    misses: u64,
    evictions: u64,
    invalidations: u64,
    prefetch_pages: u64,
    prefetch_loads: u64,
    prefetch_hits: u64,
    prefetch_skips: u64,
}

static PAGE_CACHE: Lazy<Mutex<PageCache>> = Lazy::new(|| {
    Mutex::new(PageCache {
        pages: BTreeMap::new(),
        retired: BTreeMap::new(),
        clock: 0,
        next_generation: 1,
        hits: 0,
        misses: 0,
        evictions: 0,
        invalidations: 0,
        prefetch_pages: 0,
        prefetch_loads: 0,
        prefetch_hits: 0,
        prefetch_skips: 0,
    })
});

/// Set while the domain is being replaced. New page lookups fail instead of
/// pinning a frame that the old domain is about to free.
static REPLACING: AtomicBool = AtomicBool::new(false);

/// Return the kernel virtual address of `page_idx` and its generation,
/// loading it if necessary.
///
/// The returned page is pinned; the caller must call [`put`] with `key`,
/// `page_idx` and the returned generation when it releases its reference. The
/// cache keeps the owning `FrameTracker`.
pub fn get_or_load(key: PageKey, page_idx: u64, file: &dyn File) -> AlienResult<(usize, u64)> {
    loop {
        let mut cache = PAGE_CACHE.lock();
        // Re-check under the cache lock: `prepare_replace` sets the flag while
        // holding the same lock, so a lookup either observes the flag or has
        // already pinned a page that `prepare_replace` will see.
        if REPLACING.load(Ordering::SeqCst) {
            return Err(AlienError::EBUSY);
        }
        cache.clock += 1;
        let now = cache.clock;

        let state = cache.pages.get(&(key, page_idx)).map(|page| page.state);
        match state {
            Some(PageState::Ready) => {
                let page = cache.pages.get_mut(&(key, page_idx)).ok_or(AlienError::EIO)?;
                page.map_refs += 1;
                page.last_used = now;
                let kva = page
                    .frame
                    .as_ref()
                    .ok_or(AlienError::EIO)?
                    .start_virt_addr()
                    .as_usize();
                let generation = page.generation;
                cache.hits += 1;
                return Ok((kva, generation));
            }
            Some(PageState::Failed) => {
                // A failed load is retried by the next caller instead of
                // poisoning the page forever.
                cache.pages.remove(&(key, page_idx));
                continue;
            }
            Some(PageState::Loading) => {
                // Another task is filling this page. Sleep until it finishes
                // and then re-check the state.
                let tid = basic::current_tid()?.ok_or(AlienError::EINVAL)?;
                let page = cache.pages.get_mut(&(key, page_idx)).ok_or(AlienError::EIO)?;
                page.waiters.push(tid);
                drop(cache);
                basic::wait_now()?;
            }
            None => {
                evict_one(&mut cache);
                cache.misses += 1;
                let generation = cache.next_generation;
                cache.next_generation = cache.next_generation.wrapping_add(1).max(1);
                cache.pages.insert(
                    (key, page_idx),
                    CachedPage {
                        state: PageState::Loading,
                        frame: None,
                        waiters: Vec::new(),
                        map_refs: 0,
                        last_used: now,
                        invalidated: false,
                        generation,
                    },
                );
                drop(cache);

                let loaded = load_page(page_idx, file);

                let mut cache = PAGE_CACHE.lock();
                let Some(page) = cache.pages.get_mut(&(key, page_idx)) else {
                    // The entry can only disappear if a loader raced with
                    // removal; returning EIO is safer than panicking.
                    drop(cache);
                    return Err(AlienError::EIO);
                };
                match loaded {
                    Ok(frame) => {
                        if page.invalidated {
                            // An invalidate arrived while we were reading.
                            // Do not publish the stale frame; wake the waiters
                            // and retry with the current file contents.
                            let waiters = core::mem::take(&mut page.waiters);
                            cache.pages.remove(&(key, page_idx));
                            drop(cache);
                            wake_all(&waiters);
                            continue;
                        }
                        let kva = frame.start_virt_addr().as_usize();
                        page.frame = Some(frame);
                        page.state = PageState::Ready;
                        page.map_refs = 1;
                        page.last_used = now;
                        let waiters = core::mem::take(&mut page.waiters);
                        drop(cache);
                        wake_all(&waiters);
                        return Ok((kva, generation));
                    }
                    Err(err) => {
                        page.state = PageState::Failed;
                        let waiters = core::mem::take(&mut page.waiters);
                        drop(cache);
                        wake_all(&waiters);
                        return Err(err);
                    }
                }
            }
        }
    }
}

/// Release one reference obtained from [`get_or_load`].
///
/// A retired page is freed once its last mapping goes away. A stale
/// generation is ignored, which keeps an old mapping from decrementing a newer
/// page that reused the same file offset.
pub fn put(key: PageKey, page_idx: u64, generation: u64) {
    let mut cache = PAGE_CACHE.lock();
    if let Some(page) = cache.pages.get_mut(&(key, page_idx)) {
        if page.generation == generation {
            page.map_refs = page.map_refs.saturating_sub(1);
            return;
        }
    }
    let retired_key = (key, page_idx, generation);
    if let Some(page) = cache.retired.get_mut(&retired_key) {
        page.map_refs = page.map_refs.saturating_sub(1);
        if page.map_refs == 0 {
            cache.retired.remove(&retired_key);
        }
    }
}

/// Drop cached pages in `[offset, offset + len)`.
///
/// Unmapped pages are removed immediately. A mapped page is retired: it leaves
/// the keyed map so later reads see the new file contents, while its frame
/// stays alive until the last mapping releases it.
pub fn invalidate(key: PageKey, offset: u64, len: usize) {
    if len == 0 {
        return;
    }
    let page_size = FRAME_SIZE as u64;
    let start = offset / page_size;
    let end = (offset.saturating_add(len as u64).saturating_add(page_size - 1)) / page_size;
    let mut cache = PAGE_CACHE.lock();
    let targets: Vec<_> = cache
        .pages
        .keys()
        .filter(|(k, idx)| *k == key && *idx >= start && *idx < end)
        .cloned()
        .collect();
    let mut invalidated = 0;
    for target in targets {
        let Some(page) = cache.pages.get_mut(&target) else {
            continue;
        };
        if page.state == PageState::Loading {
            // A loader is in flight. Mark it so the result is discarded, and
            // keep the entry (and its waiters) alive.
            page.invalidated = true;
            invalidated += 1;
            continue;
        }
        if page.map_refs > 0 {
            let page = cache.pages.remove(&target).expect("page just inspected");
            cache.retired.insert((target.0, target.1, page.generation), page);
        } else {
            cache.pages.remove(&target);
        }
        invalidated += 1;
    }
    cache.invalidations += invalidated;
}

/// Drop every page of `key`, retiring the ones a task still maps.
pub fn invalidate_all(key: PageKey) {
    let mut cache = PAGE_CACHE.lock();
    let targets: Vec<_> = cache
        .pages
        .keys()
        .filter(|(k, _)| *k == key)
        .cloned()
        .collect();
    let mut invalidated = 0;
    for target in targets {
        let Some(page) = cache.pages.get_mut(&target) else {
            continue;
        };
        if page.state == PageState::Loading {
            page.invalidated = true;
            invalidated += 1;
            continue;
        }
        if page.map_refs > 0 {
            let page = cache.pages.remove(&target).expect("page just inspected");
            cache.retired.insert((target.0, target.1, page.generation), page);
        } else {
            cache.pages.remove(&target);
        }
        invalidated += 1;
    }
    cache.invalidations += invalidated;
}

/// Fill pages in `[offset, offset + len)` without keeping any reference.
///
/// Returns the number of pages actually loaded. Pages already ready count as
/// prefetch hits; pages currently loading or failed are skipped.
pub fn prefetch(
    key: PageKey,
    offset: u64,
    len: usize,
    file: &dyn File,
) -> AlienResult<usize> {
    if len == 0 {
        return Ok(0);
    }
    let size = file.get_attr()?.st_size;
    if offset >= size {
        return Ok(0);
    }
    let len = min(len as u64, size - offset) as usize;
    let page_size = FRAME_SIZE as u64;
    let start = offset / page_size;
    let end = min(
        (offset + len as u64 + page_size - 1) / page_size,
        start + MAX_PREFETCH_PAGES,
    );

    let mut loaded = 0;
    for page_idx in start..end {
        let load = {
            let mut cache = PAGE_CACHE.lock();
            if REPLACING.load(Ordering::SeqCst) {
                return Err(AlienError::EBUSY);
            }
            cache.clock += 1;
            let now = cache.clock;
            cache.prefetch_pages += 1;
            let state = cache.pages.get(&(key, page_idx)).map(|page| page.state);
            match state {
                Some(PageState::Ready) => {
                    if let Some(page) = cache.pages.get_mut(&(key, page_idx)) {
                        page.last_used = now;
                    }
                    cache.prefetch_hits += 1;
                    false
                }
                Some(PageState::Loading) => {
                    cache.prefetch_skips += 1;
                    false
                }
                _ => true,
            }
        };
        if !load {
            continue;
        }
        match get_or_load(key, page_idx, file) {
            Ok((_, generation)) => {
                put(key, page_idx, generation);
                loaded += 1;
                PAGE_CACHE.lock().prefetch_loads += 1;
            }
            Err(_) => {
                PAGE_CACHE.lock().prefetch_skips += 1;
            }
        }
    }
    Ok(loaded)
}

/// Snapshot of the cache counters.
pub fn stats() -> PageCacheStats {
    let cache = PAGE_CACHE.lock();
    let pages = (cache.pages.len() + cache.retired.len()) as u64;
    let mapped = cache
        .pages
        .values()
        .chain(cache.retired.values())
        .filter(|page| page.map_refs > 0)
        .count() as u64;
    let loading = cache
        .pages
        .values()
        .filter(|page| page.state == PageState::Loading)
        .count() as u64;
    let resident = cache
        .pages
        .values()
        .chain(cache.retired.values())
        .filter(|page| page.frame.is_some())
        .count() as u64;
    PageCacheStats {
        pages,
        mapped,
        loading,
        hits: cache.hits,
        misses: cache.misses,
        evictions: cache.evictions,
        invalidations: cache.invalidations,
        prefetch_pages: cache.prefetch_pages,
        prefetch_loads: cache.prefetch_loads,
        prefetch_hits: cache.prefetch_hits,
        prefetch_skips: cache.prefetch_skips,
        resident_bytes: resident.saturating_mul(FRAME_SIZE as u64),
    }
}

/// Refuse a domain replacement while a frame is mapped or still loading.
///
/// The caller (the kernel) is about to free every frame owned by this domain.
/// Setting `REPLACING` first and checking under the cache lock closes the race
/// with a lookup that has not pinned its page yet.
pub fn prepare_replace() -> AlienResult<()> {
    let mut cache = PAGE_CACHE.lock();
    let busy = cache
        .pages
        .values()
        .chain(cache.retired.values())
        .any(|page| page.map_refs > 0)
        || cache
            .pages
            .values()
            .any(|page| page.state == PageState::Loading);
    if busy {
        drop(cache);
        return Err(AlienError::EBUSY);
    }
    REPLACING.store(true, Ordering::SeqCst);
    Ok(())
}

/// Allow page lookups again after an aborted replacement.
pub fn cancel_replace() {
    REPLACING.store(false, Ordering::SeqCst);
}

fn load_page(page_idx: u64, file: &dyn File) -> AlienResult<FrameTracker> {
    let offset = page_idx
        .checked_mul(FRAME_SIZE as u64)
        .ok_or(AlienError::EINVAL)?;
    let buf = DVec::<u8>::new_uninit(FRAME_SIZE);
    let (buf, n) = file.read_page(offset, buf)?;
    let n = min(n, FRAME_SIZE);

    let frame = FrameTracker::new(1);
    frame.clear();
    frame.as_mut_slice_with::<u8>(0)[..n].copy_from_slice(&buf.as_slice()[..n]);
    Ok(frame)
}

fn wake_all(waiters: &[usize]) {
    for tid in waiters {
        let _ = basic::wake_up_wait_task(*tid);
    }
}

fn evict_one(cache: &mut PageCache) {
    if cache.pages.len() < MAX_CACHED_PAGES {
        return;
    }
    // Failed entries occupy a slot but hold no frame; drop one first so a
    // transient I/O error cannot pin the cache forever.
    let failed = cache
        .pages
        .iter()
        .find(|(_, page)| page.state == PageState::Failed && page.map_refs == 0)
        .map(|(key, _)| *key);
    if let Some(key) = failed {
        cache.pages.remove(&key);
        cache.evictions += 1;
        return;
    }
    let victim = cache
        .pages
        .iter()
        .filter(|(_, page)| page.state == PageState::Ready && page.map_refs == 0)
        .min_by_key(|(_, page)| page.last_used)
        .map(|(key, _)| *key);
    if let Some(key) = victim {
        cache.pages.remove(&key);
        cache.evictions += 1;
    }
}
