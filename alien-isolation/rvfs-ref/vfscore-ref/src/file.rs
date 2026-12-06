use downcast_rs::{impl_downcast, DowncastSync};
use shared_heap::DVec;

use crate::{
    error::VfsError,
    utils::{VfsDirEntry, VfsPollEvents},
    VfsResult,
};

pub trait VfsFile: Send + Sync + DowncastSync {
    fn read_at(&self, _offset: u64, _buf: DVec<u8>) -> VfsResult<(DVec<u8>, usize)> {
        Err(VfsError::NoSys)
    }
    /// Whether the VFS page cache may keep this file's data.
    ///
    /// Pseudo filesystems with dynamic contents override this to `false`.
    fn page_cacheable(&self) -> bool {
        true
    }
    /// Read one page for the VFS page cache.
    ///
    /// The default implementation falls back to `read_at`, which is correct for
    /// every filesystem. Filesystems that can fill a page more efficiently
    /// override this.
    fn read_page(&self, offset: u64, buf: DVec<u8>) -> VfsResult<(DVec<u8>, usize)> {
        self.read_at(offset, buf)
    }
    /// Read without populating any lower-level data cache.
    ///
    /// Used by filesystems that own the page cache and do not want a second
    /// copy in the block cache. The default implementation falls back to
    /// `read_at`.
    fn read_uncached(&self, offset: u64, buf: DVec<u8>) -> VfsResult<(DVec<u8>, usize)> {
        self.read_at(offset, buf)
    }
    fn write_at(&self, _offset: u64, _buf: &DVec<u8>) -> VfsResult<usize> {
        Err(VfsError::NoSys)
    }
    /// Read directory entries. This is called by the getdents(2) system call.
    ///
    /// For every call, this function will return an valid entry, or an error. If
    /// it read to the end of directory, it will return an empty entry.
    fn readdir(&self, _start_index: usize) -> VfsResult<Option<VfsDirEntry>> {
        Err(VfsError::NoSys)
    }
    fn poll(&self, event: VfsPollEvents) -> VfsResult<VfsPollEvents> {
        let mut res = VfsPollEvents::empty();
        if event.contains(VfsPollEvents::IN) {
            res |= VfsPollEvents::IN;
        }
        if event.contains(VfsPollEvents::OUT) {
            res |= VfsPollEvents::OUT;
        }
        Ok(res)
    }
    fn ioctl(&self, _cmd: u32, _arg: usize) -> VfsResult<usize> {
        Err(VfsError::NoSys)
    }
    /// Called by the close(2) system call to flush a file
    fn flush(&self) -> VfsResult<()> {
        Ok(())
    }
    /// Called by the fsync(2) system call.
    fn fsync(&self) -> VfsResult<()> {
        Ok(())
    }
}

impl_downcast!(sync VfsFile);
