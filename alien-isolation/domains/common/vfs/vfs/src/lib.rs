#![no_std]
#![forbid(unsafe_code)]
#![feature(trait_upcasting)]
#![feature(btreemap_alloc)]
#![feature(allocator_api)]
extern crate alloc;
extern crate basic;

use alloc::{boxed::Box, collections::BTreeMap, sync::Arc};
use core::{
    cmp::min,
    sync::atomic::{AtomicBool, AtomicU64},
};

use basic::{
    config::FRAME_SIZE,
    constants::{
        epoll::{EpollCtlOp, EpollEvent},
        io::{Fcntl64Cmd, OpenFlags, PollEvents, SeekFrom, UnlinkatFlags},
        time::TimeSpec,
    },
    sync::{Mutex, RwLock},
    time::TimeNow,
    vm::frame::FrameTracker,
    *,
};
use interface::{
    define_unwind_for_VfsDomain, Basic, DomainType, InodeID, NetDomain, PageCacheStats, PageInfo,
    PageKey, SocketID, VfsDomain,
};
use log::debug;
use shared_heap::{DBox, DVec};
use spin::{Lazy, Once};
use storage::CustomStorge;
use vfscore::{
    dentry::VfsDentry,
    path::{SysContext, VfsPath},
    utils::{
        VfsFileStat, VfsInodeMode, VfsNodeType, VfsPollEvents, VfsRenameFlag, VfsTime, VfsTimeSpec,
    },
};

use crate::{
    epoll::EpollFile,
    kfile::{page_cache_key_for_dentry, File, KernelFile, OffsetGate},
    socket::SocketFile,
    tree::system_root_fs,
};

mod devfs;
mod epoll;
mod eventfd;
mod initrd;
mod kfile;
mod page_cache;
mod pipe;
mod pipefs;
mod procfs;
mod ramfs;
mod shim;
mod socket;
mod sys;
mod tree;

static NET_STACK_DOMAIN: Once<Arc<dyn NetDomain>> = Once::new();
static VFS_MAP: RwLock<BTreeMap<InodeID, Arc<dyn File>>> = RwLock::new(BTreeMap::new());

/// Serializes `O_APPEND` writes across independent open file descriptions.
/// The per-file `OffsetGate` only orders operations on one description; two
/// `open(..., O_APPEND)` handles need a shared gate to pick the same EOF.
static APPEND_GATE: Lazy<OffsetGate> = Lazy::new(OffsetGate::default);

static INODE_ID: Lazy<Arc<AtomicU64, CustomStorge>> =
    Lazy::new(|| storage::get_or_insert("inode_id", || AtomicU64::new(4)));

static VFS_INIT: Lazy<Arc<AtomicBool, CustomStorge>> =
    Lazy::new(|| storage::get_or_insert("vfs_init", || AtomicBool::new(false)));

type DataType = Arc<Mutex<BTreeMap<InodeID, (), CustomStorge>>, CustomStorge>;
static VFS_MAP_SHADOW: Lazy<DataType> = Lazy::new(|| {
    storage::get_or_insert("inode2inode", || Mutex::new(BTreeMap::new_in(CustomStorge)))
});

fn insert_dentry(dentry: Arc<dyn VfsDentry>, open_flags: OpenFlags) -> InodeID {
    let id = INODE_ID.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
    let file = KernelFile::new(dentry, open_flags, id);
    VFS_MAP.write().insert(id, Arc::new(file));
    VFS_MAP_SHADOW.lock().insert(id, ());
    id
}

fn insert_special_file(file: Arc<dyn File>) -> InodeID {
    let id = INODE_ID.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
    VFS_MAP.write().insert(id, file);
    id
}

fn remove_file(inode: InodeID) {
    if (0..4).contains(&inode) {
        debug!("<remove_file>, InodeID: {} is not correct", inode);
    } else {
        VFS_MAP.write().remove(&inode);
        VFS_MAP_SHADOW.lock().remove(&inode);
    }
}

