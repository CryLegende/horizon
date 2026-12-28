//! Memory that this device writes and the renderer's copies from, so that what a program made needn't pass
//! through the CPU: system memory, exported by one Vulkan device and imported by the other. A [`Block`] of
//! it is held until its last user is done.
use crate::{Error, gpu::Gpu};
use ash::vk;
use std::sync::{Arc, Mutex, PoisonError, atomic::AtomicU32};

/// Parts of the buffer are handed out in multiples of this.
const GRAIN: u64 = 256;
/// Of the exported buffer and the imported one: Vulkan wants both made alike.
#[cfg_attr(not(target_os = "linux"), expect(dead_code))]
pub(crate) const SHARED_USAGE: vk::BufferUsageFlags = vk::BufferUsageFlags::from_raw(
    vk::BufferUsageFlags::TRANSFER_SRC.as_raw() | vk::BufferUsageFlags::TRANSFER_DST.as_raw(),
);

pub struct Shared {
    pub(crate) buffer: crate::gpu::Buffer,
    /// What an import has to know of the allocation: its length and memory type.
    #[cfg_attr(not(target_os = "linux"), expect(dead_code))]
    allocation: (u64, u32),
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
    /// `size` bytes the renderer's device can copy from, where this system has a way for that.
    pub fn shared(self: &Arc<Self>, size: u64) -> Result<Arc<Shared>, Error> {
        if !self.exports {
            return Err("this device can't share memory".into());
        }
        let (buffer, allocation) = self.exported(size)?;
        Ok(Arc::new(Shared {
            buffer,
            allocation,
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
    /// The buffer on `device`, to copy from: None when it is not a Vulkan device of the same graphics card
    /// and driver, or can't import.
    #[cfg(target_os = "linux")]
    pub fn import(self: &Arc<Self>, device: &wgpu::Device) -> Option<wgpu::Buffer> {
        let size = self.buffer.size;
        // SAFETY: the handle is of this buffer's allocation, and the imported buffer and memory are
        // destroyed only when wgpu drops the buffer, which keeps `self` alive until then.
        unsafe {
            let fd = self
                .buffer
                .gpu
                .export(&self.buffer)
                .map_err(|why| log::warn!("Horizon: no shared GPU memory: {why}"))
                .ok()?;
            let hal = device.as_hal::<wgpu::hal::api::Vulkan>()?;
            let instance = hal.shared_instance().raw_instance();
            if self
                .buffer
                .gpu
                .identity_of(instance, hal.raw_physical_device())
                != self.buffer.gpu.uuids()
                || !(hal.enabled_device_extensions()).contains(&ash::khr::external_memory_fd::NAME)
            {
                return None;
            }
            let raw = hal.raw_device().clone();
            let kind = vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD;
            let mut external = vk::ExternalMemoryBufferCreateInfo::default().handle_types(kind);
            let info = vk::BufferCreateInfo::default()
                .size(size)
                .usage(SHARED_USAGE)
                .push_next(&mut external);
            let buffer = raw.create_buffer(&info, None).ok()?;
            let mut import = vk::ImportMemoryFdInfoKHR::default()
                .handle_type(kind)
                .fd(std::os::fd::AsRawFd::as_raw_fd(&fd));
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().buffer(buffer);
            let info = vk::MemoryAllocateInfo::default()
                .allocation_size(self.allocation.0)
                .memory_type_index(self.allocation.1)
                .push_next(&mut import)
                .push_next(&mut dedicated);
            let Ok(memory) = raw.allocate_memory(&info, None) else {
                raw.destroy_buffer(buffer, None);
                return None;
            };
            // The import took the descriptor over.
            std::mem::forget(fd);
            if raw.bind_buffer_memory(buffer, memory, 0).is_err() {
                raw.destroy_buffer(buffer, None);
                raw.free_memory(memory, None);
                return None;
            }
            let keep = self.clone();
            let hal_buffer = wgpu::hal::vulkan::Buffer::from_raw_externally_owned(
                buffer,
                Box::new(move || {
                    raw.destroy_buffer(buffer, None);
                    raw.free_memory(memory, None);
                    drop(keep);
                }),
            );
            drop(hal);
            Some(device.create_buffer_from_hal::<wgpu::hal::api::Vulkan>(
                hal_buffer,
                &wgpu::BufferDescriptor {
                    label: Some("Horizon meshes from the compute device"),
                    size,
                    usage: wgpu::BufferUsages::COPY_SRC,
                    mapped_at_creation: false,
                },
            ))
        }
    }
    #[cfg(not(target_os = "linux"))]
    pub fn import(self: &Arc<Self>, _device: &wgpu::Device) -> Option<wgpu::Buffer> {
        None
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
