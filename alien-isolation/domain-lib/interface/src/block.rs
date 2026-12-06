use core::ops::Range;

use downcast_rs::{impl_downcast, DowncastSync};
use gproxy::proxy;
use shared_heap::DVec;

use super::{AlienError, AlienResult};
use crate::{Basic, DeviceBase};

#[proxy(BlkDomainProxy,RwLock,Range<usize>)]
pub trait BlkDeviceDomain: DeviceBase + Basic + DowncastSync {
    fn init(&self, device_info: &Range<usize>) -> AlienResult<()>;
    fn read_block(&self, block: u32, data: DVec<u8>) -> AlienResult<DVec<u8>>;
    /// Read `count` consecutive 512-byte blocks into `data`.
    ///
    /// The default loops over `read_block`; drivers that can issue one
    /// multi-sector request override it.
    fn read_blocks(&self, start: u32, count: u16, mut data: DVec<u8>) -> AlienResult<DVec<u8>> {
        for i in 0..count as usize {
            let lo = i * 512;
            let hi = lo + 512;
            if hi > data.len() {
                return Err(AlienError::EINVAL);
            }
            let chunk = DVec::<u8>::new_uninit(512);
            let chunk = self.read_block(start + i as u32, chunk)?;
            data.as_mut_slice()[lo..hi].copy_from_slice(chunk.as_slice());
        }
        Ok(data)
    }
    fn write_block(&self, block: u32, data: &DVec<u8>) -> AlienResult<usize>;
    fn get_capacity(&self) -> AlienResult<u64>;
    fn flush(&self) -> AlienResult<()>;
}

impl_downcast!(sync  BlkDeviceDomain);
