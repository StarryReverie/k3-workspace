use alloc::{boxed::Box, vec};
use core::ops::Range;

use basic::{
    config::FRAME_SIZE,
    constants::io::{MMapFlags, MMapType, ProtFlags, MMAP_TYPE_MASK},
    println_color,
    vm::frame::FrameTracker,
    AlienError, AlienResult,
};
use interface::PageKey;
use memory_addr::{align_down_4k, align_up_4k, PhysAddr};
use page_table::MappingFlags;
use ptable::{PhysPage, VmArea, VmAreaType};

use crate::{elf::FrameTrackerWrapper, processor::current_task, resource::MMapRegion};

pub fn do_mmap_device(phy_addr_range: Range<usize>) -> AlienResult<isize> {
    let prot = ProtFlags::PROT_READ | ProtFlags::PROT_WRITE;
    let task = current_task().unwrap();
    let mut mmap = task.mmap.lock();
    let len = phy_addr_range.len();
    let v_range = mmap.alloc(len);
    let region = MMapRegion::new(
        v_range.start,
        len,
        v_range.end - v_range.start,
        prot,
        MMapFlags::MAP_ANONYMOUS,
        None,
        0,
    );
    mmap.add_region(region);
    let start = v_range.start;
    let map_flags = from_prot(prot);
    let mut phy_frames = vec![];
    let mut map_start = phy_addr_range.start;
    for _ in 0..len / FRAME_SIZE {
        let frame = FrameTracker::from_phy_range(map_start..map_start + FRAME_SIZE);
        map_start += FRAME_SIZE;
        phy_frames.push(Box::new(FrameTrackerWrapper(frame)) as Box<dyn PhysPage>);
    }
    let area = VmArea::new(v_range, map_flags, phy_frames);
    task.address_space
        .lock()
        .map(VmAreaType::VmArea(area))
        .unwrap();
    Ok(start as isize)
}

pub fn do_mmap(
    start: usize,
    len: usize,
    prot: u32,
    flags: u32,
    fd: usize,
    offset: usize,
) -> AlienResult<isize> {
    let prot = ProtFlags::from_bits_truncate(prot as _);
    let _ty = MMapType::try_from((flags & MMAP_TYPE_MASK) as u8).map_err(|_| AlienError::EINVAL)?;
    let flags = MMapFlags::from_bits_truncate(flags);

    if start == 0 && flags.contains(MMapFlags::MAP_FIXED) {
        return Err(AlienError::EINVAL);
    }
    let task = current_task().unwrap();
    // if the map in heap, now we ignore it
    if task.heap.lock().contains(start) && task.heap.lock().contains(start + len) {
        return Ok(start as _);
    }
    let fd = if flags.contains(MMapFlags::MAP_ANONYMOUS) {
        None
    } else {
        let file = task.get_file(fd).ok_or(AlienError::EBADF)?; // EBADF
        Some(file)
    };
    let mut start = align_down_4k(start);
    let len = align_up_4k(len);
    let is_file = fd.is_some();
    // The page cache and fault paths address file mappings by page index, so
    // a non-page-aligned offset would silently drop the sub-page part.
    if is_file && offset % FRAME_SIZE != 0 {
        return Err(AlienError::EINVAL);
    }
    // The page cache is read-only in phase one: a writable file mapping would
    // modify a cached frame without dirty tracking or write-back.
    if is_file && prot.contains(ProtFlags::PROT_WRITE) {
        return Err(AlienError::EINVAL);
    }
    let mut mmap = task.mmap.lock();

    let v_range = if prot.contains(ProtFlags::PROT_EXEC) {
        if start > task.heap.lock().start {
            // the mmap region is in heap
            return Err(AlienError::EINVAL);
        }
        if let Some(_region) = mmap.get_region(start) {
            return Err(AlienError::EINVAL);
        }
        if start == 0 {
            start = 0x1000;
        }
        start..start + len
    } else if flags.contains(MMapFlags::MAP_FIXED) {
        if start > task.heap.lock().start {
            error!("mmap fixed address conflict with heap");
            return Err(AlienError::EINVAL);
        }
        // check if the region is already mapped
        if let Some(region) = mmap.get_region(start).cloned() {
            // split the region
            let (left, mut right) = region.split(start);
            // delete the old region
            mmap.remove_region(region.start);
            // add the left region
            mmap.add_region(left);
            if start + len < right.start + right.map_len {
                // slice the right region
                trace!(
                    "again slice the right region:{:#x?}, len:{:#x}",
                    right.start,
                    right.len
                );
                let (mut left, right) = right.split(start + len);
                // add the right region
                mmap.add_region(right);
                // update prot and flags
                left.set_prot(prot);
                left.set_flags(flags);
                left.offset = offset;
                left.fd = fd;
                mmap.add_region(left);
            } else {
                trace!(
                    "directly add the right region:{:#x?}, len:{:#x}",
                    right.start,
                    right.len
                );
                // update prot and flags
                right.set_prot(prot);
                right.set_flags(flags);
                right.offset = offset;
                right.fd = fd;
                mmap.add_region(right);
            }
            return Ok(start as isize);
        }
        start..start + len
    } else {
        mmap.alloc(len)
    };
    let region = MMapRegion::new(
        v_range.start,
        len,
        v_range.end - v_range.start,
        prot,
        flags,
        fd,
        offset,
    );
    // warn!("add mmap region:{:#x?}",region);
    mmap.add_region(region);
    if is_file {
        // File-backed pages are populated lazily by do_load_page_fault. The
        // mapping is read-only for now, so no writable/COW bookkeeping is
        // needed here.
        return Ok(v_range.start as isize);
    }
    let start = v_range.start;
    let map_flags = from_prot(prot); // no V  flag

    let mut phy_frames = vec![];
    for _ in 0..len / FRAME_SIZE {
        let mut frame = FrameTracker::new(1);
        // MAP_ANONYMOUS promises zero-filled pages; frames from the allocator
        // may still contain data from a previous owner.
        frame.clear();
        phy_frames.push(Box::new(FrameTrackerWrapper(frame)) as Box<dyn PhysPage>);
    }
    // println_color!(32,"v_range:{:x?}, map_flags:{:?}",v_range, map_flags);
    let area = VmArea::new(v_range, map_flags, phy_frames);

    task.address_space
        .lock()
        .map(VmAreaType::VmArea(area))
        .unwrap();
    Ok(start as isize)
}

