#![no_std]
#![forbid(unsafe_code)]
mod frame;
extern crate alloc;
use alloc::{boxed::Box, sync::Arc, vec::Vec};
use core::{cmp::min, fmt::Debug, num::NonZeroUsize};

use basic::{
    config::FRAME_SIZE,
    sync::{Mutex, Once, OnceGet},
    AlienError, AlienResult,
};
use interface::{
    define_unwind_for_CacheBlkDeviceDomain, Basic, CacheBlkDeviceDomain, DeviceBase, DomainType,
    ShadowBlockDomain,
};
use log::info;
use lru::LruCache;
use shared_heap::{DBox, DVec};

struct PageCache(Vec<DVec<u8>>);

impl PageCache {
    pub fn get(&self, index: usize) -> &DVec<u8> {
        &self.0[index]
    }

    pub fn copy_to(&self, offset: usize, buf: &mut [u8]) {
        let mut count = 0;
        let start_slice = offset / 512;
        let mut start_offset = offset % 512;
        let mut index = start_slice;
        while count < buf.len() {
            let copy_len = min(512 - start_offset, buf.len() - count);
            buf[count..count + copy_len]
                .copy_from_slice(&self.0[index].as_slice()[start_offset..start_offset + copy_len]);
            count += copy_len;
            start_offset = 0;
            index += 1;
        }
    }

    pub fn copy_from(&mut self, offset: usize, buf: &[u8]) {
        let mut count = 0;
        let start_slice = offset / 512;
        let mut start_offset = offset % 512;
        let mut index = start_slice;
        while count < buf.len() {
            let copy_len = min(512 - start_offset, buf.len() - count);
            self.0[index].as_mut_slice()[start_offset..start_offset + copy_len]
                .copy_from_slice(&buf[count..count + copy_len]);
            count += copy_len;
            start_offset = 0;
            index += 1;
        }
    }
}

pub struct GenericBlockDevice {
    cache: Mutex<LruCache<usize, PageCache>>,
    dirty: Mutex<Vec<usize>>,
    blk: Once<Arc<dyn ShadowBlockDomain>>,
}

impl Debug for GenericBlockDevice {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("GenericBlockDevice").finish()
    }
}

impl GenericBlockDevice {
    pub fn new(max_cache_frames: usize) -> Self {
        Self {
            cache: Mutex::new(LruCache::new(NonZeroUsize::new(max_cache_frames).unwrap())),
            dirty: Mutex::new(Vec::new()),
            blk: Once::new(),
        }
    }

    fn mark_dirty(&self, page_id: usize) {
        let mut dirty = self.dirty.lock();
        if !dirty.contains(&page_id) {
            dirty.push(page_id);
        }
    }

    fn clear_dirty(&self, page_id: usize) {
        self.dirty.lock().retain(|&id| id != page_id);
    }

    fn is_dirty(&self, page_id: usize) -> bool {
        self.dirty.lock().iter().any(|&id| id == page_id)
    }

    fn check_range(&self, offset: u64, len: usize) -> AlienResult<()> {
        let capacity = self.blk.get_must().get_capacity()?;
        let end = offset.checked_add(len as u64).ok_or(AlienError::EINVAL)?;
        if end > capacity.saturating_mul(512) {
            return Err(AlienError::EINVAL);
        }
        Ok(())
    }

    fn write_page(&self, page_id: usize, page: &PageCache) -> AlienResult<()> {
        let device = self.blk.get_must();
        let start_block = page_id * FRAME_SIZE / 512;
        let end_block = start_block + FRAME_SIZE / 512;
        for i in start_block..end_block {
            let tmp_buf = page.get(i - start_block);
            device.write_block(i as u32, tmp_buf)?;
        }
        Ok(())
    }

    fn read_page_raw(&self, page_id: usize) -> AlienResult<PageCache> {
        let device = self.blk.get_must();
        let start_block = page_id * FRAME_SIZE / 512;
        let end_block = start_block + FRAME_SIZE / 512;
        let mut cache = Vec::with_capacity(end_block - start_block);
        for i in start_block..end_block {
            let cache_slice = DVec::new_uninit(512);
            let cache_slice = device.read_block(i as u32, cache_slice)?;
            cache.push(cache_slice);
        }
        Ok(PageCache(cache))
    }

    fn check(&self, page_id: usize) -> AlienResult<()> {
        let mut cache_lock = self.cache.lock();
        if cache_lock.contains(&page_id) {
            return Ok(());
        }

        let cache = self.read_page_raw(page_id)?;

        if cache_lock.len() == cache_lock.cap().get() {
            if let Some((victim, _)) = cache_lock.peek_lru() {
                let victim = *victim;
                if self.is_dirty(victim) {
                    {
                        let old_cache = cache_lock.get(&victim).unwrap();
                        self.write_page(victim, old_cache)?;
                    }
                    self.clear_dirty(victim);
                }
                cache_lock.pop_lru();
            }
        }

        cache_lock.push(page_id, cache);
        Ok(())
    }
}