fn get_file(inode: InodeID) -> Option<Arc<dyn File>> {
    VFS_MAP.read().get(&inode).cloned()
}

fn invalidate_file_pages(file: &Arc<dyn File>, offset: u64, len: usize) {
    if let Some(key) = file.page_cache_key() {
        page_cache::invalidate(key, offset, len);
    }
}

#[derive(Debug)]
struct VfsDomainImpl;

impl Basic for VfsDomainImpl {
    fn domain_id(&self) -> u64 {
        shared_heap::domain_id()
    }
}

impl VfsDomain for VfsDomainImpl {
    fn init(&self, initrd: &[u8]) -> AlienResult<()> {
        let is_init_done = VFS_INIT.load(core::sync::atomic::Ordering::SeqCst);
        tree::init_filesystem(initrd, is_init_done).unwrap();
        let net_stack_domain = basic::get_domain("net_stack").unwrap();
        match net_stack_domain {
            DomainType::NetDomain(net_stack_domain) => {
                NET_STACK_DOMAIN.call_once(|| net_stack_domain);
            }
            _ => panic!("net_stack domain not found"),
        };
        VFS_INIT.store(true, core::sync::atomic::Ordering::SeqCst);
        println!("vfs init success");
        Ok(())
    }

    fn vfs_poll(&self, inode: InodeID, events: VfsPollEvents) -> AlienResult<VfsPollEvents> {
        let file = get_file(inode).unwrap();
        let res = file.poll(PollEvents::from_bits_truncate(events.bits() as u32))?;
        Ok(VfsPollEvents::from_bits_truncate(res.bits() as u16))
    }

    fn vfs_ioctl(&self, inode: InodeID, cmd: u32, arg: usize) -> AlienResult<usize> {
        let file = get_file(inode).unwrap();
        let res = file.ioctl(cmd, arg)?;
        Ok(res)
    }

    fn vfs_open(
        &self,
        root: InodeID,
        path: &DVec<u8>,
        path_len: usize,
        mode: u32,
        open_flags: usize,
    ) -> AlienResult<InodeID> {
        let start = get_file(root).ok_or(AlienError::EINVAL)?;
        let root = system_root_fs();
        let path_name = core::str::from_utf8(&path.as_slice()[..path_len]).unwrap();
        let open_flags = OpenFlags::from_bits_truncate(open_flags);
        let mode = if open_flags.contains(OpenFlags::O_CREAT) {
            Some(VfsInodeMode::from_bits_truncate(mode))
        } else {
            None
        };
        // println_color!(31,"vfs_open: path_name: {}, mode: {:?}", path_name, mode);
        let path = VfsPath::new(root, start.dentry())
            .join(path_name)?
            .open(mode)?;
        let id = insert_dentry(path, open_flags);
        // println_color!(31,"vfs_open: path_name: {} with id: {}", path_name,id);
        Ok(id)
    }
    fn vfs_close(&self, inode: InodeID) -> AlienResult<()> {
        if let Some(file) = get_file(inode) {
            if file.is_writable() {
                if let Err(error) = file.flush() {
                    debug!("vfs_close: flush failed: {:?}", error);
                }
            }
        }
        remove_file(inode);
        Ok(())
    }

