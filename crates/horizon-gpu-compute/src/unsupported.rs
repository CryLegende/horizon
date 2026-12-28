//! Where there is no Vulkan: every program is refused, and the CPU does the work.
use crate::{Error, Program, Step};
use std::{convert::Infallible, path::Path, sync::Arc, sync::atomic::AtomicU32};

pub struct Gpu(Infallible);
impl Gpu {
    pub fn get(_cache: &Path) -> Result<Arc<Self>, Error> {
        Err("this system has no Vulkan".into())
    }
    pub fn refuse(&self, _program: u64) {
        match self.0 {}
    }
    pub fn name(&self) -> &str {
        match self.0 {}
    }
    pub fn shared(self: &Arc<Self>, _size: u64) -> Result<Arc<Shared>, Error> {
        match self.0 {}
    }
}
pub struct Frame(Infallible);
impl Frame {
    pub fn words(&self, _name: &str) -> &[AtomicU32] {
        match self.0 {}
    }
}
pub struct Shared(Infallible);
impl Shared {
    pub fn alloc(self: &Arc<Self>, _bytes: u64) -> Option<Arc<Block>> {
        match self.0 {}
    }
    pub fn import(self: &Arc<Self>, _device: &wgpu::Device) -> Option<wgpu::Buffer> {
        match self.0 {}
    }
}
pub struct Block(Infallible);
impl Block {
    pub fn shared(&self) -> &Arc<Shared> {
        match self.0 {}
    }
    pub fn at(&self) -> u64 {
        match self.0 {}
    }
    pub fn words(&self) -> &[AtomicU32] {
        match self.0 {}
    }
}
pub type Elsewhere<'a> = dyn FnMut(&str, u64) -> Option<Arc<Block>> + 'a;
pub struct Kit(Infallible);
impl Kit {
    pub fn open(_gpu: &Arc<Gpu>, _program: Program) -> Result<Self, Error> {
        Err("this system has no Vulkan".into())
    }
    pub fn gpu(&self) -> &Arc<Gpu> {
        match self.0 {}
    }
    pub fn twin(&self) -> Result<Self, Error> {
        match self.0 {}
    }
    pub fn run_into(
        &mut self,
        _frame: &Frame,
        _used: &[(&str, u64)],
        _elsewhere: &mut Elsewhere<'_>,
    ) -> Result<Vec<u64>, Error> {
        match self.0 {}
    }
    pub fn wake(&mut self) -> Result<Vec<Arc<Frame>>, Error> {
        match self.0 {}
    }
    pub fn times(&self) -> Vec<f64> {
        match self.0 {}
    }
    pub fn sleep(&mut self) {
        match self.0 {}
    }
    pub fn proven(&self) -> bool {
        match self.0 {}
    }
    pub fn prove(&mut self) {
        match self.0 {}
    }
    pub fn refuse(&mut self) {
        match self.0 {}
    }
    pub fn run(&mut self, _frame: &Frame, _used: &[(&str, u64)]) -> Result<Vec<u64>, Error> {
        match self.0 {}
    }
    pub fn run_steps(
        &mut self,
        _steps: &mut Vec<Step>,
        _frame: &Frame,
        _used: &[(&str, u64)],
    ) -> Result<Vec<u64>, Error> {
        match self.0 {}
    }
}
