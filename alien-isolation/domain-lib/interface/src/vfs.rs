use downcast_rs::{impl_downcast, DowncastSync};
use gproxy::proxy;
use pconst::{epoll::EpollEvent, io::SeekFrom};
use shared_heap::{DBox, DVec};
use vfscore::utils::{VfsFileStat, VfsNodeType, VfsPollEvents};

use super::{AlienError, AlienResult};
use crate::{Basic, SocketID};
pub type InodeID = u64;
pub const VFS_ROOT_ID: InodeID = 0;
pub const VFS_STDIN_ID: InodeID = 1;
pub const VFS_STDOUT_ID: InodeID = 2;
pub const VFS_STDERR_ID: InodeID = 3;

/// Identity of a file in the VFS page cache.
///
/// `fs` is a hash of the filesystem domain name and `inode` is the inode id
/// inside that filesystem domain. Two different VFS handles for the same file
/// produce the same key, so they share cached pages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct PageKey {
    pub fs: u64,
    pub inode: u64,
}

/// A page frame returned by the VFS page cache.
///
/// `pa` is the machine physical address used to build a user PTE. `kva` is the
/// same frame as seen from the kernel address space and is the address a
/// domain may dereference directly. The two are equal while the kernel uses an
/// identity map, but callers must not assume that.
///
/// The page is owned by the VFS page cache; the caller only maps or copies it
/// and must call `put_page` with `key`, `page_idx` and `generation` when the
/// reference is released. `generation` identifies this particular cached
/// instance, so a write that retires a mapped page cannot be confused with a
/// newer reload of the same file offset.
#[derive(Clone, Copy, Debug)]
pub struct PageInfo {
    pub pa: usize,
    pub kva: usize,
    pub len: usize,
    pub key: PageKey,
    pub generation: u64,
}

/// Counters exposed by the VFS page cache.
#[derive(Clone, Copy, Debug, Default)]
pub struct PageCacheStats {
    /// Number of cached pages, including pages that are still loading.
    pub pages: u64,
    /// Pages with at least one outstanding `get_page` reference.
    pub mapped: u64,
    /// Pages currently being filled.
    pub loading: u64,
    /// `get_page` calls that found a ready page.
    pub hits: u64,
    /// `get_page` calls that had to start a fill.
    pub misses: u64,
    /// Pages dropped by the LRU.
    pub evictions: u64,
    /// Pages dropped by write/truncate invalidation.
    pub invalidations: u64,
    /// Pages requested through `prefetch`.
    pub prefetch_pages: u64,
    /// Prefetch requests that filled a page.
    pub prefetch_loads: u64,
    /// Prefetch requests that found a ready page.
    pub prefetch_hits: u64,
    /// Prefetch requests skipped because the page was loading or failed.
    pub prefetch_skips: u64,
    /// `pages * 4 KiB`.
    pub resident_bytes: u64,
}

pub struct DirEntryWrapper {
    /// ino is an inode number
    pub ino: u64,
    /// type is the file type
    pub ty: VfsNodeType,
    /// filename (null-terminated)
    pub name: [u8; 64],
    pub name_len: usize,
}

impl DirEntryWrapper {
    pub fn new(name: [u8; 64]) -> Self {
        Self {
            ino: 0,
            ty: VfsNodeType::Unknown,
            name,
            name_len: 0,
        }
    }
}
#[proxy(VfsDomainProxy,RwLock,Vec<u8>)]
pub trait VfsDomain: Basic + DowncastSync {
    fn init(&self, initrd: &[u8]) -> AlienResult<()>;
    fn vfs_poll(&self, inode: InodeID, events: VfsPollEvents) -> AlienResult<VfsPollEvents>;
    fn vfs_ioctl(&self, inode: InodeID, cmd: u32, arg: usize) -> AlienResult<usize>;
    fn vfs_open(
        &self,
        root: InodeID,
        path: &DVec<u8>,
        path_len: usize,
        mode: u32,
        open_flags: usize,
    ) -> AlienResult<InodeID>;
    fn vfs_close(&self, inode: InodeID) -> AlienResult<()>;
    fn vfs_getattr(
        &self,
        inode: InodeID,
        attr: DBox<VfsFileStat>,
    ) -> AlienResult<DBox<VfsFileStat>>;
    fn vfs_read_at(
        &self,
        inode: InodeID,
        offset: u64,
        buf: DVec<u8>,
    ) -> AlienResult<(DVec<u8>, usize)>;

    /// Return the cached page containing `page_idx`.
    ///
    /// The page is pinned until the caller releases it with `put_page`.
    fn get_page(&self, _inode: InodeID, _page_idx: u64) -> AlienResult<PageInfo> {
        Err(AlienError::ENOSYS)
    }

