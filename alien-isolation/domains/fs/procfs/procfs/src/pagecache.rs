use alloc::{string::String, sync::Arc};
use core::{cmp::min, fmt::Write};

use interface::{DomainType, PageCacheStats, VfsDomain};
use shared_heap::DVec;
use vfscore::{
    error::VfsError,
    file::VfsFile,
    inode::{InodeAttr, VfsInode},
    superblock::VfsSuperBlock,
    utils::{VfsFileStat, VfsNodePerm, VfsNodeType},
    VfsResult,
};

/// `/proc/pagecache`: a fixed-width snapshot of the VFS page cache counters.
pub struct PageCacheInfo;

const LINES: usize = 12;
/// 24-byte label, 20-byte value, newline. The value width fits every `u64`.
const INFO_LEN: u64 = (24 + 20 + 1) as u64 * LINES as u64;

impl PageCacheInfo {
    fn stats() -> VfsResult<PageCacheStats> {
        let domain = basic::get_domain("vfs").ok_or(VfsError::IoError)?;
        match domain {
            DomainType::VfsDomain(vfs) => vfs.page_cache_stats().map_err(|_| VfsError::IoError),
            _ => Err(VfsError::IoError),
        }
    }

    fn serialize(stats: &PageCacheStats) -> String {
        let mut out = String::with_capacity(INFO_LEN as usize);
        let _ = writeln!(out, "{:<24}{:>20}", "pages", stats.pages);
        let _ = writeln!(out, "{:<24}{:>20}", "mapped", stats.mapped);
        let _ = writeln!(out, "{:<24}{:>20}", "loading", stats.loading);
        let _ = writeln!(
            out,
            "{:<24}{:>20}",
            "resident_kib",
            stats.resident_bytes / 1024
        );
        let _ = writeln!(out, "{:<24}{:>20}", "hits", stats.hits);
        let _ = writeln!(out, "{:<24}{:>20}", "misses", stats.misses);
        let _ = writeln!(out, "{:<24}{:>20}", "evictions", stats.evictions);
        let _ = writeln!(
            out,
            "{:<24}{:>20}",
            "invalidations", stats.invalidations
        );
        let _ = writeln!(
            out,
            "{:<24}{:>20}",
            "prefetch_pages", stats.prefetch_pages
        );
        let _ = writeln!(
            out,
            "{:<24}{:>20}",
            "prefetch_loads", stats.prefetch_loads
        );
        let _ = writeln!(out, "{:<24}{:>20}", "prefetch_hits", stats.prefetch_hits);
        let _ = writeln!(
            out,
            "{:<24}{:>20}",
            "prefetch_skips", stats.prefetch_skips
        );
        out
    }
}

impl VfsFile for PageCacheInfo {
    fn page_cacheable(&self) -> bool {
        false
    }

    fn read_at(&self, offset: u64, mut buf: DVec<u8>) -> VfsResult<(DVec<u8>, usize)> {
        let info = Self::serialize(&Self::stats()?);
        let start = min(offset as usize, info.len());
        let len = min(buf.len(), info.len() - start);
        buf.as_mut_slice()[..len].copy_from_slice(&info.as_bytes()[start..start + len]);
        Ok((buf, len))
    }
}

impl VfsInode for PageCacheInfo {
    fn get_super_block(&self) -> VfsResult<Arc<dyn VfsSuperBlock>> {
        Err(VfsError::NoSys)
    }
    fn node_perm(&self) -> VfsNodePerm {
        VfsNodePerm::empty()
    }
    fn set_attr(&self, _attr: InodeAttr) -> VfsResult<()> {
        Ok(())
    }

    fn get_attr(&self) -> VfsResult<VfsFileStat> {
        Ok(VfsFileStat {
            st_size: INFO_LEN,
            ..Default::default()
        })
    }

    fn inode_type(&self) -> VfsNodeType {
        VfsNodeType::File
    }
}