    fn vfs_getattr(
        &self,
        inode: InodeID,
        mut attr: DBox<VfsFileStat>,
    ) -> AlienResult<DBox<VfsFileStat>> {
        let vfs_attr = get_file(inode).unwrap().get_attr()?;
        *attr = vfs_attr;
        Ok(attr)
    }
    fn vfs_read_at(
        &self,
        inode: InodeID,
        offset: u64,
        mut buf: DVec<u8>,
    ) -> AlienResult<(DVec<u8>, usize)> {
        let file = get_file(inode).ok_or(AlienError::EINVAL)?;
        // Pipes, sockets and devices have no page cache identity and keep
        // using their own read path.
        let Some(key) = file.page_cache_key() else {
            return file.read_at(offset, buf);
        };
        if !file.is_readable() {
            return Err(AlienError::EPERM);
        }
        let size = file.get_attr()?.st_size;
        if offset >= size {
            return Ok((buf, 0));
        }
        let want = min(buf.len(), (size - offset) as usize);
        let mut done = 0;
        while done < want {
            let pos = offset + done as u64;
            let page_idx = pos / FRAME_SIZE as u64;
            let page_off = (pos % FRAME_SIZE as u64) as usize;
            let (kva, generation) = match page_cache::get_or_load(key, page_idx, file.as_ref()) {
                Ok(page) => page,
                Err(err) => {
                    // A short read is a successful read. If the first page
                    // already failed there is nothing to report, otherwise
                    // return the bytes copied so far.
                    if done == 0 {
                        return Err(err);
                    }
                    break;
                }
            };
            let n = min(want - done, FRAME_SIZE - page_off);
            // `kva` is the frame as seen from the kernel address space, not
            // necessarily its physical address.
            let frame = FrameTracker::from_phy_range(kva..kva + FRAME_SIZE);
            let src = frame.as_slice_with::<u8>(page_off);
            buf.as_mut_slice()[done..done + n].copy_from_slice(&src[..n]);
            page_cache::put(key, page_idx, generation);
            done += n;
        }
        Ok((buf, done))
    }

    fn get_page(&self, inode: InodeID, page_idx: u64) -> AlienResult<PageInfo> {
        let file = get_file(inode).ok_or(AlienError::EINVAL)?;
        let key = file.page_cache_key().ok_or(AlienError::EINVAL)?;
        let (kva, generation) = page_cache::get_or_load(key, page_idx, file.as_ref())?;
        let pa = match basic::vaddr_to_paddr_in_kernel(kva) {
            Ok(pa) => pa,
            Err(_) => {
                // Keep the cache accounting correct even if the kernel cannot
                // translate the frame for some reason.
                page_cache::put(key, page_idx, generation);
                return Err(AlienError::EIO);
            }
        };
        Ok(PageInfo {
            pa,
            kva,
            len: FRAME_SIZE,
            key,
            generation,
        })
    }

    fn put_page(&self, key: PageKey, page_idx: u64, generation: u64) -> AlienResult<()> {
        page_cache::put(key, page_idx, generation);
        Ok(())
    }

    fn prepare_replace(&self) -> AlienResult<()> {
        page_cache::prepare_replace()
    }

    fn cancel_replace(&self) -> AlienResult<()> {
        page_cache::cancel_replace();
        Ok(())
    }

    fn release_task_offsets(&self, tid: usize) -> AlienResult<()> {
        let files: alloc::vec::Vec<_> = VFS_MAP.read().values().cloned().collect();
        for file in files {
            file.release_offset_owner(tid);
        }
        Ok(())
    }

    fn invalidate(&self, inode: InodeID, offset: u64, len: usize) -> AlienResult<()> {
        let file = get_file(inode).ok_or(AlienError::EINVAL)?;
        if let Some(key) = file.page_cache_key() {
            page_cache::invalidate(key, offset, len);
        }
        Ok(())
    }

    fn prefetch(&self, inode: InodeID, offset: u64, len: usize) -> AlienResult<usize> {
        let file = get_file(inode).ok_or(AlienError::EINVAL)?;
        let key = file.page_cache_key().ok_or(AlienError::EINVAL)?;
        page_cache::prefetch(key, offset, len, file.as_ref())
    }

