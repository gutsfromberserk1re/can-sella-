//! Stella's native GPU preview renderer. FFmpeg supplies decoded source pixels;
//! all fitting, transform, colour grading, effects and compositing happen in wgpu.
mod params;
mod wgpu_renderer;

pub(crate) use params::resolve_keyframed_props;
pub use params::LayerUniforms;
pub use wgpu_renderer::{
    report_shared_gl_fallback, set_host_gl_context, GpuLayerFrame,
    GpuPreviewRenderer, SharedGlPreviewFrame,
};
