use alloc::{collections::VecDeque, format, sync::Arc, vec::Vec};
use core::fmt::{Debug, Formatter};

use basic::{
    constants::{
        io::{Dirent64, DirentType, OpenFlags, PollEvents, SeekFrom},
        LinuxErrno,
    },
    sync::Mutex,
    AlienResult,
};
use downcast_rs::{impl_downcast, DowncastSync};
use interface::{InodeID, PageKey};
use shared_heap::DVec;
use storage::CustomStorge;
use vfs_common::meta::KernelFileMeta;
use vfscore::{
    dentry::VfsDentry,
    error::VfsError,
    inode::VfsInode,
    path::VfsPath,
    utils::{VfsFileStat, VfsNodeType, VfsPollEvents},
};

use crate::{shim::FsShimInode, system_root_fs};

#[derive(Debug, Default)]
struct OffsetGateState {
    /// Task currently allowed to perform offset-based I/O.
    owner: Option<usize>,
    waiters: VecDeque<usize>,
}

/// A sleepable turnstile that serializes offset-based operations on one open
/// file description.
///
/// A `Mutex<()>` cannot be held across a file read: the VFS runs in a domain
/// and the read eventually blocks on the filesystem or page cache. The gate
/// keeps only a short critical section around its own state and parks the
/// waiting tasks with `wait_now`, so the file offset is advanced exactly once
/// by the operation that actually performed the I/O.
#[derive(Debug, Default)]
pub struct OffsetGate {
    state: Mutex<OffsetGateState>,
}

pub struct OffsetGuard<'a> {
    gate: &'a OffsetGate,
    held: bool,
}

impl OffsetGate {
    pub(crate) fn enter(&self) -> AlienResult<OffsetGuard<'_>> {
        let Some(tid) = basic::current_tid()? else {
            // Internal VFS callers may run without a task context; there is
            // no shared file offset to protect in that case.
            return Ok(OffsetGuard {
                gate: self,
                held: false,
            });
        };
        let mut queued = false;
        loop {
            {
                let mut state = self.state.lock();
                if state.owner == Some(tid) {
                    return Ok(OffsetGuard {
                        gate: self,
                        held: true,
                    });
                }
                if state.owner.is_none() {
                    state.owner = Some(tid);
                    return Ok(OffsetGuard {
                        gate: self,
                        held: true,
                    });
                }
                if !queued {
                    state.waiters.push_back(tid);
                    queued = true;
                }
            }
            if let Err(err) = basic::wait_now() {
                let mut state = self.state.lock();
                if state.owner == Some(tid) {
                    return Ok(OffsetGuard {
                        gate: self,
                        held: true,
                    });
                }
                state.waiters.retain(|waiter| *waiter != tid);
                return Err(err);
            }
        }
    }

    fn leave(&self) {
        let mut state = self.state.lock();
        state.owner = None;
        while let Some(next) = state.waiters.pop_front() {
            if basic::wake_up_wait_task(next).is_ok() {
                state.owner = Some(next);
                return;
            }
        }
    }

    /// Forget `tid` when its task exits. If it owned the gate, hand it to the
    /// next waiter so the file does not stay locked forever.
    pub(crate) fn release(&self, tid: usize) {
        let mut state = self.state.lock();
        state.waiters.retain(|waiter| *waiter != tid);
        if state.owner != Some(tid) {
            return;
        }
        state.owner = None;
        while let Some(next) = state.waiters.pop_front() {
            if basic::wake_up_wait_task(next).is_ok() {
                state.owner = Some(next);
                return;
            }
        }
    }
}

impl Drop for OffsetGuard<'_> {
    fn drop(&mut self) {
        if self.held {
            self.gate.leave();
        }
    }
}

pub struct KernelFile {
    inode_id: u64,
    meta: KMeta,
    dentry: Arc<dyn VfsDentry>,
    /// Serializes offset-based reads, writes and seeks on this open file.
    /// `dup` shares the same `KernelFile`, so it shares this gate.
    pos_gate: OffsetGate,
}

pub type KMeta = Arc<Mutex<KernelFileMeta>, CustomStorge>;