impl Basic for GenericBlockDevice {
    fn domain_id(&self) -> u64 {
        shared_heap::domain_id()
    }
}

impl DeviceBase for GenericBlockDevice {
    fn handle_irq(&self) -> AlienResult<()> {
        self.blk.get_must().handle_irq()
    }
}

impl CacheBlkDeviceDomain for GenericBlockDevice {
    fn init(&self, blk_domain_name: &str) -> AlienResult<()> {
        let blk = basic::get_domain(blk_domain_name).unwrap();
        match blk {
            DomainType::ShadowBlockDomain(blk) => {
                info!(
                    "max_cache_frames: {}, blk size: {}MB",
                    MAX_BLOCK_CACHE_FRAMES,
                    blk.get_capacity().unwrap() / (1024 * 1024)
                );
                self.blk.call_once(|| blk);
                Ok(())
            }
            _ => {
                panic!("blk domain not found");
            }
        }
    }

    fn read(&self, offset: u64, mut buf: DVec<u8>) -> AlienResult<DVec<u8>> {
        let mut page_id = offset as usize / FRAME_SIZE;
        let mut offset = offset as usize % FRAME_SIZE;
        let len = buf.len();
        let mut count = 0;
        while count < len {
            self.check(page_id)?;
            let mut cache_lock = self.cache.lock();
            let cache = cache_lock.get(&page_id).ok_or(AlienError::EIO)?;
            let copy_len = min(FRAME_SIZE - offset, len - count);
            cache.copy_to(offset, &mut buf.as_mut_slice()[count..count + copy_len]);
            count += copy_len;
            offset = 0;
            page_id += 1;
        }
        Ok(buf)
    }

    fn read_uncached(&self, offset: u64, mut buf: DVec<u8>) -> AlienResult<DVec<u8>> {
        let mut page_id = offset as usize / FRAME_SIZE;
        let mut page_offset = offset as usize % FRAME_SIZE;
        let len = buf.len();
        let mut count = 0;
        while count < len {
            let copy_len = min(FRAME_SIZE - page_offset, len - count);

            // Serve from the block cache when the page is already there so a
            // dirty page is never bypassed. On a miss, read directly from the
            // device and do not insert: the caller (the VFS file page cache)
            // keeps the only copy of file data.
            let hit = {
                let mut cache = self.cache.lock();
                if let Some(page) = cache.get(&page_id) {
                    page.copy_to(
                        page_offset,
                        &mut buf.as_mut_slice()[count..count + copy_len],
                    );
                    true
                } else {
                    false
                }
            };
            if !hit {
                let page = self.read_page_raw(page_id)?;
                page.copy_to(
                    page_offset,
                    &mut buf.as_mut_slice()[count..count + copy_len],
                );
            }

            count += copy_len;
            page_offset = 0;
            page_id += 1;
        }
        Ok(buf)
    }

    fn write(&self, offset: u64, buf: &DVec<u8>) -> AlienResult<usize> {
        self.check_range(offset, buf.len())?;
        let mut page_id = offset as usize / FRAME_SIZE;
        let mut offset = offset as usize % FRAME_SIZE;
        let len = buf.len();
        let mut count = 0;
        while count < len {
            self.check(page_id)?;
            let copy_len = min(FRAME_SIZE - offset, len - count);
            {
                let mut cache_lock = self.cache.lock();
                let cache = cache_lock.get_mut(&page_id).ok_or(AlienError::EIO)?;
                cache.copy_from(offset, &buf.as_slice()[count..count + copy_len]);
            }
            self.mark_dirty(page_id);
            count += copy_len;
            offset = (offset + copy_len) % FRAME_SIZE;
            page_id += 1;
        }
        Ok(buf.len())
    }

    fn get_capacity(&self) -> AlienResult<u64> {
        self.blk.get_must().get_capacity()
    }

    fn flush(&self) -> AlienResult<()> {
        let dirty_pages = {
            let dirty = self.dirty.lock();
            dirty.as_slice().to_vec()
        };
        for page_id in dirty_pages {
            {
                let mut cache_lock = self.cache.lock();
                if let Some(page) = cache_lock.get(&page_id) {
                    self.write_page(page_id, page)?;
                }
            }
            self.clear_dirty(page_id);
        }
        self.blk.get_must().flush()
    }
}

pub const MAX_BLOCK_CACHE_FRAMES: usize = 1024 * 4 * 4;

define_unwind_for_CacheBlkDeviceDomain!(GenericBlockDevice);

pub fn main() -> Box<dyn CacheBlkDeviceDomain> {
    Box::new(UnwindWrap::new(GenericBlockDevice::new(
        MAX_BLOCK_CACHE_FRAMES,
    )))
}

// pub use frame::main;