pub fn do_munmap(start: usize, len: usize) -> AlienResult<isize> {
    info!("munmap start:{:#x}, len:{:#x}", start, len);
    let task = current_task().unwrap();
    let mut mmap = task.mmap.lock();
    let x = mmap.get_region(start);
    if x.is_none() {
        return Err(AlienError::EINVAL);
    }
    // now we need make sure the start is equal to the start of the region, and the len is equal to the len of the region
    let region = x.unwrap().clone();
    if region.start != start || len != region.len {
        return Err(AlienError::EINVAL);
    }
    if region.fd.is_some() {
        // File-backed mappings are installed one page at a time, so unmapping
        // the region start is not enough. Each VmArea drop releases its page
        // cache reference.
        for page in (region.start..region.start + region.len).step_by(FRAME_SIZE) {
            if task.address_space.lock().query(page).is_ok() {
                let _ = task.address_space.lock().unmap(page);
            }
        }
    } else {
        task.address_space.lock().unmap(start).unwrap();
    }
    mmap.remove_region(start);
    Ok(0)
}

const MADV_NORMAL: usize = 0;
const MADV_RANDOM: usize = 1;
const MADV_SEQUENTIAL: usize = 2;
const MADV_WILLNEED: usize = 3;
const MADV_DONTNEED: usize = 4;

/// `madvise(2)`.
///
/// `MADV_DONTNEED` unmaps the requested pages from this task and then drops
/// the corresponding page cache entries. The mapping itself stays registered,
/// so a later access faults the page back in from the file.
///
/// `MADV_WILLNEED` fills the file pages into the VFS page cache without
/// creating a user mapping.
///
/// `MADV_NORMAL`, `MADV_RANDOM` and `MADV_SEQUENTIAL` are pure access-pattern
/// hints; ignoring them is a valid implementation and they return success.
/// Every other advice returns `EINVAL` rather than silently succeeding.
pub fn do_madvise(addr: usize, len: usize, advice: usize) -> AlienResult<isize> {
    if len == 0 {
        return Ok(0);
    }
    match advice {
        MADV_DONTNEED => do_madvise_dontneed(addr, len),
        MADV_WILLNEED => do_madvise_willneed(addr, len),
        MADV_NORMAL | MADV_RANDOM | MADV_SEQUENTIAL => Ok(0),
        _ => Err(AlienError::EINVAL),
    }
}

fn do_madvise_dontneed(addr: usize, len: usize) -> AlienResult<isize> {
    if addr % FRAME_SIZE != 0 {
        return Err(AlienError::EINVAL);
    }
    let end = addr.checked_add(len).ok_or(AlienError::EINVAL)?;
    let task = current_task().unwrap();

    let region = {
        let mmap = task.mmap.lock();
        mmap.get_region(addr).cloned()
    }
    .ok_or(AlienError::EINVAL)?;

    if end > region.start + region.len {
        return Err(AlienError::EINVAL);
    }
    let Some(file) = region.fd.clone() else {
        return Err(AlienError::EINVAL);
    };
    let end = align_up_4k(end);

    for page in (addr..end).step_by(FRAME_SIZE) {
        if task.address_space.lock().query(page).is_ok() {
            let _ = task.address_space.lock().unmap(page);
        }
    }

    let file_offset = region.offset as u64 + (addr - region.start) as u64;
    file.invalidate_pages(file_offset, end - addr)?;
    Ok(0)
}