impl Debug for KernelFile {
    fn fmt(&self, f: &mut Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("KernelFile")
            .field("meta", &self.meta)
            .field("name", &self.dentry.name())
            .finish()
    }
}
impl KernelFile {
    pub fn new(dentry: Arc<dyn VfsDentry>, open_flag: OpenFlags, inode_id: InodeID) -> Self {
        let key = format!("kfile_{}", inode_id);
        let meta = storage::get_or_insert(&key, || {
            let pos = if open_flag.contains(OpenFlags::O_APPEND) {
                dentry.inode().unwrap().get_attr().unwrap().st_size
            } else {
                0
            };
            let inode = dentry
                .inode()
                .unwrap()
                .downcast_arc::<FsShimInode>()
                .map_err(|_| LinuxErrno::EINVAL)
                .unwrap();
            let real_inode_id = inode.inode_id();
            let fs_domain = inode.fs_domain();
            let ident = inode.fs_domain_ident();
            let mut fs_domain_ident = Vec::new_in(CustomStorge);
            fs_domain_ident.extend_from_slice(&ident);
            Mutex::new(KernelFileMeta::new(
                pos,
                open_flag,
                real_inode_id,
                fs_domain,
                fs_domain_ident,
            ))
        });
        Self {
            meta,
            dentry,
            inode_id,
            pos_gate: OffsetGate::default(),
        }
    }

    pub fn from_meta(dentry: Arc<dyn VfsDentry>, meta: KMeta, inode_id: InodeID) -> Self {
        Self {
            meta,
            dentry,
            inode_id,
            pos_gate: OffsetGate::default(),
        }
    }
}

pub trait File: DowncastSync + Debug {
    fn read(&self, buf: DVec<u8>) -> AlienResult<(DVec<u8>, usize)>;
    fn write(&self, buf: &DVec<u8>) -> AlienResult<usize>;
    fn read_at(&self, _offset: u64, _buf: DVec<u8>) -> AlienResult<(DVec<u8>, usize)> {
        Err(LinuxErrno::ENOSYS)
    }
    fn read_page(&self, offset: u64, buf: DVec<u8>) -> AlienResult<(DVec<u8>, usize)> {
        self.read_at(offset, buf)
    }
    fn write_at(&self, _offset: u64, _buf: &DVec<u8>) -> AlienResult<usize> {
        Err(LinuxErrno::ENOSYS)
    }
    fn flush(&self) -> AlienResult<()> {
        Ok(())
    }
    fn fsync(&self) -> AlienResult<()> {
        Ok(())
    }
    fn seek(&self, pos: SeekFrom) -> AlienResult<u64>;
    /// Gets the file attributes.
    fn get_attr(&self) -> AlienResult<VfsFileStat>;
    fn ioctl(&self, _cmd: u32, _arg: usize) -> AlienResult<usize> {
        Err(LinuxErrno::ENOSYS)
    }
    fn set_open_flag(&self, _flag: OpenFlags) {}
    fn get_open_flag(&self) -> OpenFlags {
        OpenFlags::O_RDONLY
    }
    /// Gate that serializes offset-based operations on this open file.
    fn offset_gate(&self) -> Option<&OffsetGate> {
        None
    }
    /// Release an offset gate owned by a task that is exiting.
    fn release_offset_owner(&self, _tid: usize) {}
    /// Current file offset, for files that manage an offset.
    fn get_pos(&self) -> Option<u64> {
        None
    }
    /// Set the file offset. Returns false if the file has no offset.
    fn set_pos(&self, _pos: u64) -> bool {
        false
    }
    fn dentry(&self) -> Arc<dyn VfsDentry>;
    fn inode(&self) -> Arc<dyn VfsInode>;
    /// Stable identity used by the VFS page cache, if the file has one.
    fn page_cache_key(&self) -> Option<PageKey> {
        None
    }
    fn readdir(&self, _buf: &mut [u8]) -> AlienResult<usize> {
        Err(LinuxErrno::ENOSYS)
    }
    fn truncate(&self, _len: u64) -> AlienResult<()> {
        Err(LinuxErrno::ENOSYS)
    }
    fn is_readable(&self) -> bool;
    fn is_writable(&self) -> bool;
    fn is_append(&self) -> bool;
    fn poll(&self, _event: PollEvents) -> AlienResult<PollEvents> {
        Err(LinuxErrno::ENOSYS)
    }
}

impl_downcast!(sync  File);

// FNV-1a over the filesystem domain name. Combined with the inode id inside
// that domain this identifies the file across separate opens.
fn page_key_from_parts(fs_domain_ident: &[u8], inode: InodeID) -> PageKey {
    let mut fs = 0xcbf2_9ce4_8422_2325u64;
    for byte in fs_domain_ident {
        fs ^= *byte as u64;
        fs = fs.wrapping_mul(0x0000_0100_0000_01b3);
    }
    PageKey { fs, inode }
}

