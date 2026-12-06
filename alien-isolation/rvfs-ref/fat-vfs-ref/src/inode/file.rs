use alloc::{
    string::String,
    sync::{Arc, Weak},
    vec,
    vec::Vec,
};
use core::cmp::{max, min};

use fatfs::{Extent, Read, Seek, Write};
use vfscore::{
    error::VfsError,
    file::VfsFile,
    impl_file_inode_default,
    inode::{InodeAttr, VfsInode},
    superblock::VfsSuperBlock,
    utils::{VfsFileStat, VfsInodeMode, VfsNodePerm, VfsNodeType, VfsRenameFlag, VfsTime},
    DVec, VfsResult,
};

use crate::{fs::FatFsSuperBlock, inode::FatFsInodeSame, *};

struct FileExtents {
    extents: Vec<Extent>,
    starts: Vec<u64>,
}

impl FileExtents {
    fn index_for(&self, offset: u64) -> usize {
        match self.starts.binary_search(&offset) {
            Ok(index) => index,
            Err(0) => 0,
            Err(index) => index - 1,
        }
    }
}

pub struct FatFsFileInode<R: VfsRawMutex> {
    #[allow(unused)]
    parent: Weak<Mutex<R, FatDir>>,
    file: Arc<Mutex<R, FatFile>>,
    attr: FatFsInodeSame<R>,
    #[allow(unused)]
    name: String,
    size: Mutex<R, u64>,
    /// Cached cluster extents, built once per file revision. The previous
    /// implementation called `file.extents()` for every page, which scans the
    /// FAT chain from the first cluster and is O(N^2) for sequential reads.
    extents: Mutex<R, Option<Arc<FileExtents>>>,
}

impl<R: VfsRawMutex + 'static> FatFsFileInode<R>
where
    R: VfsRawMutex,
{
    pub fn new(
        parent: &Arc<Mutex<R, FatDir>>,
        file: Arc<Mutex<R, FatFile>>,
        sb: &Arc<FatFsSuperBlock<R>>,
        name: String,
        perm: VfsNodePerm,
    ) -> Self {
        let size = parent
            .lock()
            .iter()
            .find(|x| {
                x.as_ref()
                    .is_ok_and(|x| x.is_file() && x.file_name() == name)
            })
            .map(|e| e.unwrap().len())
            .unwrap_or(0);
        Self {
            name,
            parent: Arc::downgrade(parent),
            file,
            attr: FatFsInodeSame::new(sb, perm),
            size: Mutex::new(size),
            extents: Mutex::new(None),
        }
    }
    pub fn raw_file(&self) -> Arc<Mutex<R, FatFile>> {
        self.file.clone()
    }

    fn file_extents(&self) -> VfsResult<Arc<FileExtents>> {
        {
            let cache = self.extents.lock();
            if let Some(extents) = cache.as_ref() {
                return Ok(extents.clone());
            }
        }

        let built = {
            let mut file = self.file.lock();
            let mut extents = Vec::new();
            let mut starts = Vec::new();
            let mut start = 0u64;
            for extent in file.extents() {
                let extent = extent.map_err(|_| VfsError::IoError)?;
                starts.push(start);
                start += extent.size as u64;
                extents.push(extent);
            }
            Arc::new(FileExtents { extents, starts })
        };

        let mut cache = self.extents.lock();
        if cache.is_none() {
            *cache = Some(built.clone());
        }
        Ok(cache.as_ref().unwrap().clone())
    }

    fn clear_extents(&self) {
        *self.extents.lock() = None;
    }
}

