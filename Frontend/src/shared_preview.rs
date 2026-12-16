// Zero-copy preview presentation.
//
// The wgpu compositor (gpu/renderer.rs, from Stella) renders into a texture that lives in the
// same WGL share group as eframe's OpenGL context. That texture is drawn straight onto the
// preview rectangle with a paint callback: no CPU readback, no second upload.
//
// This mirrors Stella's raylib handoff (backend_bridge.h: PlutoUploadPreviewFrame / PlutoAfterDraw):
//   take      -> verify the texture name is visible here, then wait on the producer fence
//                (glWaitSync) or, if the driver does not share GLsync, finish on WGPU's side
//   draw      -> textured quad inside the preview rect
//   release   -> after the draw is submitted: fence + flush + fenced release, else glFinish + release
// Anything that goes wrong disables sharing for the rest of the run and the readback path
// (the same compositor, pixels via the CPU) takes over.
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Rect};
use eframe::egui_glow;
use eframe::glow::{self, HasContext};

#[cfg(windows)]
use crate::gpu::set_host_gl_context;
use crate::gpu::{GpuPreviewRenderer, SharedGlPreviewFrame};

/// Registers eframe's current WGL context with the compositor. Must run before the first
/// frame is composited, so call it from the app-creation closure before spawning the worker.
pub fn register_host_context() -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Graphics::OpenGL::{wglGetCurrentContext, wglGetCurrentDC};
        let (rc, dc) = unsafe { (wglGetCurrentContext() as usize, wglGetCurrentDC() as usize) };
        if rc == 0 || dc == 0 { return false; }
        HOST.store(rc, std::sync::atomic::Ordering::Release);
        HOST_DC.store(dc, std::sync::atomic::Ordering::Release);
        return set_host_gl_context(rc, dc);
    }
    #[allow(unreachable_code)]
    false
}

#[cfg(windows)]
static HOST: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
#[cfg(windows)]
static HOST_DC: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The backend's release/finish/discard calls lock WGPU's GL context on the calling thread and
/// can leave eframe's own context not current. Make it current again afterwards (Stella's
/// PlutoRestoreHostGl); otherwise the next GL call goes through a dead dispatch table.
pub fn restore_host_gl() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Graphics::OpenGL::{wglGetCurrentContext, wglMakeCurrent};
        use std::sync::atomic::Ordering::Acquire;
        let (rc, dc) = (HOST.load(Acquire), HOST_DC.load(Acquire));
        if rc != 0 && dc != 0 && unsafe { wglGetCurrentContext() as usize } != rc {
            unsafe { wglMakeCurrent(dc as _, rc as _); }
        }
    }
}

/// The frame currently on screen plus slots waiting to be given back to the compositor.
#[derive(Default)]
pub struct Shared {
    pub current: Option<SharedGlPreviewFrame>,
    pending_release: Vec<u64>,
    /// Drivers where GLsync names are not trustworthy across contexts (AMD): glFinish instead.
    avoid_sync: Option<bool>,
    quad: Arc<Mutex<Option<Quad>>>,
}

fn nonzero(id: u32) -> Option<glow::NativeTexture> { std::num::NonZeroU32::new(id).map(glow::NativeTexture) }
fn fence_of(ptr: usize) -> glow::NativeFence { glow::NativeFence(ptr as _) }

impl Shared {
    fn avoid_sync(&mut self, gl: &glow::Context) -> bool {
        *self.avoid_sync.get_or_insert_with(|| {
            let id = unsafe { format!("{} {}", gl.get_parameter_string(glow::VENDOR), gl.get_parameter_string(glow::RENDERER)) }.to_ascii_uppercase();
            id.contains("AMD") || id.contains("ATI")
        })
    }

