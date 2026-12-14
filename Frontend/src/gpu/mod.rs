//! GPU compositing from Stella: one WGSL shader and one `LayerUniforms`
//! mapping serve the live preview (zero-copy on Windows) and the export render.
mod params;
mod renderer;

pub use params::LayerUniforms;
pub use renderer::{
    report_shared_gl_fallback, set_host_gl_context, GpuLayerFrame, GpuPreviewRenderer, SharedGlPreviewFrame,
};