/// Page-cache identity of a dentry that is not necessarily open.
///
/// `unlink` and `rename` use this to drop cached pages for a file that is about
/// to disappear. Non-regular files have no page cache identity.
pub fn page_cache_key_for_dentry(dentry: &Arc<dyn VfsDentry>) -> Option<PageKey> {
    let inode = dentry.inode().ok()?;
    if !inode.page_cacheable() || inode.inode_type() != VfsNodeType::File {
        return None;
    }
    let shim = inode.downcast_arc::<FsShimInode>().ok()?;
    Some(page_key_from_parts(
        shim.fs_domain_ident().as_slice(),
        shim.inode_id(),
    ))
}

impl File for KernelFile {
    fn read(&self, buf: DVec<u8>) -> AlienResult<(DVec<u8>, usize)> {
        // The syscall path uses `vfs_read`, which takes the same gate. This
        // method is used by special files and direct callers, so it needs the
        // gate as well; holding it across the read is safe because it sleeps.
        let _guard = self.pos_gate.enter()?;
        let pos = self.meta.lock().pos;
        let (buf, read) = self.read_at(pos, buf)?;
        self.meta.lock().pos = pos + read as u64;
        Ok((buf, read))
    }
    fn write(&self, buf: &DVec<u8>) -> AlienResult<usize> {
        let _guard = self.pos_gate.enter()?;
        let pos = self.meta.lock().pos;
        let write = self.write_at(pos, buf)?;
        self.meta.lock().pos = pos + write as u64;
        Ok(write)
    }
    fn read_at(&self, offset: u64, buf: DVec<u8>) -> AlienResult<(DVec<u8>, usize)> {
        if buf.is_empty() {
            return Ok((buf, 0));
        }
        let open_flag = self.meta.lock().open_flag;
        if !open_flag.contains(OpenFlags::O_RDONLY) && !open_flag.contains(OpenFlags::O_RDWR) {
            return Err(LinuxErrno::EPERM);
        }
        let inode = self.dentry.inode()?;
        let res = inode.read_at(offset, buf)?;
        Ok(res)
    }

    fn read_page(&self, offset: u64, buf: DVec<u8>) -> AlienResult<(DVec<u8>, usize)> {
        if buf.is_empty() {
            return Ok((buf, 0));
        }
        let open_flag = self.meta.lock().open_flag;
        if !open_flag.contains(OpenFlags::O_RDONLY) && !open_flag.contains(OpenFlags::O_RDWR) {
            return Err(LinuxErrno::EPERM);
        }
        let inode = self.dentry.inode()?;
        let res = inode.read_page(offset, buf)?;
        Ok(res)
    }

