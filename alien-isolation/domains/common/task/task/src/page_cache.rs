//! Page cache for file-backed mappings.
//!
//! Pages are keyed by `(inode, page index)`. A page is loaded at most once:
//! concurrent faults wait on the `Loading` entry and are woken when the frame
//! becomes `Ready`. Mapped pages are pinned (`map_count > 0`) and are not
//! evicted; unmapped pages are evicted in least-recently-used order once the
//! cache exceeds its budget.
//!
//! This cache sits in the task domain because that is where address spaces and
//! physical frames live. The block-device cache in `cache_blk` remains below
//! it and still absorbs sector-level reads.

use alloc::{collections::BTreeMap, vec::Vec};
use core::cmp::min;

use basic::{
    config::FRAME_SIZE,
    sync::Mutex,
    vm::frame::FrameTracker,
    AlienError, AlienResult,
};
use interface::InodeID;
use memory_addr::PhysAddr;
use ptable::PhysPage;
use shared_heap::DVec;
use spin::Lazy;

use crate::vfs_shim::ShimFile;

/// 8192 pages, i.e. 32 MiB. Kept private to the cache; weights that are
/// actually mapped stay resident regardless of this budget.
const MAX_CACHED_PAGES: usize = 8192;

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
    /// Number of user mappings that reference this frame.
    map_count: usize,
    last_used: u64,
}

struct PageCache {
    pages: BTreeMap<(InodeID, u64), CachedPage>,
    clock: u64,
}

static PAGE_CACHE: Lazy<Mutex<PageCache>> = Lazy::new(|| {
    Mutex::new(PageCache {
        pages: BTreeMap::new(),
        clock: 0,
    })
});

/// Return the physical address of the page, loading it if necessary.
///
/// The returned page is pinned in the cache. The caller must map it with a
/// non-owning frame (`FrameTracker::from_phy_range`); the cache keeps the
/// owning `FrameTracker`.
pub fn get_or_load(inode: InodeID, page_idx: u64, file: &ShimFile) -> AlienResult<usize> {
    loop {
        let mut cache = PAGE_CACHE.lock();
        cache.clock += 1;
        let now = cache.clock;

        match cache.pages.get_mut(&(inode, page_idx)) {
            Some(page) if page.state == PageState::Ready => {
                page.map_count += 1;
                page.last_used = now;
                let pa = page
                    .frame
                    .as_ref()
                    .ok_or(AlienError::EIO)?
                    .start_phy_addr()
                    .as_usize();
                return Ok(pa);
            }
            Some(page) if page.state == PageState::Failed => return Err(AlienError::EIO),
            Some(page) => {
                // Another task is loading this page. Sleep until it finishes,
                // then re-check the state.
                let tid = basic::current_tid()?.ok_or(AlienError::EINVAL)?;
                page.waiters.push(tid);
                drop(cache);
                basic::wait_now()?;
            }
            None => {
                evict_one(&mut cache);
                cache.pages.insert(
                    (inode, page_idx),
                    CachedPage {
                        state: PageState::Loading,
                        frame: None,
                        waiters: Vec::new(),
                        map_count: 0,
                        last_used: now,
                    },
                );
                drop(cache);

                let loaded = load_page(page_idx, file);

                let mut cache = PAGE_CACHE.lock();
                let page = cache.pages.get_mut(&(inode, page_idx)).unwrap();
                match loaded {
                    Ok(frame) => {
                        let pa = frame.start_phy_addr().as_usize();
                        page.frame = Some(frame);
                        page.state = PageState::Ready;
                        page.map_count = 1;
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

/// A mapping reference to a cached page.
///
/// The cache owns the frame; this object borrows it for the lifetime of the
/// `VmArea`. Dropping it releases the mapping reference, which covers both
/// `munmap` and address-space teardown at process exit.
#[derive(Debug)]
pub struct CachedPageRef {
    frame: FrameTracker,
    inode: InodeID,
    page_idx: u64,
}

impl CachedPageRef {
    pub fn new(pa: usize, inode: InodeID, page_idx: u64) -> Self {
        Self {
            frame: FrameTracker::from_phy_range(pa..pa + FRAME_SIZE),
            inode,
            page_idx,
        }
    }
}

impl PhysPage for CachedPageRef {
    fn phys_addr(&self) -> PhysAddr {
        self.frame.start_phy_addr()
    }

    fn as_bytes(&self) -> &[u8] {
        self.frame.as_slice_with(0)
    }

    fn as_mut_bytes(&mut self) -> &mut [u8] {
        self.frame.as_mut_slice_with(0)
    }

    fn read_value_atomic(&self, offset: usize) -> usize {
        self.frame.read_value_atomic(offset)
    }

    fn write_value_atomic(&mut self, offset: usize, value: usize) {
        self.frame.write_value_atomic(offset, value);
    }
}

impl Drop for CachedPageRef {
    fn drop(&mut self) {
        let mut cache = PAGE_CACHE.lock();
        if let Some(page) = cache.pages.get_mut(&(self.inode, self.page_idx)) {
            page.map_count = page.map_count.saturating_sub(1);
        }
    }
}

fn load_page(page_idx: u64, file: &ShimFile) -> AlienResult<FrameTracker> {
    let offset = page_idx
        .checked_mul(FRAME_SIZE as u64)
        .ok_or(AlienError::EINVAL)?;
    let buf = DVec::<u8>::new_uninit(FRAME_SIZE);
    let (buf, n) = file.read_at(offset, buf)?;
    let n = min(n, FRAME_SIZE);

    let mut frame = FrameTracker::new(1);
    let bytes: &mut [u8] = frame.as_mut_slice_with(0);
    bytes.fill(0);
    bytes[..n].copy_from_slice(&buf.as_slice()[..n]);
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
    let victim = cache
        .pages
        .iter()
        .filter(|(_, page)| page.state == PageState::Ready && page.map_count == 0)
        .min_by_key(|(_, page)| page.last_used)
        .map(|(key, _)| *key);
    if let Some(key) = victim {
        cache.pages.remove(&key);
    }
}