fn do_madvise_willneed(addr: usize, len: usize) -> AlienResult<isize> {
    if addr % FRAME_SIZE != 0 {
        return Err(AlienError::EINVAL);
    }
    let end = addr.checked_add(len).ok_or(AlienError::EINVAL)?;
    let task = current_task().unwrap();

    let region = {
        let mmap = task.mmap.lock();
        mmap.get_region(addr).cloned()
    }
    .ok_or(AlienError::EINVAL)?;

    if end > region.start + region.len {
        return Err(AlienError::EINVAL);
    }
    let Some(file) = region.fd.clone() else {
        // Anonymous memory has no backing file; there is nothing to read
        // ahead. This is a valid no-op hint.
        return Ok(0);
    };
    let end = align_up_4k(end);
    let file_offset = region.offset as u64 + (addr - region.start) as u64;
    file.prefetch(file_offset, end - addr)?;
    Ok(0)
}

pub fn do_mprotect(addr: usize, len: usize, prot: u32) -> AlienResult<isize> {
    let prot = ProtFlags::from_bits_truncate(prot as _);
    let task = current_task().unwrap();
    let mut mmap = task.mmap.lock();
    let region = mmap.get_region_mut(addr).ok_or(AlienError::EINVAL)?;
    if region.fd.is_some() && prot.contains(ProtFlags::PROT_WRITE) {
        return Err(AlienError::EINVAL);
    }
    // no V flag
    let map_flags = from_prot(prot);
    // basic::println_color!(32, "mprotect: region:{:#x?}", region);
    // basic::println_color!(32, "mprotect: addr:{:#x}, len:{:#x}, prot:{:?}, map_flag:{:?}", addr, len, prot,map_flags);
    region.set_prot(prot);
    let addr_start = align_down_4k(addr);
    let addr_end = align_up_4k(addr + len);
    for addr in (addr_start..addr_end).step_by(FRAME_SIZE) {
        // File-backed mappings are populated lazily, so a page may not have a
        // PTE yet. `VmSpace::protect` calls PTE::set_flags, which would make an
        // unused entry present with a stale PPN, so only touch mapped pages.
        // Keep query and protect under one address-space lock so a concurrent
        // unmap cannot invalidate the check.
        let mut address_space = task.address_space.lock();
        if address_space.query(addr).is_ok() {
            let _ = address_space.protect(addr..addr + FRAME_SIZE, map_flags);
        }
    }
    Ok(0)
}

pub fn do_load_page_fault(addr: usize) -> AlienResult<()> {
    log::debug!("load page fault: addr:{:#x}", addr);
    let task = current_task().unwrap();
    let page = align_down_4k(addr);

    // Snapshot the region and release the mmap lock before touching the file
    // system: reading a missing page may sleep, and holding a spin lock across
    // that would stall every other mmap operation in this task.
    let region = {
        let mmap = task.mmap.lock();
        mmap.get_region(addr).cloned()
    }
    .ok_or(AlienError::EINVAL)?;

    let Some(file) = region.fd.clone() else {
        // Anonymous mappings are populated eagerly by do_mmap; the fault only
        // needs to restore the permission the mapping asked for.
        task.address_space
            .lock()
            .protect(page..page + FRAME_SIZE, from_prot(region.prot))
            .map_err(|_| AlienError::EINVAL)?;
        return Ok(());
    };

    if task.address_space.lock().query(page).is_ok() {
        return Ok(());
    }

    let page_idx = (region.offset as u64 + (page - region.start) as u64) / FRAME_SIZE as u64;
    let info = file.get_page(page_idx)?;
    // The VFS page cache owns the frame; this object only holds a mapping
    // reference and releases it when the VmArea is dropped.
    let frame = CachedPageRef::new(info.pa, info.key, page_idx);

    let area = VmArea::new(
        page..page + FRAME_SIZE,
        from_prot(region.prot),
        vec![Box::new(frame)],
    );
    task.address_space
        .lock()
        .map(VmAreaType::VmArea(area))
        .map_err(|_| AlienError::ENOMEM)?;
    Ok(())
}

/// A mapping reference to a page owned by the VFS page cache.
///
/// The VFS owns the frame; this object only borrows it for the lifetime of the
/// `VmArea`. Dropping it releases the reference, which covers both `munmap`
/// and address-space teardown at process exit.
#[derive(Debug)]
struct CachedPageRef {
    frame: FrameTracker,
    key: PageKey,
    page_idx: u64,
}

impl CachedPageRef {
    fn new(pa: usize, key: PageKey, page_idx: u64) -> Self {
        Self {
            frame: FrameTracker::from_phy_range(pa..pa + FRAME_SIZE),
            key,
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
        crate::vfs_shim::put_page(self.key, self.page_idx);
    }
}

fn from_prot(prot_flags: ProtFlags) -> MappingFlags {
    let mut perm = MappingFlags::USER;
    if prot_flags.contains(ProtFlags::PROT_READ) {
        perm |= MappingFlags::READ;
    }
    if prot_flags.contains(ProtFlags::PROT_WRITE) {
        perm |= MappingFlags::WRITE;
    }
    if prot_flags.contains(ProtFlags::PROT_EXEC) {
        perm |= MappingFlags::EXECUTE;
    }
    perm
}