    fn write_at(&self, offset: u64, buf: &DVec<u8>) -> AlienResult<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let open_flag = self.meta.lock().open_flag;
        if !open_flag.contains(OpenFlags::O_WRONLY) && !open_flag.contains(OpenFlags::O_RDWR) {
            return Err(LinuxErrno::EPERM);
        }
        let inode = self.dentry.inode()?;
        let write = inode.write_at(offset, buf)?;
        Ok(write)
    }

    fn flush(&self) -> AlienResult<()> {
        let open_flag = self.meta.lock().open_flag;
        if !open_flag.contains(OpenFlags::O_WRONLY) & !open_flag.contains(OpenFlags::O_RDWR) {
            return Err(LinuxErrno::EPERM);
        }
        let inode = self.dentry.inode()?;
        inode.flush()?;
        Ok(())
    }

    fn fsync(&self) -> AlienResult<()> {
        let open_flag = self.meta.lock().open_flag;
        if !open_flag.contains(OpenFlags::O_WRONLY) && !open_flag.contains(OpenFlags::O_RDWR) {
            return Err(LinuxErrno::EPERM);
        }
        let inode = self.dentry.inode()?;
        inode.fsync()?;
        Ok(())
    }

    /// check for special file
    fn seek(&self, pos: SeekFrom) -> AlienResult<u64> {
        let _guard = self.pos_gate.enter()?;
        // Query the size before taking the meta lock: it goes through the
        // filesystem domain and may sleep.
        let size = self.get_attr()?.st_size;
        let mut meta = self.meta.lock();
        let new_offset = match pos {
            SeekFrom::Start(pos) => Some(pos),
            SeekFrom::Current(off) => meta.pos.checked_add_signed(off),
            SeekFrom::End(off) => size.checked_add_signed(off),
        }
        .ok_or(VfsError::Invalid)?;
        meta.pos = new_offset;
        Ok(new_offset)
    }

    /// Gets the file attributes.
    fn get_attr(&self) -> AlienResult<VfsFileStat> {
        self.dentry.inode()?.get_attr().map_err(Into::into)
    }

    fn ioctl(&self, _cmd: u32, _arg: usize) -> AlienResult<usize> {
        let inode = self.dentry.inode().unwrap();
        inode.ioctl(_cmd, _arg).map_err(Into::into)
    }

    fn set_open_flag(&self, flag: OpenFlags) {
        self.meta.lock().open_flag = flag;
    }

    fn get_open_flag(&self) -> OpenFlags {
        self.meta.lock().open_flag
    }
    fn offset_gate(&self) -> Option<&OffsetGate> {
        Some(&self.pos_gate)
    }
    fn release_offset_owner(&self, tid: usize) {
        self.pos_gate.release(tid);
    }
    fn get_pos(&self) -> Option<u64> {
        Some(self.meta.lock().pos)
    }
    fn set_pos(&self, pos: u64) -> bool {
        self.meta.lock().pos = pos;
        true
    }
    fn dentry(&self) -> Arc<dyn VfsDentry> {
        self.dentry.clone()
    }
    fn inode(&self) -> Arc<dyn VfsInode> {
        self.dentry.inode().unwrap()
    }
    fn page_cache_key(&self) -> Option<PageKey> {
        // Only regular, cacheable files have page-cache identity. Character
        // devices, block devices, directories and dynamic pseudo-files keep
        // using their own read path.
        let inode = self.dentry.inode().ok()?;
        if !inode.page_cacheable() || inode.inode_type() != VfsNodeType::File {
            return None;
        }
        let meta = self.meta.lock();
        Some(page_key_from_parts(
            meta.fs_domain_ident.as_slice(),
            meta.real_inode_id,
        ))
    }
    fn readdir(&self, buf: &mut [u8]) -> AlienResult<usize> {
        let inode = self.inode();
        let pos = &mut self.meta.lock().pos;
        let mut count = 0;
        loop {
            let dirent = inode.readdir(*pos as usize).map_err(|e| {
                *pos = 0;
                e
            })?;
            match dirent {
                Some(d) => {
                    let dirent64 =
                        Dirent64::new(&d.name, d.ino, *pos as i64, vfsnodetype2dirent64(d.ty));
                    if count + dirent64.len() <= buf.len() {
                        let slice = dirent64.as_slice();
                        buf[count..count + slice.len()].copy_from_slice(slice);
                        let mut name = d.name.clone();
                        name.push('\0');
                        let len = name.as_bytes().len();
                        buf[count + dirent64.name_offset()..count + dirent64.name_offset() + len]
                            .copy_from_slice(name.as_bytes());
                        count += dirent64.len();
                    } else {
                        break;
                    } // Buf is small
                }
                None => {
                    break;
                } // EOF
            }
            *pos += 1;
        }
        Ok(count)
    }
    fn truncate(&self, len: u64) -> AlienResult<()> {
        let open_flag = self.meta.lock().open_flag;
        if !open_flag.contains(OpenFlags::O_WRONLY) & !open_flag.contains(OpenFlags::O_RDWR) {
            return Err(LinuxErrno::EINVAL);
        }
        let dt = self.dentry();
        VfsPath::new(system_root_fs(), dt)
            .truncate(len)
            .map_err(Into::into)
    }
    fn is_readable(&self) -> bool {
        let open_flag = self.meta.lock().open_flag;
        open_flag.contains(OpenFlags::O_RDONLY) | open_flag.contains(OpenFlags::O_RDWR)
    }
    fn is_writable(&self) -> bool {
        let open_flag = self.meta.lock().open_flag;
        open_flag.contains(OpenFlags::O_WRONLY) | open_flag.contains(OpenFlags::O_RDWR)
    }

    fn is_append(&self) -> bool {
        let open_flag = self.meta.lock().open_flag;
        open_flag.contains(OpenFlags::O_APPEND)
    }

    fn poll(&self, event: PollEvents) -> AlienResult<PollEvents> {
        let inode = self.dentry.inode()?;
        let res = inode
            .poll(VfsPollEvents::from_bits_truncate(event.bits() as u16))
            .map(|e| PollEvents::from_bits_truncate(e.bits() as u32));
        res.map_err(Into::into)
    }
}

fn vfsnodetype2dirent64(ty: VfsNodeType) -> DirentType {
    DirentType::from_u8(ty as u8)
}

impl Drop for KernelFile {
    fn drop(&mut self) {
        // let _ = self.flush();
        // let _ = self.fsync();
        let inode_id = self.inode_id;
        let key = format!("kfile_{}", inode_id);
        // basic::println!("drop KernelFile: {}", key);
        let meta = storage::remove::<Mutex<KernelFileMeta>>(&key);
        assert!(meta.is_some());
    }
}
