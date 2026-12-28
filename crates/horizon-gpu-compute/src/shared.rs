//! Host-visible memory shared by completed compute jobs and the CPU upload path.
//! Only the compute device accesses this buffer through Vulkan.
use crate::{Error, gpu::Gpu};
use std::sync::{Arc, Mutex, PoisonError, atomic::AtomicU32};

/// Parts of the buffer are handed out in multiples of this.
const GRAIN: u64 = 256;
pub struct Shared {
    pub(crate) buffer: crate::gpu::Buffer,
    /// The free parts, (start, length), in order.
    free: Mutex<Vec<(u64, u64)>>,
}
/// A part of a [`Shared`] buffer, free again once dropped.
pub struct Block {
    shared: Arc<Shared>,
    at: u64,
    len: u64,
}

impl Gpu {
    /// A pool for completed jobs to hold their results after releasing a frame.
    pub fn shared(self: &Arc<Self>, size: u64) -> Result<Arc<Shared>, Error> {
        self.available()?;
        Ok(Arc::new(Shared {
            buffer: self.buffer(size, true)?,
            free: Mutex::new(vec![(0, size)]),
        }))
    }
}

impl Shared {
    /// A free part of `bytes` bytes, if there is one.
    pub fn alloc(self: &Arc<Self>, bytes: u64) -> Option<Arc<Block>> {
        let len = bytes.max(1).next_multiple_of(GRAIN);
        let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
        let found = free.iter().position(|part| part.1 >= len)?;
        let at = free[found].0;
        free[found] = (at + len, free[found].1 - len);
        if free[found].1 == 0 {
            free.remove(found);
        }
        Some(Arc::new(Block {
            shared: self.clone(),
            at,
            len,
        }))
    }
}

impl Block {
    pub fn shared(&self) -> &Arc<Shared> {
        &self.shared
    }
    /// Where it starts in the shared buffer, in bytes.
    pub fn at(&self) -> u64 {
        self.at
    }
    /// Its words. Not to be read before the run that writes them has ended.
    pub fn words(&self) -> &[AtomicU32] {
        &self.shared.buffer.words()[self.at as usize / 4..][..self.len as usize / 4]
    }
}
impl Drop for Block {
    fn drop(&mut self) {
        if self
            .shared
            .buffer
            .gpu
            .abandoned
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return;
        }
        let free = &mut *(self.shared.free.lock()).unwrap_or_else(PoisonError::into_inner);
        let next = free.partition_point(|part| part.0 < self.at);
        free.insert(next, (self.at, self.len));
        // Joined with what is free beside it.
        if free
            .get(next + 1)
            .is_some_and(|part| self.at + self.len == part.0)
        {
            free[next].1 += free.remove(next + 1).1;
        }
        if next > 0 && free[next - 1].0 + free[next - 1].1 == self.at {
            free[next - 1].1 += free.remove(next).1;
        }
    }
}