    /// Takes ownership of a frame the worker rendered. On success it replaces the displayed
    /// frame (the old one is queued for release after the next draw). Returns false when the
    /// frame could not be used; the caller should then fall back to readback.
    pub fn show(&mut self, gl: &glow::Context, frame: SharedGlPreviewFrame) -> bool {
        let bad = frame.texture_id == 0 || frame.width == 0 || frame.height == 0 || frame.slot_token == 0;
        if bad {
            // Never hand a slot back before the producer confirms its writes are done.
            if frame.slot_token != 0 && matches!(GpuPreviewRenderer::finish_shared_gl_frame(frame.slot_token), Ok(true)) {
                let _ = GpuPreviewRenderer::release_shared_gl_frame(frame.slot_token);
            }
            restore_host_gl();
            return false;
        }
        // The name must exist in *this* context. If the share group did not form, a colliding
        // GLuint would sample an unrelated object, so degrade to readback instead.
        let visible = nonzero(frame.texture_id).is_some_and(|t| unsafe { gl.is_texture(t) });
        if !visible {
            let _ = GpuPreviewRenderer::finish_shared_gl_frame(frame.slot_token)
                .map(|done| if done { let _ = GpuPreviewRenderer::release_shared_gl_frame(frame.slot_token); });
            GpuPreviewRenderer::disable_shared_gl();
            restore_host_gl();
            return false;
        }
        let sync_visible = !self.avoid_sync(gl) && frame.ready_fence != 0 && unsafe { gl.is_sync(fence_of(frame.ready_fence)) };
        if sync_visible {
            unsafe { gl.wait_sync(fence_of(frame.ready_fence), 0, glow::TIMEOUT_IGNORED); }
        } else if !matches!(GpuPreviewRenderer::finish_shared_gl_frame(frame.slot_token), Ok(true)) {
            // Synchronisation could not be established; keep the slot rather than race the GPU.
            restore_host_gl();
            return false;
        }
        restore_host_gl();
        if let Some(old) = self.current.replace(frame) { self.queue_release(old.slot_token); }
        true
    }

    /// Stop showing the shared frame (picture ended, or sharing was disabled).
    pub fn clear(&mut self) {
        if let Some(old) = self.current.take() { self.queue_release(old.slot_token); }
    }

    fn queue_release(&mut self, token: u64) {
        if token != 0 && self.pending_release.len() < 3 { self.pending_release.push(token); }
        // Full queue means an ownership bug; the slot is retained (as in Stella) rather than risk a race.
    }

    /// Call at the start of a frame, once the previous frame's draw commands were submitted.
    pub fn after_draw(&mut self, gl: &glow::Context) {
        if self.pending_release.is_empty() { return; }
        let avoid = self.avoid_sync(gl);
        let mut remaining = Vec::new();
        for token in std::mem::take(&mut self.pending_release) {
            let mut released = false;
            if !avoid {
                if let Ok(fence) = unsafe { gl.fence_sync(glow::SYNC_GPU_COMMANDS_COMPLETE, 0) } {
                    unsafe { gl.flush(); }
                    let raw = fence.0 as usize;
                    released = matches!(GpuPreviewRenderer::try_release_shared_gl_frame_with_fence(token, raw), Ok(true));
                    restore_host_gl();
                    // On success the compositor consumed and deleted the fence; otherwise it is ours.
                    if !released { unsafe { gl.delete_sync(fence); } }
                }
            }
            if !released {
                // Some WGL implementations share textures but not GLsync names: finish our sampling first.
                unsafe { gl.finish(); }
                released = matches!(GpuPreviewRenderer::release_shared_gl_frame(token), Ok(true));
                restore_host_gl();
            }
            if !released { remaining.push(token); }
        }
        self.pending_release = remaining;
    }

    /// A shared frame that arrived but is no longer wanted (never sampled).
    pub fn discard(frame: SharedGlPreviewFrame) {
        let _ = GpuPreviewRenderer::discard_shared_gl_frame(frame);
        restore_host_gl();
    }

    /// Paints the current frame into `rect` (already aspect-fitted by the caller).
    pub fn paint(&self, painter: &egui::Painter, rect: Rect) {
        let Some(frame) = self.current else { return };
        let quad = self.quad.clone();
        painter.add(egui::PaintCallback {
            rect,
            callback: Arc::new(egui_glow::CallbackFn::new(move |_info, p| {
                let gl = p.gl();
                let mut slot = quad.lock().unwrap();
                if slot.is_none() { *slot = Quad::new(gl, egui_glow::ShaderVersion::get(gl)); }
                if let (Some(q), Some(tex)) = (slot.as_ref(), nonzero(frame.texture_id)) { q.draw(gl, tex); }
            })),
        });
    }
}

