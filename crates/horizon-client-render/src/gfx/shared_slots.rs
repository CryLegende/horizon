//! Section uploads of quads the GPU's mesher left in memory this device can copy from
//! (`mesher::SharedSlots`), and how long that memory is held.
use crate::mesher::SharedSlots;
use horizon_gpu_compute::{Block, Shared};
use std::sync::Arc;

#[derive(Default)]
pub(super) struct SharedUploads {
    /// The shared buffer this device has imported, or could not.
    imported: Option<(Arc<Shared>, Option<wgpu::Buffer>)>,
    /// What copies were recorded from since the last submission, and before it.
    recorded: Vec<Arc<Block>>,
    submitted: Vec<Arc<Block>>,
}
impl SharedUploads {
    /// Called as the recorded copies are taken to be submitted: what the submission before that one read
    /// is free once the device is done.
    pub fn rotate(&mut self, queue: &wgpu::Queue) {
        let done = std::mem::replace(&mut self.submitted, std::mem::take(&mut self.recorded));
        if !done.is_empty() {
            queue.on_submitted_work_done(move || drop(done));
        }
    }
    /// The imported buffer of `block`, and where its bytes start: None where this device can't import it.
    fn source(&mut self, device: &wgpu::Device, block: &Block) -> Option<(&wgpu::Buffer, u64)> {
        let shared = block.shared();
        if !(self.imported.as_ref()).is_some_and(|(was, _)| Arc::ptr_eq(was, shared)) {
            let buffer = shared.import(device);
            if buffer.is_some() {
                log::info!("Horizon: the GPU's meshes are copied straight into the section buffers");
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
    }
}
