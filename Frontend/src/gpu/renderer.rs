//! Candela's GPU compositor, ported from Stella's readback path. FFmpeg supplies
//! decoded source pixels; fitting, transform, grading, effects, transitions and
//! layer blending all happen in wgpu. Preview and export share this code.
use std::collections::HashMap;
use std::mem::size_of;
use std::num::NonZeroU64;
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    mpsc, Arc, Mutex, MutexGuard, OnceLock,
};
use std::thread;
use std::time::Duration;

use super::params::LayerUniforms;

// Mapped readbacks submitted but not yet delivered; tells the poller thread when to keep polling.
static PENDING_READBACKS: AtomicUsize = AtomicUsize::new(0);

const SHADER: &str = include_str!("preview.wgsl");
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

/// Evicted source textures kept around for reuse (same size => no driver
/// allocation). Small on purpose so memory stays bounded.
const TEXTURE_POOL_MAX: usize = 2;
/// Previous source frames kept beyond the ones the current composite uses.
/// A fixed large cache could eat hundreds of MiB at 1080p with many layers.
const SOURCE_CACHE_EXTRA: usize = 4;
/// Initial number of layers the shared uniform buffer can hold (grows by x2).
const INITIAL_LAYER_CAPACITY: usize = 16;

struct SourceResources {
    width: u32,
    height: u32,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    /// texture + sampler + the shared (dynamic-offset) uniform buffer. Built
    /// once per texture, so playback no longer creates a bind group per frame.
    bind_group: wgpu::BindGroup,
    /// Composite tick this source was last used on (for LRU eviction).
    last_used: u64,
}

struct ReadbackSlot {
    buffer: Arc<wgpu::Buffer>,
    busy: Arc<AtomicBool>,
}

struct TargetResources {
    width: u32,
    height: u32,
    padded_row: u32,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    ping_texture: wgpu::Texture,
    ping_view: wgpu::TextureView,
    // Three staging buffers let independent preview requests be in flight at
    // once. Mapping completion is driven by the dedicated non-blocking poller.
    readbacks: Vec<ReadbackSlot>,
}


struct RendererState {
    device: Arc<wgpu::Device>,
    queue: Arc<wgpu::Queue>,
    /// Fast standard alpha-composite path used whenever every layer is Normal.
    pipeline: wgpu::RenderPipeline,
    /// Explicit backdrop-sampling shader used only for non-Normal blend modes.
    blend_pipeline: wgpu::RenderPipeline,
    bind_layout: wgpu::BindGroupLayout,
    composite_bind_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    // Source pixels are cached independently from clip/layer uniforms.
    sources: HashMap<String, SourceResources>,
    texture_pool: Vec<SourceResources>,
    target: Option<TargetResources>,
    // One uniform buffer for every layer of a frame, selected with a dynamic offset.
    uniform_buffer: wgpu::Buffer,
    uniform_capacity: usize,
    uniform_stride: usize,
    uniform_scratch: Vec<u8>,
    tick: u64,
    // Wakes the readback poller thread after a frame that needs a mapped readback is submitted.
    poll_wake: mpsc::Sender<()>,
}

fn create_uniform_buffer(device: &wgpu::Device, stride: usize, capacity: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Candela shared layer uniforms"),
        size: (stride * capacity) as u64,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn make_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    view: &wgpu::TextureView,
    uniforms: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Candela source bind group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: uniforms,
                    offset: 0,
                    size: NonZeroU64::new(size_of::<LayerUniforms>() as u64),
                }),
            },
        ],
    })
}

fn make_composite_bind_group(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    sampler: &wgpu::Sampler,
    view: &wgpu::TextureView,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("Candela blend-mode backdrop bind group"),
        layout,
        entries: &[
            wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) },
            wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) },
        ],
    })
}

impl RendererState {
    fn create_source(&self, width: u32, height: u32) -> SourceResources {
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Candela shared preview source texture"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let bind_group = make_bind_group(&self.device, &self.bind_layout, &self.sampler, &view, &self.uniform_buffer);
        SourceResources { width, height, texture, view, bind_group, last_used: 0 }
    }