// ---- textured quad -----------------------------------------------------------------

struct Quad { program: glow::Program, vbo: glow::Buffer, vao: Option<glow::VertexArray>, pos: u32, uv: u32, tex: Option<glow::UniformLocation> }

const VS: &str = r#"
#ifdef NEW_IF
#define IN in
#define OUT out
#else
#define IN attribute
#define OUT varying
#endif
IN vec2 a_pos;
IN vec2 a_uv;
OUT vec2 v_uv;
void main() { v_uv = a_uv; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
const FS: &str = r#"
#ifdef GL_ES
precision mediump float;
#endif
#ifdef NEW_IF
#define IN in
out vec4 o_color;
#define FRAG o_color
#define TEX texture
#else
#define IN varying
#define FRAG gl_FragColor
#define TEX texture2D
#endif
IN vec2 v_uv;
uniform sampler2D u_tex;
void main() { FRAG = TEX(u_tex, v_uv); }
"#;

impl Quad {
    fn new(gl: &glow::Context, version: egui_glow::ShaderVersion) -> Option<Self> {
        let new_if = matches!(version, egui_glow::ShaderVersion::Gl140 | egui_glow::ShaderVersion::Es300);
        let head = format!("{}\n{}", version.version_declaration(), if new_if { "#define NEW_IF" } else { "" });
        unsafe {
            let program = gl.create_program().ok()?;
            let mut shaders = Vec::new();
            for (kind, src) in [(glow::VERTEX_SHADER, VS), (glow::FRAGMENT_SHADER, FS)] {
                let sh = gl.create_shader(kind).ok()?;
                gl.shader_source(sh, &format!("{head}\n{src}"));
                gl.compile_shader(sh);
                if !gl.get_shader_compile_status(sh) { return None; }
                gl.attach_shader(program, sh);
                shaders.push(sh);
            }
            gl.link_program(program);
            if !gl.get_program_link_status(program) { return None; }
            for sh in shaders { gl.detach_shader(program, sh); gl.delete_shader(sh); }
            let pos = gl.get_attrib_location(program, "a_pos")?;
            let uv = gl.get_attrib_location(program, "a_uv")?;
            let tex = gl.get_uniform_location(program, "u_tex");
            let vbo = gl.create_buffer().ok()?;
            // x, y, u, v ; the callback viewport is the fitted preview rect, so the quad fills it.
            let verts: [f32; 16] = [-1., 1., 0., 0.,  -1., -1., 0., 1.,  1., 1., 1., 0.,  1., -1., 1., 1.];
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, std::slice::from_raw_parts(verts.as_ptr().cast(), 64), glow::STATIC_DRAW);
            let vao = if new_if { gl.create_vertex_array().ok() } else { None };
            Some(Self { program, vbo, vao, pos, uv, tex })
        }
    }

    fn draw(&self, gl: &glow::Context, texture: glow::NativeTexture) {
        unsafe {
            gl.use_program(Some(self.program));
            gl.active_texture(glow::TEXTURE0);
            gl.bind_texture(glow::TEXTURE_2D, Some(texture));
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, glow::LINEAR as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, glow::CLAMP_TO_EDGE as i32);
            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, glow::CLAMP_TO_EDGE as i32);
            gl.uniform_1_i32(self.tex.as_ref(), 0);
            gl.disable(glow::BLEND);
            gl.bind_vertex_array(self.vao);
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            gl.enable_vertex_attrib_array(self.pos);
            gl.enable_vertex_attrib_array(self.uv);
            gl.vertex_attrib_pointer_f32(self.pos, 2, glow::FLOAT, false, 16, 0);
            gl.vertex_attrib_pointer_f32(self.uv, 2, glow::FLOAT, false, 16, 8);
            gl.draw_arrays(glow::TRIANGLE_STRIP, 0, 4);
            gl.disable_vertex_attrib_array(self.pos);
            gl.disable_vertex_attrib_array(self.uv);
            gl.bind_vertex_array(None);
            gl.bind_texture(glow::TEXTURE_2D, None);
            gl.enable(glow::BLEND);
        }
    }
}
