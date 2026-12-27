//! Section uploads of quads the GPU's mesher left in memory this device can copy from
//! (`mesher::SharedSlots`), and how long that memory is held.
use crate::mesher::SharedSlots;
use horizon_gpu_compute::{Block, Shared};
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering::Relaxed},
};

/// A copy to read back in check mode: the buffer it lands in, and what it has to hold.
type Readback = (wgpu::Buffer, Arc<[u8]>);

#[derive(Default)]
pub(super) struct SharedUploads {
    /// The shared buffer this device has imported, or could not.
    imported: Option<(Arc<Shared>, Option<wgpu::Buffer>)>,
    /// What copies were recorded from that are still being recorded, and those handed to a submission.
    recorded: Vec<Arc<Block>>,
    taken: Vec<Arc<Block>>,
    /// The same for check mode's copies of what was copied.
    unread: Vec<Readback>,
    taken_unread: Vec<Readback>,
    /// Copies read back, and those that were wrong.
    read: Arc<[AtomicU64; 2]>,
}
impl SharedUploads {
    /// The recorded copies are being handed to a submission.
    pub fn take(&mut self) {
        self.taken.append(&mut self.recorded);
        self.taken_unread.append(&mut self.unread);
    }
    /// Called once the frame before is submitted, and so everything taken until then is: what it read is
    /// free once the device is done.
    ///
    /// Reaching into `queue` waits for the submit thread, so a frame with nothing to release must not.
    pub fn release(&mut self, queue: &super::submit::Queue) {
        if !self.taken.is_empty() {
            let done = std::mem::take(&mut self.taken);
            queue.on_submitted_work_done(move || drop(done));
        }
        for (buffer, expect) in self.taken_unread.drain(..) {
            let (mapped, read) = (buffer.clone(), self.read.clone());
            buffer
                .slice(..)
                .map_async(wgpu::MapMode::Read, move |result| {
                    if result.is_ok()
                        && let Ok(copied) = mapped.slice(..).get_mapped_range()
                    {
                        compare(&copied, &expect, &read);
                    }
                });
        }
    }
    /// The imported buffer of `block`, and where its bytes start: None where this device can't import it.
    fn source(&mut self, device: &wgpu::Device, block: &Block) -> Option<(&wgpu::Buffer, u64)> {
        let shared = block.shared();
        if !(self.imported.as_ref()).is_some_and(|(was, _)| Arc::ptr_eq(was, shared)) {
            let buffer = shared.import(device);
            if buffer.is_some() {
                log::info!(
                    "Horizon: the GPU's meshes are copied straight into the section buffers"
                );
            }
            self.imported = Some((shared.clone(), buffer));
        }
        let buffer = self.imported.as_ref()?.1.as_ref()?;
        Some((buffer, block.at()))
    }
    /// Puts `mesh`'s slots at byte `to` of `buffer`: a copy on the device, or through `uploads` where it
    /// can't import them.
    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        uploads: &mut super::upload::Uploads,
        encoder: &mut wgpu::CommandEncoder,
        buffer: &wgpu::Buffer,
        to: u64,
        mesh: &SharedSlots,
    ) {
        let (at, bytes) = (u64::from(mesh.at) * 24, u64::from(mesh.slots) * 24);
        if let Some((from, start)) = self.source(device, &mesh.block) {
            encoder.copy_buffer_to_buffer(from, start + at, buffer, to, bytes);
            self.recorded.push(mesh.block.clone());
        } else {
            uploads.buffer(encoder, buffer, to, bytemuck::cast_slice(&mesh.read()));
        }
        if let Some(expect) = &mesh.expect {
            let back = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Horizon mesh copy check"),
                size: bytes,
                usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                mapped_at_creation: false,
            });
            encoder.copy_buffer_to_buffer(buffer, to, &back, 0, bytes);
            self.unread.push((back, expect.clone()));
        }
    }
}

/// Logs a copy that does not hold what it has to, and how many were read back each time that doubled.
fn compare(copied: &[u8], expect: &[u8], read: &[AtomicU64; 2]) {
    let count = read[0].fetch_add(1, Relaxed) + 1;
    if copied != expect && read[1].fetch_add(1, Relaxed) < 8 {
        let at = copied.iter().zip(expect).position(|(a, b)| a != b);
        log::error!(
            "Horizon: the renderer's copy of a mesh is not the GPU's: {} bytes, the first difference at {at:?}",
            expect.len()
        );
    }
    if count.is_power_of_two() {
        let wrong = read[1].load(Relaxed);
        log::info!("Horizon: {count} mesh copies read back, {wrong} wrong");
    }
}