    /// Grow the shared uniform buffer if needed. Bind groups reference the
    /// buffer, so every existing one (cached and pooled) is rebuilt. Rare.
    fn ensure_uniform_capacity(&mut self, layers: usize) {
        if layers <= self.uniform_capacity {
            return;
        }
        let capacity = layers.next_power_of_two();
        let buffer = create_uniform_buffer(&self.device, self.uniform_stride, capacity);
        {
            let Self { device, bind_layout, sampler, sources, texture_pool, .. } = &mut *self;
            for s in sources.values_mut().chain(texture_pool.iter_mut()) {
                s.bind_group = make_bind_group(device, bind_layout, sampler, &s.view, &buffer);
            }
        }
        self.uniform_buffer = buffer;
        self.uniform_capacity = capacity;
    }
}

// The result (including a failure) is cached: on machines where no adapter
// exists we report the error cheaply instead of re-probing the GPU every frame.
static GPU: OnceLock<Result<Mutex<RendererState>, String>> = OnceLock::new();

fn state() -> Result<&'static Mutex<RendererState>, String> {
    GPU.get_or_init(|| init_state().map(Mutex::new)).as_ref().map_err(|e| e.clone())
}

fn lock_renderer_state() -> Result<MutexGuard<'static, RendererState>, String> {
    let mutex = state()?;
    Ok(mutex.lock().unwrap_or_else(|poisoned| { mutex.clear_poison(); poisoned.into_inner() }))
}