impl<R: VfsRawMutex + 'static> VfsFile for FatFsFileInode<R> {
    fn read_at(&self, offset: u64, mut o_buf: DVec<u8>) -> VfsResult<(DVec<u8>, usize)> {
        let mut file = self.file.lock();
        let fat_offset = file.offset();
        if offset != fat_offset as u64 {
            file.seek(fatfs::SeekFrom::Start(offset))
                .map_err(|_| VfsError::IoError)?;
        }
        let mut buf = o_buf.as_mut_slice();
        let mut count = 0;
        while !buf.is_empty() {
            let len = file.read(buf).map_err(|_| VfsError::IoError)?;
            if len == 0 {
                break;
            }
            count += len;
            buf = &mut buf[len..];
        }
        Ok((o_buf, count))
    }

    /// Fill one file page without inserting the data into the block cache.
    ///
    /// fatfs gives us the on-disk extent of every cluster. For each extent that
    /// overlaps the page we ask the block device for an uncached read, so the
    /// only copy of the file data lives in the VFS page cache. FAT metadata
    /// (the FAT chain itself) still goes through the normal cached path.
    fn read_page(&self, offset: u64, mut o_buf: DVec<u8>) -> VfsResult<(DVec<u8>, usize)> {
        let file_size = *self.size.lock();
        if offset >= file_size {
            return Ok((o_buf, 0));
        }
        let want = min(o_buf.len() as u64, file_size - offset) as usize;
        let sb = self.attr.sb.upgrade().ok_or(VfsError::IoError)?;
        let device = sb.device_file();
        let extents = self.file_extents()?;

        let mut index = extents.index_for(offset);
        let mut copied_end = offset;
        while index < extents.extents.len() && copied_end < offset + want as u64 {
            let extent = &extents.extents[index];
            let extent_start = extents.starts[index];
            let extent_end = extent_start + extent.size as u64;
            if extent_end <= copied_end {
                index += 1;
                continue;
            }
            let seg_start = max(copied_end, extent_start);
            let seg_end = min(offset + want as u64, extent_end);
            let seg_len = (seg_end - seg_start) as usize;
            let disk_offset = extent.offset + (seg_start - extent_start);

            let chunk = DVec::<u8>::new_uninit(seg_len);
            let (chunk, n) = device.read_uncached(disk_offset, chunk)?;
            if n < seg_len {
                return Err(VfsError::IoError);
            }
            let dst = (seg_start - offset) as usize;
            o_buf.as_mut_slice()[dst..dst + seg_len]
                .copy_from_slice(&chunk.as_slice()[..seg_len]);
            copied_end = seg_end;
            index += 1;
        }
        Ok((o_buf, (copied_end - offset) as usize))
    }
    fn write_at(&self, offset: u64, buf: &DVec<u8>) -> VfsResult<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut file = self.file.lock();
        // The cluster chain may change; rebuild the extent map before any
        // reader can reuse it.
        self.clear_extents();
        if offset > *self.size.lock() {
            let empty = vec![0; (offset - *self.size.lock()) as usize];
            file.seek(fatfs::SeekFrom::Start(*self.size.lock()))
                .map_err(|_| VfsError::IoError)?;
            file.write_all(&empty).map_err(|_| VfsError::NoSpace)?;
        }
        let fat_offset = file.offset();
        if offset != fat_offset as u64 {
            file.seek(fatfs::SeekFrom::Start(offset))
                .map_err(|_| VfsError::IoError)?;
        }
        file.write_all(buf.as_slice())
            .map_err(|_| VfsError::NoSpace)?;
        if offset + buf.len() as u64 > *self.size.lock() {
            *self.size.lock() = offset + buf.len() as u64;
        }
        Ok(buf.len())
    }
    fn ioctl(&self, _cmd: u32, _arg: usize) -> VfsResult<usize> {
        Err(VfsError::NoTTY)
    }
    fn flush(&self) -> VfsResult<()> {
        self.fsync()
    }
    fn fsync(&self) -> VfsResult<()> {
        self.file.lock().flush().map_err(|_| VfsError::IoError)
    }
}

impl<R: VfsRawMutex + 'static> VfsInode for FatFsFileInode<R> {
    fn get_super_block(&self) -> VfsResult<Arc<dyn VfsSuperBlock>> {
        let sb = self.attr.sb.upgrade().unwrap();
        Ok(sb)
    }

    fn node_perm(&self) -> VfsNodePerm {
        self.attr.inner.lock().perm
    }

    fn set_attr(&self, _attr: InodeAttr) -> VfsResult<()> {
        Ok(())
    }

    fn get_attr(&self) -> VfsResult<VfsFileStat> {
        let attr = self.attr.inner.lock();
        let mode = VfsInodeMode::from(attr.perm, VfsNodeType::File).bits();
        let len = *self.size.lock();
        Ok(VfsFileStat {
            st_dev: 0,
            st_ino: 1,
            st_mode: mode,
            st_nlink: 1,
            st_uid: 0,
            st_gid: 0,
            st_rdev: 0,
            __pad: 0,
            st_size: len,
            st_blksize: 512,
            __pad2: 0,
            st_blocks: len / 512,
            st_atime: attr.atime,
            st_mtime: attr.mtime,
            st_ctime: attr.ctime,
            unused: 0,
        })
    }
    fn list_xattr(&self) -> VfsResult<Vec<String>> {
        Err(VfsError::NoSys)
    }

    fn inode_type(&self) -> VfsNodeType {
        VfsNodeType::File
    }

    impl_file_inode_default!();

    fn truncate(&self, len: u64) -> VfsResult<()> {
        let mut this_len = self.size.lock();
        if *this_len == len {
            return Ok(());
        }
        let mut file = self.file.lock();
        self.clear_extents();
        file.seek(fatfs::SeekFrom::Start(len))
            .map_err(|_| VfsError::IoError)?;
        file.truncate().map_err(|_| VfsError::IoError)?;
        *this_len = len;
        Ok(())
    }
    fn update_time(&self, time: VfsTime, now: VfsTimeSpec) -> VfsResult<()> {
        let mut attr = self.attr.inner.lock();
        match time {
            VfsTime::AccessTime(t) => attr.atime = t,
            VfsTime::ModifiedTime(t) => attr.mtime = t,
        }
        attr.ctime = now;
        Ok(())
    }
}
