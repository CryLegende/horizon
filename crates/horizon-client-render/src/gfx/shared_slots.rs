//! Upload completed compute meshes through the renderer's staging buffers and
//! optionally read the destination back to check the copy.
use crate::mesher::SharedSlots;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering::Relaxed},
};

/// A copy to read back in check mode: the buffer it lands in, and what it has to hold.
type Readback = (wgpu::Buffer, Arc<[u8]>);

#[derive(Default)]
pub(super) struct SharedUploads {
    unread: Vec<Readback>,
    taken_unread: Vec<Readback>,
    /// Copies read back, and those that were wrong.
    read: Arc<[AtomicU64; 2]>,
}
impl SharedUploads {
    /// The recorded copies are being handed to a submission.
    pub fn take(&mut self) {
        self.taken_unread.append(&mut self.unread);
    }
    /// Start mapping only after the frame containing the copies has been submitted.
    pub fn release(&mut self) {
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
    pub fn upload(
        &mut self,
        device: &wgpu::Device,
        uploads: &mut super::upload::Uploads,
        encoder: &mut wgpu::CommandEncoder,
        buffer: &wgpu::Buffer,
        to: u64,
        mesh: &SharedSlots,
    ) {
        // The compute fence has completed. Copy via the CPU so the two Vulkan
        // devices never access the same allocation without ownership transfers.
        uploads.buffer(encoder, buffer, to, bytemuck::cast_slice(&mesh.read()));
        if let Some(expect) = &mesh.expect {
            let bytes = u64::from(mesh.slots) * 24;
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
