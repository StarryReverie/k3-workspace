use downcast_rs::{impl_downcast, DowncastSync};
use gproxy::{no_check, proxy};
use shared_heap::DVec;

use super::{AlienError, AlienResult};
use crate::{Basic, DeviceBase};

#[proxy(ShadowBlockDomainProxy, SRCU, String)]
pub trait ShadowBlockDomain: DeviceBase + Basic + DowncastSync {
    fn init(&self, blk_domain: &str) -> AlienResult<()>;
    #[no_check]
    fn read_block(&self, block: u32, data: DVec<u8>) -> AlienResult<DVec<u8>>;
    /// Read `count` consecutive 512-byte blocks. The default loops over
    /// `read_block`; the real drivers can issue a single request.
    #[no_check]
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
    #[no_check]
    fn write_block(&self, block: u32, data: &DVec<u8>) -> AlienResult<usize>;
    #[no_check]
    fn get_capacity(&self) -> AlienResult<u64>;
    #[no_check]
    fn flush(&self) -> AlienResult<()>;
}

impl_downcast!(sync  ShadowBlockDomain);