    /// Release one reference obtained from `get_page`.
    ///
    /// `generation` must be the value returned in the corresponding
    /// [`PageInfo`]; a page that was invalidated and retired by a write keeps
    /// its own generation until the last mapping releases it.
    fn put_page(&self, _key: PageKey, _page_idx: u64, _generation: u64) -> AlienResult<()> {
        Err(AlienError::ENOSYS)
    }

    /// Check whether this domain can be replaced without losing live state.
    ///
    /// The VFS rejects the update while a file page is mapped, because the
    /// frame is owned by the old domain and would be freed under the mapping.
    /// A domain without a page cache can keep the default `Ok(())`.
    fn prepare_replace(&self) -> AlienResult<()> {
        Ok(())
    }

    /// Undo [`prepare_replace`] if the caller aborts the update.
    fn cancel_replace(&self) -> AlienResult<()> {
        Ok(())
    }

    /// Release any offset gates still owned by `tid`.
    ///
    /// A task that exits while it is inside a VFS read or write must not leave
    /// its per-open-file gate permanently owned.
    fn release_task_offsets(&self, _tid: usize) -> AlienResult<()> {
        Ok(())
    }

    /// Drop unmapped pages of `inode` in `[offset, offset + len)`.
    fn invalidate(&self, _inode: InodeID, _offset: u64, _len: usize) -> AlienResult<()> {
        Err(AlienError::ENOSYS)
    }

    /// Fill pages in `[offset, offset + len)` without creating a user mapping.
    ///
    /// Returns the number of pages actually loaded. This is a hint: already
    /// cached pages are counted as hits, and pages being loaded are skipped.
    fn prefetch(&self, _inode: InodeID, _offset: u64, _len: usize) -> AlienResult<usize> {
        Err(AlienError::ENOSYS)
    }

    /// Snapshot of the page cache counters.
    fn page_cache_stats(&self) -> AlienResult<PageCacheStats> {
        Err(AlienError::ENOSYS)
    }

    fn vfs_read(&self, inode: InodeID, buf: DVec<u8>) -> AlienResult<(DVec<u8>, usize)>;

    fn vfs_write_at(
        &self,
        inode: InodeID,
        offset: u64,
        buf: &DVec<u8>,
        w: usize,
    ) -> AlienResult<usize>;
    fn vfs_write(&self, inode: InodeID, buf: &DVec<u8>, w: usize) -> AlienResult<usize>;
    fn vfs_flush(&self, inode: InodeID) -> AlienResult<()>;
    fn vfs_fsync(&self, inode: InodeID) -> AlienResult<()>;
    fn vfs_lseek(&self, inode: InodeID, seek: SeekFrom) -> AlienResult<u64>;
    fn vfs_inode_type(&self, inode: InodeID) -> AlienResult<VfsNodeType>;
    fn vfs_readdir(&self, inode: InodeID, buf: DVec<u8>) -> AlienResult<(DVec<u8>, usize)>;
    fn vfs_get_path(&self, inode: InodeID, buf: DVec<u8>) -> AlienResult<(DVec<u8>, usize)>;
    /// truncate the file to len
    fn vfs_ftruncate(&self, inode: InodeID, len: u64) -> AlienResult<()>;
    fn vfs_update_atime(&self, inode: InodeID, atime_sec: u64, atime_nano: u64) -> AlienResult<()>;
    fn vfs_update_mtime(&self, inode: InodeID, mtime_sec: u64, mtime_nano: u64) -> AlienResult<()>;
    fn vfs_rename(
        &self,
        old_inode: InodeID,
        new_inode: InodeID,
        old_path: &DVec<u8>,
        old_len: usize,
        new_path: &DVec<u8>,
        new_len: usize,
        fs_info: (InodeID, InodeID),
        flag: u32,
    ) -> AlienResult<()>;
    fn vfs_unlink(
        &self,
        inode: InodeID,
        path: &DVec<u8>,
        path_len: usize,
        flag: u32,
    ) -> AlienResult<()>;
    fn do_fcntl(&self, inode: InodeID, cmd: usize, args: usize) -> AlienResult<isize>;
    fn do_pipe2(&self, flags: usize) -> AlienResult<(InodeID, InodeID)>;
    /// Create a socket and return the inode id
    fn do_socket(&self, socket_id: SocketID) -> AlienResult<InodeID>;
    /// Get the socket id from inode id
    fn socket_id(&self, inode: InodeID) -> AlienResult<SocketID>;
    fn do_poll_create(&self, flags: usize) -> AlienResult<InodeID>;
    fn do_poll_ctl(
        &self,
        inode: InodeID,
        op: u32,
        fd: usize,
        event: DBox<EpollEvent>,
    ) -> AlienResult<()>;
    fn do_eventfd(&self, init_val: u32, flags: u32) -> AlienResult<InodeID>;
}

impl_downcast!(sync VfsDomain);