fn init_state() -> Result<RendererState, String> {
    pollster::block_on(async {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor { backends: wgpu::Backends::all(), ..Default::default() });
        let adapter = instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: None,
            force_fallback_adapter: false,
        }).await.ok_or_else(|| "wgpu could not find a usable GPU adapter".to_string())?;
        let info = adapter.get_info();
        eprintln!("wgpu adapter: {} | backend: {:?} | type: {:?}", info.name, info.backend, info.device_type);

        let (device, queue) = adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("Candela preview device"),
            required_features: wgpu::Features::empty(),
            required_limits: adapter.limits(),
        }, None).await.map_err(|e| format!("wgpu device creation failed: {e}"))?;
        let device = Arc::new(device);
        let queue = Arc::new(queue);

        // Native wgpu backends require Device::poll to drive map_async callbacks.
        // Maintain::Wait is never used (it would block queue submission on the GPU).
        // The poller sleeps while no readback is outstanding on every backend; the
        // 8 ms timeout is only a safety net if a wake-up is missed. This keeps an
        // idle editor from waking a GPU driver hundreds of times per second.
        let poll_device = Arc::clone(&device);
        let (poll_wake, wake_rx) = mpsc::channel::<()>();
        thread::Builder::new()
            .name("candela-wgpu-readback-poller".into())
            .spawn(move || loop {
                // Check more often only while a map callback is outstanding. The
                // normal idle path sleeps for 8 ms and performs no device polling.
                let timeout = if PENDING_READBACKS.load(Ordering::Acquire) == 0 {
                    Duration::from_millis(8)
                } else {
                    Duration::from_millis(2)
                };
                if let Err(mpsc::RecvTimeoutError::Disconnected) = wake_rx.recv_timeout(timeout) {
                    break;
                }
                while wake_rx.try_recv().is_ok() {}
                if PENDING_READBACKS.load(Ordering::Acquire) != 0 {
                    // A single poll per wake/timeout prevents a stalled or sleeping
                    // GPU from trapping this helper in a long busy-poll burst.
                    poll_device.poll(wgpu::Maintain::Poll);
                }
            })
            .map_err(|e| format!("could not start WGPU readback poller: {e}"))?;

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("Candela real-time video compositor shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Candela preview bind group layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let composite_bind_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("Candela accumulated-frame sampler layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("Candela blend-mode composite pipeline layout"),
            bind_group_layouts: &[&bind_layout, &composite_bind_layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Candela standard alpha compositor"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState { module: &shader, entry_point: "vs_main", buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: "fs_main",
                targets: &[Some(wgpu::ColorTargetState {
                    format: FORMAT,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
        });
        let blend_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Candela explicit GPU blend-mode compositor"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState { module: &shader, entry_point: "vs_main", buffers: &[] },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: "fs_composite",
                targets: &[Some(wgpu::ColorTargetState {
                    format: FORMAT,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("Candela preview linear sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            ..Default::default()
        });

        // Dynamic uniform offsets must be multiples of the device alignment.
        let align = (device.limits().min_uniform_buffer_offset_alignment as usize).max(1);
        let uniform_stride = size_of::<LayerUniforms>().div_ceil(align) * align;
        let uniform_buffer = create_uniform_buffer(&device, uniform_stride, INITIAL_LAYER_CAPACITY);


        Ok::<_, String>(RendererState {
            device, queue, pipeline, blend_pipeline, bind_layout, composite_bind_layout, sampler,
            sources: HashMap::new(),
            texture_pool: Vec::new(),
            target: None,
            poll_wake,
            uniform_buffer,
            uniform_capacity: INITIAL_LAYER_CAPACITY,
            uniform_stride,
            uniform_scratch: Vec::new(),
            tick: 0,
        })
    })
}

pub struct GpuLayerFrame<'a> {
    /// Layer identity retained for caller-side diagnostics and stable tracing;
    /// the compositor currently keys reusable textures by `source_key`.
    #[allow(dead_code)]
    pub key: &'a str,
    /// Identity of the decoded source frame, shared by duplicate clip layers.
    pub source_key: &'a str,
    pub pixels: &'a [u8],
    pub width: u32,
    pub height: u32,
    pub uniforms: LayerUniforms,
}

pub struct GpuPreviewRenderer;
impl GpuPreviewRenderer {
    /// Composites `layers` bottom-to-top into a `tw` x `th` RGBA8 frame and
    /// blocks until the readback completes.
    pub fn composite_rgba(layers: &[GpuLayerFrame<'_>], tw: u32, th: u32) -> Result<Vec<u8>, String> {
        let receiver = Self::composite_rgba_async(layers, tw, th)?;
        receiver.recv().map_err(|e| format!("GPU readback channel closed: {e}"))?
    }

    /// Submit the GPU composite and return immediately with a receiver for its
    /// readback. The command queue is ordered, each request gets its own staging
    /// buffer, and the WGPU state mutex is released before GPU completion.
    /// This allows the next preview worker to decode and submit another frame
    /// while the previous readback is still in flight.
    pub fn composite_rgba_async(
        layers: &[GpuLayerFrame<'_>],
        tw: u32,
        th: u32,
    ) -> Result<mpsc::Receiver<Result<Vec<u8>, String>>, String> {
        if tw == 0 || th == 0 { return Err("GPU preview dimensions must be nonzero".into()); }
        for layer in layers {
            if layer.width == 0 || layer.height == 0 { return Err("GPU layer dimensions must be nonzero".into()); }
            let expected = layer.width as usize * layer.height as usize * 4;
            if layer.pixels.len() != expected {
                return Err(format!("Decoded layer is {} bytes; expected {expected}", layer.pixels.len()));
            }
        }
        let mut guard = lock_renderer_state()?;
        // Reborrow once so disjoint fields can be borrowed independently.
        let r = &mut *guard;

        // Return an error instead of a wgpu validation panic on oversized input.
        let max_dim = r.device.limits().max_texture_dimension_2d;
        if tw > max_dim || th > max_dim || layers.iter().any(|l| l.width > max_dim || l.height > max_dim) {
            return Err(format!("GPU texture dimension exceeds device limit of {max_dim}"));
        }

        // Pack every layer's uniforms at its dynamic-offset slot. Padding bytes
        // stay zero, so this buffer doubles as the uniform part of the frame
        // signature.
        r.ensure_uniform_capacity(layers.len());
        let stride = r.uniform_stride;
        let ubytes = size_of::<LayerUniforms>();
        r.uniform_scratch.clear();
        r.uniform_scratch.resize(stride * layers.len(), 0);
        for (i, layer) in layers.iter().enumerate() {
            let u = layer.uniforms.with_sizes(layer.width, layer.height, tw, th);
            r.uniform_scratch[i * stride..i * stride + ubytes].copy_from_slice(bytemuck::bytes_of(&u));
        }

        if r.target.as_ref().is_none_or(|t| t.width != tw || t.height != th) {
            let texture = r.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Candela persistent preview target"),
                size: wgpu::Extent3d { width: tw, height: th, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let view = texture.create_view(&Default::default());
            let ping_texture = r.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("Candela persistent preview blend ping-pong target"),
                size: wgpu::Extent3d { width: tw, height: th, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            });
            let ping_view = ping_texture.create_view(&Default::default());
            let align = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
            let padded_row = (tw * 4 + align - 1) & !(align - 1);
            // Four slots (instead of three) absorb a late frame without "all slots busy" drops.
            let readbacks = (0..4).map(|slot| ReadbackSlot {
                buffer: Arc::new(r.device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some(match slot { 0 => "Candela preview readback slot 0", 1 => "Candela preview readback slot 1", 2 => "Candela preview readback slot 2", _ => "Candela preview readback slot 3" }),
                    size: padded_row as u64 * th as u64,
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                })),
                busy: Arc::new(AtomicBool::new(false)),
            }).collect();
            r.target = Some(TargetResources { width: tw, height: th, padded_row, texture, view,
                                               ping_texture, ping_view, readbacks });
        }

        // Upload layer uniforms: one write for the whole frame.
        if !r.uniform_scratch.is_empty() {
            r.queue.write_buffer(&r.uniform_buffer, 0, &r.uniform_scratch);
        }

        r.tick += 1;
        let tick = r.tick;
        let mut active_sources = 0usize;

        for layer in layers {
            // A source-frame texture is uploaded once, regardless of how many
            // timeline clips reference it. An existing key is already populated
            // with the same RGBA (dimensions are checked defensively).
            let cached = match r.sources.get_mut(layer.source_key) {
                Some(s) if s.width == layer.width && s.height == layer.height => {
                    if s.last_used != tick {
                        s.last_used = tick;
                        active_sources += 1;
                    }
                    true
                }
                _ => false,
            };
            if cached { continue; }

            // Prefer recycling an evicted texture of the same size: avoids a
            // driver allocation per frame. write_texture overwrites every
            // texel, so the result is identical to a fresh texture. Its bind
            // group stays valid too (same view, same shared uniform buffer).
            let pooled_index = r.texture_pool.iter()
                .position(|s| s.width == layer.width && s.height == layer.height);
            let mut source = match pooled_index {
                Some(index) => r.texture_pool.swap_remove(index),
                None => r.create_source(layer.width, layer.height),
            };
            source.last_used = tick;
            r.queue.write_texture(
                wgpu::ImageCopyTexture { texture: &source.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                layer.pixels,
                wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(layer.width * 4), rows_per_image: Some(layer.height) },
                wgpu::Extent3d { width: layer.width, height: layer.height, depth_or_array_layers: 1 },
            );
            r.sources.insert(layer.source_key.to_owned(), source);
            active_sources += 1;
        }

        // Evict the least-recently-used inactive sources beyond the working set
        // (previously the victims were arbitrary HashMap order, which could
        // drop the newest frame and keep a stale one). Never evicts a source
        // used by this composite.
        while r.sources.len() > active_sources + SOURCE_CACHE_EXTRA {
            let oldest = r.sources.iter()
                .filter(|(_, s)| s.last_used != tick)
                .min_by_key(|(_, s)| s.last_used)
                .map(|(k, _)| k.clone());
            let Some(oldest) = oldest else { break };
            if let Some(source) = r.sources.remove(&oldest) {
                if r.texture_pool.len() < TEXTURE_POOL_MAX {
                    r.texture_pool.push(source);
                }
            }
        }

        let target = r.target.as_ref().expect("persistent target initialized");
        let slot_index = target.readbacks.iter().position(|slot| {
            slot.busy.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok()
        }).ok_or_else(|| "All WGPU preview readback slots are busy".to_owned())?;
        let readback = Arc::clone(&target.readbacks[slot_index].buffer);
        let slot_busy = Arc::clone(&target.readbacks[slot_index].busy);
        let padded_row = target.padded_row;
        let mut encoder = r.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("Candela asynchronous preview encoder") });
        let use_custom_blend = layers.iter().any(|layer| layer.uniforms.fx2[1].round() as i32 != 0);
        if use_custom_blend {
            /* Non-Normal modes need the already-composited backdrop, so use
               explicit ping-pong sampling only for those frames. */
            {
                let _clear = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("Candela initialize blend backdrop"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target.view, resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    })], depth_stencil_attachment: None, occlusion_query_set: None, timestamp_writes: None,
                });
            }
            let mut previous_is_output = true;
            for (i, layer) in layers.iter().enumerate() {
                let Some(source) = r.sources.get(layer.source_key) else { continue; };
                let (destination_view, backdrop_view) = if previous_is_output {
                    (&target.ping_view, &target.view)
                } else {
                    (&target.view, &target.ping_view)
                };
                let backdrop_group = make_composite_bind_group(&r.device, &r.composite_bind_layout, &r.sampler, backdrop_view);
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("Candela GPU blend-mode layer pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: destination_view, resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: None, occlusion_query_set: None, timestamp_writes: None,
                });
                pass.set_pipeline(&r.blend_pipeline);
                pass.set_bind_group(0, &source.bind_group, &[(i * stride) as u32]);
                pass.set_bind_group(1, &backdrop_group, &[]);
                pass.draw(0..3, 0..1);
                drop(pass);
                previous_is_output = !previous_is_output;
            }
            if !previous_is_output {
                encoder.copy_texture_to_texture(
                    wgpu::ImageCopyTexture { texture: &target.ping_texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                    wgpu::ImageCopyTexture { texture: &target.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                    wgpu::Extent3d { width: tw, height: th, depth_or_array_layers: 1 },
                );
            }
        } else {
            let idle_backdrop_group = make_composite_bind_group(&r.device, &r.composite_bind_layout, &r.sampler, &target.ping_view);
            /* Normal layers keep the original one-pass GPU alpha blend: no
               ping-pong target, backdrop sampling or extra render pass. */
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Candela fast standard preview composite"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.view, resolve_target: None,
                    ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None, occlusion_query_set: None, timestamp_writes: None,
            });
            pass.set_pipeline(&r.pipeline);
            // The pipeline layout has a second (backdrop) group; wgpu requires every
            // group in the layout to be bound even if fs_main never samples it. Bind
            // the idle ping texture (not the attachment) to avoid a usage conflict.
            pass.set_bind_group(1, &idle_backdrop_group, &[]);
            for (i, layer) in layers.iter().enumerate() {
                let Some(source) = r.sources.get(layer.source_key) else { continue; };
                pass.set_bind_group(0, &source.bind_group, &[(i * stride) as u32]);
                pass.draw(0..3, 0..1);
            }
        }
        encoder.copy_texture_to_buffer(
            wgpu::ImageCopyTexture { texture: &target.texture, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            wgpu::ImageCopyBuffer { buffer: &readback, layout: wgpu::ImageDataLayout { offset: 0, bytes_per_row: Some(padded_row), rows_per_image: Some(th) } },
            wgpu::Extent3d { width: tw, height: th, depth_or_array_layers: 1 },
        );
        r.queue.submit(Some(encoder.finish()));

        let (tx, rx) = mpsc::channel();
        let callback_buffer = Arc::clone(&readback);
        let row_bytes = tw as usize * 4;
        let padded_row_usize = padded_row as usize;
        let total = row_bytes * th as usize;
        PENDING_READBACKS.fetch_add(1, Ordering::AcqRel);
        readback.slice(..).map_async(wgpu::MapMode::Read, move |map_result| {
            PENDING_READBACKS.fetch_sub(1, Ordering::AcqRel);
            let result = match map_result {
                Ok(()) => {
                    let mapped = callback_buffer.slice(..).get_mapped_range();
                    let mut pixels = Vec::new();
                    pixels.clear();
                    if pixels.capacity() < total { pixels.reserve(total); }
                    if padded_row_usize == row_bytes {
                        pixels.extend_from_slice(&mapped[..total]);
                    } else {
                        for y in 0..th as usize {
                            pixels.extend_from_slice(&mapped[y * padded_row_usize..y * padded_row_usize + row_bytes]);
                        }
                    }
                    drop(mapped);
                    callback_buffer.unmap();
                    Ok(pixels)
                }
                Err(error) => Err(format!("GPU readback mapping failed: {error}")),
            };
            slot_busy.store(false, Ordering::Release);
            let _ = tx.send(result);
        });
        // Wake the poller only now: map_async is registered, so the callback fires as soon as
        // the GPU finishes this frame.
        let _ = r.poll_wake.send(());
        // The renderer lock is deliberately released here. Other preview tasks
        // may submit work and use the other readback slots while this one maps.
        drop(guard);
        Ok(rx)
    }
}