    fn page_cache_stats(&self) -> AlienResult<PageCacheStats> {
        Ok(page_cache::stats())
    }
    fn vfs_read(&self, inode: InodeID, buf: DVec<u8>) -> AlienResult<(DVec<u8>, usize)> {
        let file = get_file(inode).ok_or(AlienError::EINVAL)?;
        if file.page_cache_key().is_none() {
            // `KernelFile::read` takes the same offset gate itself; special
            // files that do not manage an offset keep their own semantics.
            return file.read(buf);
        }
        let Some(gate) = file.offset_gate() else {
            return file.read(buf);
        };
        // Hold the per-open-file turnstile across the I/O so the offset is
        // advanced exactly once, by the number of bytes actually read. The
        // gate sleeps, so it must not be a spin lock.
        let _guard = gate.enter()?;
        let pos = file.get_pos().ok_or(AlienError::EINVAL)?;
        let (buf, n) = self.vfs_read_at(inode, pos, buf)?;
        if n > 0 && !file.set_pos(pos + n as u64) {
            return Err(AlienError::EINVAL);
        }
        Ok((buf, n))
    }
    fn vfs_write_at(
        &self,
        inode: InodeID,
        offset: u64,
        buf: &DVec<u8>,
        _w: usize,
    ) -> AlienResult<usize> {
        let file = get_file(inode).unwrap();
        let res = file.write_at(offset, &buf)?;
        invalidate_file_pages(&file, offset, res);
        Ok(res)
    }

    fn vfs_write(&self, inode: InodeID, buf: &DVec<u8>, w_len: usize) -> AlienResult<usize> {
        let file = get_file(inode).unwrap();
        let Some(gate) = file.offset_gate() else {
            // Pipes, sockets and devices keep their own write semantics.
            return file.write(buf);
        };
        let owned;
        let buf = if buf.len() != w_len {
            println_color!(31, "vfs_write: buf.len() != w_len");
            owned = DVec::from_slice(&buf.as_slice()[..w_len]);
            &owned
        } else {
            buf
        };
        // `O_APPEND` must place the data at the current end of file, not at
        // the offset captured when this description was opened or last used.
        // Two independent O_APPEND handles share the global gate so they see
        // one another's extensions.
        let _append_guard = if file.is_append() {
            Some(APPEND_GATE.enter()?)
        } else {
            None
        };
        let _guard = gate.enter()?;
        let pos = if file.is_append() {
            file.get_attr()?.st_size
        } else {
            file.get_pos().ok_or(AlienError::EINVAL)?
        };
        let n = file.write_at(pos, buf)?;
        if n > 0 {
            invalidate_file_pages(&file, pos, n);
            if !file.set_pos(pos + n as u64) {
                return Err(AlienError::EINVAL);
            }
        }
        Ok(n)
    }
    fn vfs_flush(&self, inode: InodeID) -> AlienResult<()> {
        let file = get_file(inode).unwrap();
        file.flush()?;
        Ok(())
    }
    fn vfs_fsync(&self, inode: InodeID) -> AlienResult<()> {
        let file = get_file(inode).unwrap();
        file.fsync()?;
        Ok(())
    }
    fn vfs_lseek(&self, inode: InodeID, seek: SeekFrom) -> AlienResult<u64> {
        let file = get_file(inode).unwrap();
        file.seek(seek)
    }
    fn vfs_inode_type(&self, inode: InodeID) -> AlienResult<VfsNodeType> {
        let file = get_file(inode).unwrap();
        let res = file.inode().inode_type();
        Ok(res)
    }
    fn vfs_readdir(&self, inode: InodeID, mut buf: DVec<u8>) -> AlienResult<(DVec<u8>, usize)> {
        let file = get_file(inode).unwrap();
        let res = file.readdir(buf.as_mut_slice())?;
        Ok((buf, res))
    }

    fn vfs_get_path(&self, inode: InodeID, mut buf: DVec<u8>) -> AlienResult<(DVec<u8>, usize)> {
        let file = get_file(inode).unwrap();
        let path = file.dentry().path();
        let path = path.as_bytes();
        let copy_len = core::cmp::min(path.len(), buf.len());
        buf.as_mut_slice()[..copy_len].copy_from_slice(&path[..copy_len]);
        Ok((buf, copy_len))
    }
    fn vfs_ftruncate(&self, inode: InodeID, len: u64) -> AlienResult<()> {
        let file = get_file(inode).unwrap();
        file.truncate(len)?;
        if let Some(key) = file.page_cache_key() {
            page_cache::invalidate_all(key);
        }
        Ok(())
    }

