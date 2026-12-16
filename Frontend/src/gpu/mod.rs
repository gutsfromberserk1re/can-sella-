//! GPU compositing from Stella: one WGSL shader and one `LayerUniforms`
//! mapping serve the live preview (zero-copy on Windows) and the export render.
mod params;
mod renderer;

pub use params::{curve_samples, LayerUniforms};
#[cfg(windows)]
pub use renderer::set_host_gl_context;
pub use renderer::{report_shared_gl_fallback, GpuLayerFrame, GpuPreviewRenderer, SharedGlPreviewFrame};
