//! GPU compositing ported from Stella: one WGSL shader and one `LayerUniforms`
//! mapping serve both the live preview and the export render.
mod params;
mod renderer;

pub use params::LayerUniforms;
pub use renderer::{GpuLayerFrame, GpuPreviewRenderer};