    fn vfs_update_atime(&self, inode: InodeID, atime_sec: u64, atime_nano: u64) -> AlienResult<()> {
        let file = get_file(inode).unwrap();
        let time = VfsTimeSpec::new(atime_sec, atime_nano);
        let now = TimeSpec::now();
        let now = VfsTimeSpec::new(now.tv_sec as u64, now.tv_nsec as u64);
        file.dentry()
            .inode()?
            .update_time(VfsTime::AccessTime(time), now)?;
        Ok(())
    }

    fn vfs_update_mtime(&self, inode: InodeID, mtime_sec: u64, mtime_nano: u64) -> AlienResult<()> {
        let file = get_file(inode).unwrap();
        let time = VfsTimeSpec::new(mtime_sec, mtime_nano);
        let now = TimeSpec::now();
        let now = VfsTimeSpec::new(now.tv_sec as u64, now.tv_nsec as u64);
        file.dentry()
            .inode()?
            .update_time(VfsTime::ModifiedTime(time), now)?;
        Ok(())
    }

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
    ) -> AlienResult<()> {
        let old_file = get_file(old_inode).unwrap();
        let new_file = get_file(new_inode).unwrap();
        let old_dentry = old_file.dentry();
        let new_dentry = new_file.dentry();

        let old_path = core::str::from_utf8(&old_path.as_slice()[..old_len]).unwrap();
        let new_path = core::str::from_utf8(&new_path.as_slice()[..new_len]).unwrap();

        let old_path = VfsPath::new(system_root_fs(), old_dentry).join(old_path)?;
        let new_path = VfsPath::new(system_root_fs(), new_dentry).join(new_path)?;
        let context = syscontext_for_vfs(fs_info);
        let rename_flag = VfsRenameFlag::from_bits_truncate(flag);
        // A plain rename replaces an existing target. Exchange keeps both
        // inodes alive, so only the replace case needs to drop old pages.
        let replaced_key = if rename_flag.contains(VfsRenameFlag::RENAME_EXCHANGE) {
            None
        } else {
            new_path
                .exists()
                .ok()
                .and_then(|dentry| page_cache_key_for_dentry(&dentry))
        };
        old_path.rename_to(context, new_path, rename_flag)?;
        if let Some(key) = replaced_key {
            page_cache::invalidate_all(key);
        }
        Ok(())
    }

    fn vfs_unlink(
        &self,
        inode: InodeID,
        path: &DVec<u8>,
        path_len: usize,
        flag: u32,
    ) -> AlienResult<()> {
        let file = get_file(inode).unwrap();
        let dentry = file.dentry();
        let path = core::str::from_utf8(&path.as_slice()[..path_len]).unwrap();
        let path = VfsPath::new(system_root_fs(), dentry).join(path)?;
        let flag = UnlinkatFlags::from_bits_truncate(flag as u32);
        let removed_key = if flag.contains(UnlinkatFlags::AT_REMOVEDIR) {
            None
        } else {
            path.exists()
                .ok()
                .and_then(|dentry| page_cache_key_for_dentry(&dentry))
        };
        if flag.contains(UnlinkatFlags::AT_REMOVEDIR) {
            path.rmdir()?;
        } else {
            path.unlink()?;
            // A new file can reuse the inode id after this unlink. Drop the
            // old pages so the next open cannot see the previous contents.
            if let Some(key) = removed_key {
                page_cache::invalidate_all(key);
            }
        }
        Ok(())
    }

    fn do_fcntl(&self, inode: InodeID, cmd: usize, args: usize) -> AlienResult<isize> {
        const FD_CLOEXEC: usize = 1;
        let cmd = Fcntl64Cmd::try_from(cmd as u32).unwrap();
        let file = get_file(inode).unwrap();
        match cmd {
            Fcntl64Cmd::F_DUPFD_CLOEXEC => {
                file.set_open_flag(file.get_open_flag() | OpenFlags::O_CLOEXEC);
                Ok(0)
            }
            Fcntl64Cmd::F_GETFD => {
                if file.get_open_flag().contains(OpenFlags::O_CLOEXEC) {
                    Ok(1)
                } else {
                    Ok(0)
                }
            }
            Fcntl64Cmd::F_SETFD => {
                debug!("fcntl: F_SETFD :{:?}", args & FD_CLOEXEC);
                let open_flag = file.get_open_flag();
                if args & FD_CLOEXEC == 0 {
                    file.set_open_flag(open_flag & !OpenFlags::O_CLOEXEC);
                } else {
                    file.set_open_flag(open_flag | OpenFlags::O_CLOEXEC);
                }
                Ok(0)
            }
            Fcntl64Cmd::F_GETFL => Ok(file.get_open_flag().bits() as isize),
            Fcntl64Cmd::F_SETFL => {
                let flag = OpenFlags::from_bits_truncate(args);
                debug!("fcntl: F_SETFL :{:?}", flag,);
                file.set_open_flag(flag);
                Ok(0)
            }
            _ => Err(AlienError::EINVAL),
        }
    }
    fn do_pipe2(&self, _flags: usize) -> AlienResult<(InodeID, InodeID)> {
        let (reader, writer) = pipe::make_pipe_file();
        let r = insert_special_file(reader);
        let w = insert_special_file(writer);
        Ok((r, w))
    }
    fn do_socket(&self, socket_id: SocketID) -> AlienResult<InodeID> {
        let socket_file = SocketFile::new(
            NET_STACK_DOMAIN.get().unwrap().clone(),
            socket_id,
            OpenFlags::O_RDWR,
        );
        let inode_id = insert_special_file(Arc::new(socket_file));
        Ok(inode_id)
    }
    fn socket_id(&self, inode: InodeID) -> AlienResult<SocketID> {
        let file = get_file(inode).unwrap();
        let socket_file = file.downcast_arc::<SocketFile>().unwrap();
        Ok(socket_file.socket_id())
    }
    fn do_poll_create(&self, flags: usize) -> AlienResult<InodeID> {
        let flags = OpenFlags::from_bits_truncate(flags);
        let epoll_file = Arc::new(EpollFile::new(flags));
        let id = insert_special_file(epoll_file);
        Ok(id)
    }
    fn do_poll_ctl(
        &self,
        inode: InodeID,
        op: u32,
        fd: usize,
        event: DBox<EpollEvent>,
    ) -> AlienResult<()> {
        let file = get_file(inode).unwrap();
        let op = EpollCtlOp::try_from(op).unwrap();
        let epoll_file = file.downcast_arc::<EpollFile>().unwrap();
        epoll_file.ctl(op, fd, *event)
    }
    fn do_eventfd(&self, init_val: u32, flags: u32) -> AlienResult<InodeID> {
        let eventfd_file = eventfd::eventfd(init_val, flags).unwrap();
        let id = insert_special_file(eventfd_file);
        Ok(id)
    }
}

fn syscontext_for_vfs(fs_info: (InodeID, InodeID)) -> SysContext {
    let cwd = get_file(fs_info.0).unwrap();
    let cwd = cwd.dentry();
    let root = get_file(fs_info.1).unwrap();
    let root = root.dentry();
    SysContext {
        pid: 0,
        uid: 0,
        gid: 0,
        cwd,
        root,
    }
}

define_unwind_for_VfsDomain!(VfsDomainImpl);
pub fn main() -> Box<dyn VfsDomain> {
    Box::new(UnwindWrap::new(VfsDomainImpl))
}
