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

use alloc::{collections::BTreeMap, vec::Vec};
use core::cmp::min;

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
}

struct PageCache {
    pages: BTreeMap<(PageKey, u64), CachedPage>,
    clock: u64,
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
        clock: 0,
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

/// Return the physical address of `page_idx`, loading it if necessary.
///
/// The returned page is pinned; the caller must call [`put`] when it releases
/// its reference. The cache keeps the owning `FrameTracker`.
pub fn get_or_load(key: PageKey, page_idx: u64, file: &dyn File) -> AlienResult<usize> {
    loop {
        let mut cache = PAGE_CACHE.lock();
        cache.clock += 1;
        let now = cache.clock;

        let state = cache.pages.get(&(key, page_idx)).map(|page| page.state);
        match state {
            Some(PageState::Ready) => {
                let page = cache.pages.get_mut(&(key, page_idx)).unwrap();
                page.map_refs += 1;
                page.last_used = now;
                let pa = page
                    .frame
                    .as_ref()
                    .ok_or(AlienError::EIO)?
                    .start_phy_addr()
                    .as_usize();
                cache.hits += 1;
                return Ok(pa);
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
                let page = cache.pages.get_mut(&(key, page_idx)).unwrap();
                page.waiters.push(tid);
                drop(cache);
                basic::wait_now()?;
            }
            None => {
                evict_one(&mut cache);
                cache.misses += 1;
                cache.pages.insert(
                    (key, page_idx),
                    CachedPage {
                        state: PageState::Loading,
                        frame: None,
                        waiters: Vec::new(),
                        map_refs: 0,
                        last_used: now,
                        invalidated: false,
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
                        let pa = frame.start_phy_addr().as_usize();
                        page.frame = Some(frame);
                        page.state = PageState::Ready;
                        page.map_refs = 1;
                        page.last_used = now;
                        let waiters = core::mem::take(&mut page.waiters);
                        drop(cache);
                        wake_all(&waiters);
                        return Ok(pa);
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
pub fn put(key: PageKey, page_idx: u64) {
    let mut cache = PAGE_CACHE.lock();
    if let Some(page) = cache.pages.get_mut(&(key, page_idx)) {
        page.map_refs = page.map_refs.saturating_sub(1);
    }
}

/// Drop cached pages in `[offset, offset + len)` that nobody maps.
///
/// Mapped pages are left in place: phase one only supports read-only mmap, so
/// a write cannot change data that a mapping observes. When writable mappings
/// land, this must invalidate mapped pages through their `generation`.
pub fn invalidate(key: PageKey, offset: u64, len: usize) {
    if len == 0 {
        return;
    }
    let page_size = FRAME_SIZE as u64;
    let start = offset / page_size;
    let end = (offset.saturating_add(len as u64).saturating_add(page_size - 1)) / page_size;
    let mut cache = PAGE_CACHE.lock();
    let mut invalidated = 0;
    cache.pages.retain(|(k, idx), page| {
        if !(*k == key && *idx >= start && *idx < end) || page.map_refs > 0 {
            return true;
        }
        if page.state == PageState::Loading {
            // A loader is in flight. Mark it so the result is discarded, and
            // keep the entry (and its waiters) alive.
            page.invalidated = true;
            invalidated += 1;
            return true;
        }
        invalidated += 1;
        false
    });
    cache.invalidations += invalidated;
}

/// Drop every unmapped page of `key`.
pub fn invalidate_all(key: PageKey) {
    let mut cache = PAGE_CACHE.lock();
    let mut invalidated = 0;
    cache.pages.retain(|(k, _), page| {
        if *k != key || page.map_refs > 0 {
            return true;
        }
        if page.state == PageState::Loading {
            page.invalidated = true;
            invalidated += 1;
            return true;
        }
        invalidated += 1;
        false
    });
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
            Ok(_) => {
                put(key, page_idx);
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
    let pages = cache.pages.len() as u64;
    let mapped = cache
        .pages
        .values()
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
