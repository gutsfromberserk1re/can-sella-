//! Small C ABI surface for the native raylib UI.
//!
//! UI edits use synchronous, low-cost timeline calls. Media inspection and
//! preview jobs use submit/poll so FFmpeg never stalls the drawing thread.

use pluto_timeline_core::{Clip, Timeline, TrackId};
use serde_json::{json, Value};
mod decoder;
mod filters;
mod models;
mod transcription;
mod renderer;
use decoder::{DecodedFrame, DecoderPool};
use renderer::{GpuLayerFrame, GpuPreviewRenderer, LayerUniforms, SharedGlPreviewFrame};
use std::{
    collections::{hash_map::DefaultHasher, HashMap, VecDeque},
    cell::Cell,
    ffi::{CStr, CString},
    hash::{Hash, Hasher},
    io::{Read, Write},
    os::raw::c_char,
    panic::{catch_unwind, AssertUnwindSafe},
    process::{Child, ChildStdout, Stdio},
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        mpsc::{self, Receiver, Sender, TryRecvError},
        Arc, Condvar, Mutex, OnceLock,
    },
    thread,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

struct Backend {
    timeline: Mutex<Timeline>,
    /// One undo snapshot for an entire inspector/keyframe drag, not one per UI frame.
    property_edit: Mutex<Option<Timeline>>,
    undo: Mutex<Vec<Timeline>>,
    redo: Mutex<Vec<Timeline>>,
    next_task: AtomicU64,
    task_tx: Sender<(u64, Value)>,
    preview_task_txs: Vec<Sender<(u64, Value)>>,
    preview_next_worker: AtomicU64,
    proxy_task_tx: Sender<(u64, Value)>,
    model_task_tx: Sender<(u64, String, Arc<std::sync::atomic::AtomicBool>)>,
    transcription_task_tx: Sender<(u64, Value, Arc<std::sync::atomic::AtomicBool>)>,
    model_cancellations: Arc<Mutex<HashMap<u64, Arc<std::sync::atomic::AtomicBool>>>>,
    event_rx: Mutex<Receiver<String>>,
    preview_inflight: Arc<AtomicUsize>,
}

static BACKEND: OnceLock<Backend> = OnceLock::new();
static PREVIEW_RESTARTS: AtomicU64 = AtomicU64::new(0);
static PREVIEW_PROXY_CLIPS: AtomicU64 = AtomicU64::new(0);
static PREVIEW_ORIGINAL_CLIPS: AtomicU64 = AtomicU64::new(0);
/// Preview telemetry. PATH: 0 = none yet, 1 = WGPU compositor.
/// A visual decode/composite failure is reported as an error; there is no FFmpeg visual fallback.
static PREVIEW_PATH: AtomicU64 = AtomicU64::new(0);
/// Last WGPU preview failure reason: 0 = none, 4 = missing/empty source,
/// 5 = decoder error, 6 = GPU composite error.
static PREVIEW_FALLBACK_REASON: AtomicU64 = AtomicU64::new(0);
thread_local! {
    // Per-preview-worker metrics: concurrent render workers must not overwrite
    // each other's F3 telemetry between a frame finishing and its event publish.
    static PREVIEW_COMPOSITE_US: Cell<u64> = const { Cell::new(0) };
    static PREVIEW_TRANSFER_US: Cell<u64> = const { Cell::new(0) };
    static PREVIEW_CONVERT_US: Cell<u64> = const { Cell::new(0) };
    static PREVIEW_PUBLISH_US: Cell<u64> = const { Cell::new(0) };
}
fn note_wgpu_preview_failure(reason: u64, detail: impl Into<String>) -> Result<Option<PreviewRenderResult>, String> {
    PREVIEW_FALLBACK_REASON.store(reason, Ordering::Relaxed);
    Err(format!("WGPU preview failed (reason {reason}): {}. FFmpeg visual fallback is disabled to preserve preview/export consistency.", detail.into()))
}
static MEDIA_PROXIES: OnceLock<Mutex<HashMap<String, std::path::PathBuf>>> = OnceLock::new();
static PREVIEW_FRAMES: OnceLock<Mutex<HashMap<u64, PreviewFrame>>> = OnceLock::new();
static PREVIEW_SHARED_GL_FRAMES: OnceLock<Mutex<HashMap<u64, SharedGlPreviewEntry>>> = OnceLock::new();
static PREVIEW_FRAME_POOL: OnceLock<Mutex<Vec<Vec<u8>>>> = OnceLock::new();
static TIMELINE_REVISION: AtomicU64 = AtomicU64::new(1);
/// Latest timeline as an immutable `Arc`. Preview requests used to clone the
/// whole timeline, serialize it to JSON on the UI thread, and re-parse it on the
/// worker for *every frame*. Now the snapshot is rebuilt only when the timeline
/// actually changed, and playback frames just clone the `Arc`.
static PREVIEW_SNAPSHOT: OnceLock<Mutex<Option<(u64, Arc<Timeline>)>>> = OnceLock::new();

const PREVIEW_WORKERS: usize = 1;
const MAX_PREVIEW_IN_FLIGHT: usize = 1;
const MAX_STORED_PREVIEW_FRAMES: usize = 8;

struct PreviewFrame {
    request_id: u64,
    width: u32,
    height: u32,
    at: f64,
    pixels: Vec<u8>,
}

struct SharedGlPreviewEntry {
    request_id: u64,
    at: f64,
    frame: SharedGlPreviewFrame,
}

// Legacy FFmpeg preview stream retained for compatibility/debug comparison.
// The active preview path is the per-clip decoder + WGPU compositor.
#[allow(dead_code)]
struct PreviewStream {
    signature: u64,
    width: u32,
    height: u32,
    fps: u32,
    origin_index: u64,
    child: Child,
    ring: Arc<FrameRing>,
    script: std::path::PathBuf,
    next_index: u64,
    last_index: Option<u64>,
}

/* Decode-ahead ring. A reader thread drains FFmpeg's pipe continuously into this
   bounded queue so the preview request path normally finds its frame already
   waiting instead of blocking on the decoder. When the ring is full the reader
   stops reading, the pipe fills, and FFmpeg itself backs off. */
// Backing storage for the retained legacy FFmpeg preview reader.
#[allow(dead_code)]
struct RingState {
    frames: VecDeque<(u64, Vec<u8>)>,
    free: Vec<Vec<u8>>,
    closed: bool,
    ended: bool,
}

#[allow(dead_code)]
struct FrameRing {
    state: Mutex<RingState>,
    changed: Condvar,
    capacity: usize,
}

#[allow(dead_code)] // Kept with the legacy stream implementation; not used by WGPU preview.
fn preview_reader(mut stdout: ChildStdout, ring: Arc<FrameRing>, frame_bytes: usize) {
    let mut index = 0u64;
    loop {
        let mut buf = {
            let Ok(mut st) = ring.state.lock() else { return; };
            while st.frames.len() >= ring.capacity && !st.closed {
                st = match ring.changed.wait(st) { Ok(guard) => guard, Err(_) => return };
            }
            if st.closed { return; }
            st.free.pop().unwrap_or_default()
        };
        buf.resize(frame_bytes, 0);
        if stdout.read_exact(&mut buf).is_err() {
            if let Ok(mut st) = ring.state.lock() { st.ended = true; }
            ring.changed.notify_all();
            return;
        }
        {
            let Ok(mut st) = ring.state.lock() else { return; };
            if st.closed { return; }
            st.frames.push_back((index, buf));
        }
        index += 1;
        ring.changed.notify_all();
    }
}

impl Drop for PreviewStream {
    fn drop(&mut self) {
        if let Ok(mut st) = self.ring.state.lock() { st.closed = true; }
        self.ring.changed.notify_all();
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_file(&self.script);
    }
}

#[derive(Clone)]
struct DecodeSource {
    /// Stable timeline clip identity; each clip maintains its own decode cursor.
    stream_key: String,
    path: String,
    source_time: f64,
    remaining: f64,
    /// Per-layer decode width. Small picture-in-picture layers should not
    /// force a full-resolution decode when they occupy only a fraction of the canvas.
    max_width: u32,
    /// Still-image items are decoded once and reused for all timeline times.
    is_still_image: bool,
}

struct ClipDecodeTask {
    source: DecodeSource,
    fps: f64,
    /// Decode ahead only while the transport is playing (Yoru's worker idles
    /// when paused/scrubbing); look-ahead during a scrub only delays the next seek.
    prefetch: bool,
    /// Explicit frame-step (arrow keys): cache the frames before a seek target.
    stepping: bool,
}

struct DecodeTask {
    sources: Vec<DecodeSource>,
    fps: f64,
    prefetch: bool,
    stepping: bool,
}

struct ClipDecodeResult {
    frame: DecodedFrame,
    decode_ms: f64,
    transfer_us: u64,
    convert_us: u64,
    prefetched_frames: usize,
}

struct DecodeBatch {
    frames: Vec<DecodedFrame>,
    decode_ms: f64,
    transfer_us: u64,
    convert_us: u64,
    prefetched_frames: usize,
}

/// Each active timeline clip owns a decoder thread and a small private work
/// queue.  A preview frame dispatches all source requests first, then gathers
/// their results, so independent video layers decode concurrently instead of
/// waiting for one another on a single FFmpeg worker.
struct ClipDecodeWorker {
    requests: mpsc::SyncSender<ClipDecodeTask>,
    replies: Receiver<Result<ClipDecodeResult, String>>,
}

impl ClipDecodeWorker {
    fn new(stream_key: String, shared_cache: Arc<Mutex<decoder::SharedFrameCache>>) -> Self {
        let thread_suffix: String = stream_key.chars().take(12).collect();
        let (request_tx, request_rx) = mpsc::sync_channel::<ClipDecodeTask>(1);
        let (reply_tx, reply_rx) = mpsc::sync_channel::<Result<ClipDecodeResult, String>>(1);
        thread::Builder::new()
            .name(format!("stella-decode-{thread_suffix}"))
            .spawn(move || clip_decode_loop(request_rx, reply_tx, shared_cache))
            .expect("failed to start per-clip Stella decoder");
        Self { requests: request_tx, replies: reply_rx }
    }
}

fn clip_decode_loop(
    requests: Receiver<ClipDecodeTask>,
    replies: mpsc::SyncSender<Result<ClipDecodeResult, String>>,
    shared_cache: Arc<Mutex<decoder::SharedFrameCache>>,
) {
    // Every clip keeps an independent sequential decoder, while decoded pixels
    // are shared in one bounded cache across clips and both render workers.
    let mut pool = DecoderPool::with_shared_cache(shared_cache);
    let mut pending: Option<ClipDecodeTask> = None;
    let mut prefetched_from_previous = 0usize;
    loop {
        let task = match pending.take() {
            Some(task) => task,
            None => match requests.recv() { Ok(task) => task, Err(_) => return },
        };
        decoder::begin_decode_timing();
        let started = Instant::now();
        let current = if task.source.is_still_image {
            pool.still_frame(&task.source.path, task.source.max_width)
        } else {
            pool.frame_at(&task.source.stream_key, &task.source.path, task.source.source_time,
                          task.source.max_width, task.stepping)
        };
        let decode_ms = started.elapsed().as_secs_f64() * 1000.0;
        let (transfer_us, convert_us) = decoder::take_decode_timing();
        let frame = match current {
            Ok(frame) => frame,
            Err(error) => {
                if replies.send(Err(error)).is_err() { return; }
                continue;
            }
        };
        if replies.send(Ok(ClipDecodeResult {
            frame, decode_ms, transfer_us, convert_us,
            prefetched_frames: prefetched_from_previous,
        })).is_err() { return; }

        // Keep this clip's decode queue warm independently. A newly queued seek
        // always interrupts prefetch before more old frames are decoded.
        let mut prefetched = 0usize;
        if task.prefetch && !task.source.is_still_image {
            let source_fps = pool.frame_rate_of(&task.source.path).unwrap_or(task.fps).max(1.0);
            'prefetch: for step in 1..=PREFETCH_FRAMES {
                match requests.try_recv() {
                    Ok(next) => { pending = Some(next); break 'prefetch; }
                    Err(TryRecvError::Disconnected) => return,
                    Err(TryRecvError::Empty) => {}
                }
                let ahead_seconds = step as f64 / source_fps;
                if ahead_seconds < task.source.remaining &&
                    pool.frame_at(&task.source.stream_key, &task.source.path,
                                  task.source.source_time + ahead_seconds,
                                  task.source.max_width, false).is_ok() {
                    prefetched += 1;
                }
            }
        }
        prefetched_from_previous = prefetched;
    }
}

struct DecodeAheadWorker {
    workers: HashMap<String, ClipDecodeWorker>,
    worker_order: VecDeque<String>,
    shared_cache: Arc<Mutex<decoder::SharedFrameCache>>,
}

impl DecodeAheadWorker {
    fn new() -> Self {
        Self {
            workers: HashMap::new(),
            worker_order: VecDeque::new(),
            // Six full-canvas 1080p layers x (current + 3 prefetched) is about
            // 200 MB. Keep headroom so decode-ahead frames don't churn the cache.
            shared_cache: DecoderPool::new_shared_cache(768 * 1024 * 1024),
        }
    }

    fn ensure_worker(&mut self, key: &str, active_keys: &[String]) {
        if !self.workers.contains_key(key) {
            // Six visible video layers plus transition handles normally fit in
            // this budget. Evict only an inactive clip so its decoder thread and
            // codec state cannot grow without bound on long editing sessions.
            const MAX_CLIP_DECODER_WORKERS: usize = 18;
            while self.workers.len() >= MAX_CLIP_DECODER_WORKERS {
                let candidate = self.worker_order.iter().find(|old| !active_keys.iter().any(|active| active == *old)).cloned();
                let Some(candidate) = candidate else { break; };
                self.worker_order.retain(|old| old != &candidate);
                self.workers.remove(&candidate);
            }
            self.workers.insert(key.to_owned(), ClipDecodeWorker::new(
                key.to_owned(), Arc::clone(&self.shared_cache),
            ));
        }
        self.worker_order.retain(|old| old != key);
        self.worker_order.push_back(key.to_owned());
    }

    fn decode(&mut self, task: DecodeTask) -> Result<DecodeBatch, String> {
        let active_keys: Vec<String> = task.sources.iter().map(|source| source.stream_key.clone()).collect();
        let mut dispatched = Vec::with_capacity(task.sources.len());
        let mut first_error: Option<String> = None;
        for source in &task.sources {
            self.ensure_worker(&source.stream_key, &active_keys);
            let Some(worker) = self.workers.get(&source.stream_key) else {
                first_error.get_or_insert_with(|| "Per-clip decoder worker was not created".to_owned());
                continue;
            };
            if worker.requests.send(ClipDecodeTask {
                source: source.clone(), fps: task.fps, prefetch: task.prefetch, stepping: task.stepping,
            }).is_ok() {
                dispatched.push(source.stream_key.clone());
            } else {
                first_error.get_or_insert_with(|| format!("Decoder worker for clip {} stopped", source.stream_key));
            }
        }

        let mut frames_by_key = HashMap::with_capacity(dispatched.len());
        let mut decode_ms = 0.0f64;
        let mut transfer_us = 0u64;
        let mut convert_us = 0u64;
        let mut prefetched_frames = 0usize;
        for key in &dispatched {
            let result = self.workers.get(key).and_then(|worker| worker.replies.recv().ok());
            match result {
                Some(Ok(result)) => {
                    decode_ms = decode_ms.max(result.decode_ms);
                    transfer_us = transfer_us.saturating_add(result.transfer_us);
                    convert_us = convert_us.saturating_add(result.convert_us);
                    prefetched_frames += result.prefetched_frames;
                    frames_by_key.insert(key.clone(), result.frame);
                }
                Some(Err(error)) => { first_error.get_or_insert(error); }
                None => { first_error.get_or_insert_with(|| format!("Decoder worker for clip {key} did not return a frame")); }
            }
        }
        if let Some(error) = first_error { return Err(error); }
        let frames = task.sources.iter().map(|source| frames_by_key.remove(&source.stream_key)
            .ok_or_else(|| format!("Decoded frame for clip {} was missing", source.stream_key)))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(DecodeBatch { frames, decode_ms, transfer_us, convert_us, prefetched_frames })
    }
}

/// Frames decoded ahead of the playhead during playback (Yoru: VIDEO_QUEUE = 3).
const PREFETCH_FRAMES: usize = 3;

struct PreviewEngine {
    stream: Option<PreviewStream>,
}

#[derive(Debug)]
enum PreviewRenderResult {
    Published { width: u32, height: u32, at: f64, decode_ms: f64, ring_depth: usize },
    SharedGl { width: u32, height: u32, at: f64, decode_ms: f64, ring_depth: usize, frame: SharedGlPreviewFrame },
    Pending {
        width: u32,
        height: u32,
        at: f64,
        decode_ms: f64,
        ring_depth: usize,
        readback: Receiver<Result<Vec<u8>, String>>,
    },
}

struct PendingPreview {
    id: u64,
    width: u32,
    height: u32,
    at: f64,
    readback: Receiver<Result<Vec<u8>, String>>,
    readback_started: Instant,
    queue_ms: u64,
    setup_ms: f64,
    decode_ms: f64,
    ring_depth: usize,
    transfer_ms: f64,
    convert_ms: f64,
    composite_ms: f64,
    started: Instant,
    hardware: bool,
    path: u64,
    fallback_reason: u64,
}

impl Default for PreviewEngine {
    fn default() -> Self { Self { stream: None } }
}

fn acquire_preview_buffer(buffer: &mut Vec<u8>) {
    if buffer.capacity() != 0 { return; }
    if let Some(pool) = PREVIEW_FRAME_POOL.get() {
        if let Ok(mut pool) = pool.lock() {
            if let Some(recycled) = pool.pop() { *buffer = recycled; }
        }
    }
}

pub(crate) fn acquire_preview_vec() -> Vec<u8> {
    let mut buffer = Vec::new();
    acquire_preview_buffer(&mut buffer);
    buffer
}

fn recycle_preview_buffer(mut buffer: Vec<u8>) {
    buffer.clear();
    let pool = PREVIEW_FRAME_POOL.get_or_init(|| Mutex::new(Vec::new()));
    if let Ok(mut pool) = pool.lock() {
        if pool.len() < MAX_PREVIEW_IN_FLIGHT + 2 { pool.push(buffer); }
    }
}

fn publish_preview_buffer(request_id: u64, width: u32, height: u32, at: f64, pixels: &mut Vec<u8>) -> Result<(), String> {
    let frames = PREVIEW_FRAMES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut frames = frames.lock().map_err(|_| "Preview frame lock failed")?;
    let mut stored_pixels = Vec::new();
    std::mem::swap(&mut stored_pixels, pixels);
    frames.insert(request_id, PreviewFrame { request_id, width, height, at, pixels: stored_pixels });
    while frames.len() > MAX_STORED_PREVIEW_FRAMES {
        if let Some(oldest) = frames.keys().copied().min() {
            if let Some(old) = frames.remove(&oldest) { recycle_preview_buffer(old.pixels); }
        } else { break; }
    }
    Ok(())
}

fn publish_shared_gl_preview(request_id: u64, at: f64, frame: SharedGlPreviewFrame) -> Result<(), String> {
    let frames = PREVIEW_SHARED_GL_FRAMES.get_or_init(|| Mutex::new(HashMap::new()));
    let mut frames = match frames.lock() {
        Ok(frames) => frames,
        Err(_) => {
            let _ = GpuPreviewRenderer::discard_shared_gl_frame(frame);
            return Err("shared preview frame lock failed".to_owned());
        }
    };
    frames.insert(request_id, SharedGlPreviewEntry { request_id, at, frame });
    while frames.len() > MAX_STORED_PREVIEW_FRAMES {
        let oldest = frames.values().map(|entry| entry.request_id).min();
        let Some(oldest) = oldest else { break };
        if let Some(discarded) = frames.remove(&oldest) {
            let _ = GpuPreviewRenderer::discard_shared_gl_frame(discarded.frame);
        }
    }
    Ok(())
}

fn publish_black_frame(request_id: u64, width: u32, height: u32, at: f64) -> Result<(), String> {
    let mut pixels = Vec::new();
    acquire_preview_buffer(&mut pixels);
    pixels.resize(width as usize * height as usize * 4, 0);
    for pixel in pixels.chunks_exact_mut(4) { pixel[3] = 255; }
    publish_preview_buffer(request_id, width, height, at, &mut pixels)?;
    Ok(())
}

fn remember_media_proxy(source: &str, proxy: std::path::PathBuf) {
    let cache = MEDIA_PROXIES.get_or_init(|| Mutex::new(HashMap::new()));
    if let Ok(mut cache) = cache.lock() { cache.insert(source.to_owned(), proxy); }
}

fn preview_source_path(clip: &Clip) -> String {
    let source = clip.extra.get("path").and_then(Value::as_str).unwrap_or_default();
    let Some(cache) = MEDIA_PROXIES.get() else { return source.to_owned(); };
    let Ok(cache) = cache.lock() else { return source.to_owned(); };
    cache.get(source).filter(|proxy| proxy.is_file())
        .map(|proxy| proxy.to_string_lossy().into_owned())
        .unwrap_or_else(|| source.to_owned())
}

fn backend() -> &'static Backend {
    BACKEND.get_or_init(|| {
        let (task_tx, task_rx) = mpsc::channel::<(u64, Value)>();
        let (proxy_task_tx, proxy_task_rx) = mpsc::channel::<(u64, Value)>();
        let (model_task_tx, model_task_rx) = mpsc::channel::<(u64, String, Arc<std::sync::atomic::AtomicBool>)>();
        let (transcription_task_tx, transcription_task_rx) = mpsc::channel::<(u64, Value, Arc<std::sync::atomic::AtomicBool>)>();
        let model_cancellations = Arc::new(Mutex::new(HashMap::new()));
        let model_cancel_worker = Arc::clone(&model_cancellations);
        let (event_tx, event_rx) = mpsc::channel::<String>();
        let model_events = event_tx.clone();
        let transcription_events = event_tx.clone();
        let transcription_cancellations = Arc::clone(&model_cancellations);
        let preview_inflight = Arc::new(AtomicUsize::new(0));
        let (preview_completion_tx, preview_completion_rx) = mpsc::channel::<PendingPreview>();
        let completion_events = event_tx.clone();
        let completion_inflight = Arc::clone(&preview_inflight);
        thread::Builder::new()
            .name("stella-preview-readback-completion".into())
            .spawn(move || preview_completion_worker(preview_completion_rx, completion_events, completion_inflight))
            .expect("failed to start Stella preview completion worker");
        let mut preview_task_txs = Vec::with_capacity(PREVIEW_WORKERS);
        for worker_index in 0..PREVIEW_WORKERS {
            let (preview_task_tx, preview_task_rx) = mpsc::channel::<(u64, Value)>();
            let preview_events = event_tx.clone();
            let preview_worker_inflight = Arc::clone(&preview_inflight);
            let completion_sender = preview_completion_tx.clone();
            thread::Builder::new()
                .name(format!("stella-preview-worker-{worker_index}"))
                .spawn(move || preview_worker(preview_task_rx, preview_events, completion_sender, preview_worker_inflight))
                .expect("failed to start Stella preview worker");
            preview_task_txs.push(preview_task_tx);
        }
        let proxy_events = event_tx.clone();
        let proxy_tasks = proxy_task_tx.clone();
        thread::Builder::new()
            .name("pluto-media-worker".into())
            .spawn(move || media_worker(task_rx, event_tx, proxy_tasks))
            .expect("failed to start Pluto media worker");
        thread::Builder::new()
            .name("stella-proxy-worker".into())
            .spawn(move || proxy_worker(proxy_task_rx, proxy_events))
            .expect("failed to start Stella proxy worker");
        thread::Builder::new()
            .name("stella-model-download-worker".into())
            .spawn(move || models::model_worker(model_task_rx, model_events, model_cancel_worker))
            .expect("failed to start Stella model download worker");
        thread::Builder::new()
            .name("stella-whisper-transcription-worker".into())
            .spawn(move || transcription::transcription_worker(transcription_task_rx, transcription_events, transcription_cancellations))
            .expect("failed to start Stella transcription worker");
        Backend {
            timeline: Mutex::new(Timeline::default()),
            property_edit: Mutex::new(None),
            undo: Mutex::new(Vec::new()),
            redo: Mutex::new(Vec::new()),
            next_task: AtomicU64::new(1),
            task_tx,
            preview_task_txs,
            preview_next_worker: AtomicU64::new(0),
            proxy_task_tx,
            model_task_tx,
            transcription_task_tx,
            model_cancellations,
            event_rx: Mutex::new(event_rx),
            preview_inflight,
        }
    })
}

fn media_worker(tasks: Receiver<(u64, Value)>, events: Sender<String>, proxy_tasks: Sender<(u64, Value)>) {
    while let Ok((id, request)) = tasks.recv() {
        let command = request["command"].as_str().unwrap_or_default().to_owned();
        let result = match command.as_str() {
            "inspect_media" => {
                let source = request["path"].as_str().unwrap_or_default();
                let result = inspect_media(source, &mut |progress, stage, thumbnail, duration| {
                    let mut event = json!({"command": "import_progress", "requestId": id, "progress": progress, "stage": stage});
                    if let Some(duration) = duration { event["duration"] = json!(duration); }
                    if let Some(thumbnail) = thumbnail { event["thumbnailPath"] = json!(thumbnail); }
                    let _ = events.send(event.to_string());
                });
                if let Ok(metadata) = &result {
                    if let Some(proxy_path) = metadata["proxyPath"].as_str().filter(|value| !value.is_empty()) {
                        let proxy_request = json!({"command":"generate_proxy", "path":source, "proxyPath":proxy_path});
                        let _ = proxy_tasks.send((id | (1u64 << 63), proxy_request));
                    }
                }
                result
            }
            "export_project" => export_project(&request, id, &mut |progress: f64| {
                let event = json!({"command": "export_progress", "requestId": id, "progress": progress});
                let _ = events.send(event.to_string());
            }),
            "" => Err("Background command is required".into()),
            other => Err(format!("Unsupported background command: {other}")),
        };
        let response = match result {
            Ok(value) => {
                let mut fields = value.as_object().cloned().unwrap_or_default();
                fields.insert("requestId".into(), json!(id));
                fields.insert("command".into(), json!(command));
                fields.insert("ok".into(), json!(true));
                Value::Object(fields)
            }
            Err(error) => json!({"requestId": id, "command": command, "ok": false, "error": error}),
        };
        if events.send(response.to_string()).is_err() {
            break;
        }
    }
}

fn preview_worker(
    tasks: Receiver<(u64, Value)>,
    events: Sender<String>,
    completions: Sender<PendingPreview>,
    preview_inflight: Arc<AtomicUsize>,
) {
    // The preview process and its pipe are owned exclusively by this thread.
    // GPU readback is handed to the completion worker, so this thread can begin
    // decoding the next frame as soon as the command buffer has been submitted.
    let mut engine = PreviewEngine::default();
    while let Ok((id, request)) = tasks.recv() {
        let queued_ms = request["submittedAtMs"].as_u64().unwrap_or(0);
        let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
        let queue_ms = now_ms.saturating_sub(queued_ms);
        let total_started = Instant::now();
        let rendered = match catch_unwind(AssertUnwindSafe(|| engine.render(&request, id))) {
            Ok(rendered) => rendered,
            Err(payload) => {
                let detail = payload.downcast_ref::<&str>().map(|s| (*s).to_owned())
                    .or_else(|| payload.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "non-string panic payload".to_owned());
                Err(format!("Preview worker recovered from an internal panic: {detail}"))
            }
        };
        let transfer_ms = PREVIEW_TRANSFER_US.with(Cell::get) as f64 / 1000.0;
        let convert_ms = PREVIEW_CONVERT_US.with(Cell::get) as f64 / 1000.0;
        let composite_ms = PREVIEW_COMPOSITE_US.with(Cell::get) as f64 / 1000.0;
        let hardware = decoder::last_frame_was_hardware();
        let path = PREVIEW_PATH.load(Ordering::Relaxed);
        let fallback_reason = PREVIEW_FALLBACK_REASON.load(Ordering::Relaxed);

        match rendered {
            Ok(PreviewRenderResult::SharedGl { width, height, at, decode_ms, ring_depth, frame }) => {
                let slot_token = frame.slot_token;
                let published = publish_shared_gl_preview(id, at, frame);
                preview_inflight.fetch_sub(1, Ordering::AcqRel);
                let response = match published {
                    Ok(()) => json!({"requestId":id,"frameId":id,"command":"preview_frame","ok":true,
                        "sharedGl":true,"width":width,"height":height,"at":at,"queueMs":queue_ms,
                        "streamSetupMs":0.0,"decodeWaitMs":decode_ms,"ringDepth":ring_depth,
                        "hwDecode":hardware as u8,"path":path,"fallbackReason":fallback_reason,
                        "compositeMs":composite_ms,"publishMs":PREVIEW_PUBLISH_US.with(Cell::get) as f64/1000.0,
                        "readbackMs":0.0,"uploadMs":0.0,"transferMs":transfer_ms,"convertMs":convert_ms,
                        "restarts":PREVIEW_RESTARTS.load(Ordering::Relaxed),
                        "proxyClips":PREVIEW_PROXY_CLIPS.load(Ordering::Relaxed),
                        "originalClips":PREVIEW_ORIGINAL_CLIPS.load(Ordering::Relaxed),
                        "totalMs":total_started.elapsed().as_secs_f64()*1000.0}),
                    Err(error) => {
                        let _ = GpuPreviewRenderer::release_shared_gl_frame(slot_token);
                        json!({"requestId":id,"command":"preview_frame","ok":false,"error":error,
                            "queueMs":queue_ms,"totalMs":total_started.elapsed().as_secs_f64()*1000.0})
                    }
                };
                if events.send(response.to_string()).is_err() {
                    if let Some(frames) = PREVIEW_SHARED_GL_FRAMES.get() {
                        if let Ok(mut frames) = frames.lock() {
                            if let Some(entry) = frames.remove(&id) {
                                let _ = GpuPreviewRenderer::discard_shared_gl_frame(entry.frame);
                            }
                        }
                    }
                    break;
                }
            }
            Ok(PreviewRenderResult::Pending { width, height, at, decode_ms, ring_depth, readback }) => {
                let pending = PendingPreview {
                    id, width, height, at, readback, readback_started: Instant::now(),
                    queue_ms, setup_ms: 0.0, decode_ms, ring_depth, transfer_ms, convert_ms,
                    composite_ms, started: total_started, hardware, path,
                    fallback_reason,
                };
                if completions.send(pending).is_err() {
                    preview_inflight.fetch_sub(1, Ordering::AcqRel);
                    let response = json!({"requestId":id,"command":"preview_frame","ok":false,
                        "error":"Preview completion worker is unavailable","queueMs":queue_ms,
                        "totalMs":total_started.elapsed().as_secs_f64()*1000.0});
                    let _ = events.send(response.to_string());
                }
                // The in-flight counter is released only after pixels are mapped
                // and the matching request event is published by the completion worker.
                continue;
            }
            Ok(PreviewRenderResult::Published { width, height, at, decode_ms, ring_depth }) => {
                preview_inflight.fetch_sub(1, Ordering::AcqRel);
                let response = json!({"requestId":id,"frameId":id,"command":"preview_frame","ok":true,
                    "width":width,"height":height,"at":at,"queueMs":queue_ms,
                    "streamSetupMs":0.0,"decodeWaitMs":decode_ms,"ringDepth":ring_depth,
                    "hwDecode":hardware as u8,"path":path,"fallbackReason":fallback_reason,
                    "compositeMs":composite_ms,"publishMs":PREVIEW_PUBLISH_US.with(Cell::get) as f64/1000.0,
                    "readbackMs":0.0,"transferMs":transfer_ms,"convertMs":convert_ms,
                    "restarts":PREVIEW_RESTARTS.load(Ordering::Relaxed),
                    "proxyClips":PREVIEW_PROXY_CLIPS.load(Ordering::Relaxed),
                    "originalClips":PREVIEW_ORIGINAL_CLIPS.load(Ordering::Relaxed),
                    "totalMs":total_started.elapsed().as_secs_f64()*1000.0});
                if events.send(response.to_string()).is_err() { break; }
            }
            Err(error) => {
                preview_inflight.fetch_sub(1, Ordering::AcqRel);
                let response = json!({"requestId":id,"command":"preview_frame","ok":false,"error":error,
                    "queueMs":queue_ms,"streamSetupMs":0.0,"decodeWaitMs":0.0,
                    "totalMs":total_started.elapsed().as_secs_f64()*1000.0});
                if events.send(response.to_string()).is_err() { break; }
            }
        }
    }
}

fn preview_completion_worker(
    tasks: Receiver<PendingPreview>,
    events: Sender<String>,
    preview_inflight: Arc<AtomicUsize>,
) {
    let mut pending = Vec::<PendingPreview>::with_capacity(MAX_PREVIEW_IN_FLIGHT);
    let mut input_disconnected = false;

    loop {
        // Pull in every newly submitted GPU readback before polling completions.
        // Receivers are checked independently, so one slow map cannot hold up a
        // later request whose staging buffer has already become available.
        loop {
            match tasks.try_recv() {
                Ok(task) => pending.push(task),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    input_disconnected = true;
                    break;
                }
            }
        }

        let mut index = 0;
        let mut completed_any = false;
        while index < pending.len() {
            let readback = match pending[index].readback.try_recv() {
                Ok(result) => result,
                Err(TryRecvError::Empty) => {
                    index += 1;
                    continue;
                }
                Err(TryRecvError::Disconnected) => {
                    Err("GPU readback worker disconnected".to_owned())
                }
            };

            let task = pending.swap_remove(index);
            let readback_ms = task.readback_started.elapsed().as_secs_f64() * 1000.0;
            let response = match readback {
                Ok(mut pixels) => {
                    let publish_started = Instant::now();
                    let published = publish_preview_buffer(task.id, task.width, task.height, task.at, &mut pixels);
                    let publish_ms = publish_started.elapsed().as_secs_f64() * 1000.0;
                    match published {
                        Ok(()) => json!({"requestId":task.id,"frameId":task.id,"command":"preview_frame","ok":true,
                            "width":task.width,"height":task.height,"at":task.at,"queueMs":task.queue_ms,
                            "streamSetupMs":task.setup_ms,"decodeWaitMs":task.decode_ms,"ringDepth":task.ring_depth,
                            "hwDecode":task.hardware as u8,"path":task.path,"fallbackReason":task.fallback_reason,
                            "compositeMs":task.composite_ms,"publishMs":publish_ms,"readbackMs":readback_ms,
                            "transferMs":task.transfer_ms,"convertMs":task.convert_ms,
                            "restarts":PREVIEW_RESTARTS.load(Ordering::Relaxed),
                            "proxyClips":PREVIEW_PROXY_CLIPS.load(Ordering::Relaxed),
                            "originalClips":PREVIEW_ORIGINAL_CLIPS.load(Ordering::Relaxed),
                            "totalMs":task.started.elapsed().as_secs_f64()*1000.0}),
                        Err(error) => json!({"requestId":task.id,"command":"preview_frame","ok":false,
                            "error":error,"queueMs":task.queue_ms,"readbackMs":readback_ms,
                            "totalMs":task.started.elapsed().as_secs_f64()*1000.0}),
                    }
                }
                Err(error) => json!({"requestId":task.id,"command":"preview_frame","ok":false,
                    "error":error,"queueMs":task.queue_ms,"readbackMs":readback_ms,
                    "totalMs":task.started.elapsed().as_secs_f64()*1000.0}),
            };
            let _ = events.send(response.to_string());
            preview_inflight.fetch_sub(1, Ordering::AcqRel);
            completed_any = true;
        }

        if input_disconnected && pending.is_empty() {
            break;
        }
        if !completed_any {
            thread::sleep(std::time::Duration::from_millis(1));
        }
    }
}

fn proxy_worker(tasks: Receiver<(u64, Value)>, events: Sender<String>) {
    while let Ok((id, request)) = tasks.recv() {
        let source = request["path"].as_str().unwrap_or_default();
        let proxy = request["proxyPath"].as_str().unwrap_or_default();
        let result = (|| -> Result<Value, String> {
            if source.is_empty() || proxy.is_empty() { return Err("Proxy source and destination are required".into()); }
            let destination = std::path::Path::new(proxy);
            if destination.is_file() { return Ok(json!({"proxyPath": proxy, "cached": true})); }
            if !std::path::Path::new(source).is_file() { return Err(format!("Media file is missing: {source}")); }
            let ffmpeg = multimedia_binary("ffmpeg");
            let temporary = destination.with_file_name(format!("proxy-render-{id}.mp4"));
            let mut command = media_command(&ffmpeg);
            command.args(["-hide_banner", "-loglevel", "error", "-i"]).arg(source)
                .args(["-vf", "scale='min(1920,iw)':'min(1080,ih)':force_original_aspect_ratio=decrease:force_divisible_by=2",
                       "-an", "-threads", "2", "-c:v", "libx264", "-preset", "veryfast", "-crf", "18",
                       "-g", "30", "-keyint_min", "30", "-sc_threshold", "0", "-bf", "0",
                       "-pix_fmt", "yuv420p", "-movflags", "+faststart", "-y"])
                .arg(&temporary);
            let output = command.output().map_err(|e| format!("Could not start FFmpeg proxy encode: {e}"))?;
            if !output.status.success() {
                let _ = std::fs::remove_file(&temporary);
                return Err(ffmpeg_error(output));
            }
            if !destination.exists() {
                std::fs::rename(&temporary, destination).map_err(|e| format!("Could not finalize media proxy: {e}"))?;
            } else {
                let _ = std::fs::remove_file(&temporary);
            }
            Ok(json!({"proxyPath": proxy, "cached": false}))
        })();
        let response = match result {
            Ok(value) => {
                let mut fields = value.as_object().cloned().unwrap_or_default();
                fields.insert("requestId".into(), json!(id));
                fields.insert("command".into(), json!("generate_proxy"));
                fields.insert("ok".into(), json!(true));
                Value::Object(fields)
            }
            Err(error) => json!({"requestId": id, "command": "generate_proxy", "ok": false, "error": error}),
        };
        if events.send(response.to_string()).is_err() { break; }
    }
}

/// Content hash used as the cache key. The block size must not change: the hash
/// covers each block's length prefix, so changing it would orphan every cached proxy.
fn media_content_hash(path: &std::path::Path, report: &mut dyn FnMut(f64)) -> Result<u64, String> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).map_err(|e| format!("Could not read media for cache: {e}"))?;
    let total = file.metadata().map(|meta| meta.len()).unwrap_or(0);
    let mut hasher = DefaultHasher::new();
    let mut block = [0u8; 64 * 1024];
    let (mut done, mut last_percent) = (0u64, -1i32);
    loop {
        let read = file.read(&mut block).map_err(|e| format!("Could not hash media: {e}"))?;
        if read == 0 { break; }
        block[..read].hash(&mut hasher);
        done += read as u64;
        if total > 0 {
            let fraction = (done as f64 / total as f64).min(1.0);
            let percent = (fraction * 100.0) as i32;
            if percent != last_percent { last_percent = percent; report(fraction); }
        }
    }
    Ok(hasher.finish())
}

/// Runs a prepared ffmpeg command and reports `out_time` / `total_seconds` as 0..1.
/// The caller must already have added `-progress pipe:1 -nostats`.
fn run_ffmpeg_with_progress(mut command: std::process::Command, total_seconds: f64, report: &mut dyn FnMut(f64)) -> bool {
    use std::io::{BufRead, BufReader};
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null());
    let Ok(mut child) = command.spawn() else { return false; };
    if let Some(output) = child.stdout.take() {
        let mut last_percent = -1i32;
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            let Some(value) = line.strip_prefix("out_time_us=") else { continue; };
            let Ok(microseconds) = value.trim().parse::<f64>() else { continue; };
            if total_seconds > 0.0 {
                let fraction = (microseconds / 1_000_000.0 / total_seconds).clamp(0.0, 1.0);
                let percent = (fraction * 100.0) as i32;
                if percent != last_percent { last_percent = percent; report(fraction); }
            }
        }
    }
    child.wait().is_ok_and(|status| status.success())
}

/// `report_raw(progress 0..1, stage label, thumbnail path once it exists, duration once known)`.
fn inspect_media(path: &str, report_raw: &mut dyn FnMut(f64, &str, Option<&str>, Option<f64>)) -> Result<Value, String> {
    use std::{
        path::Path,
    };
    let path = Path::new(path);
    if !path.is_file() {
        return Err("The selected media file could not be found".into());
    }
    let extension = path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let kind = if ["png", "jpg", "jpeg", "webp", "gif"].contains(&extension.as_str()) {
        "image"
    } else if ["mp3", "wav", "m4a", "aac", "flac", "ogg"].contains(&extension.as_str()) {
        "audio"
    } else if ["mp4", "mov", "mkv", "avi", "webm", "m4v"].contains(&extension.as_str()) {
        "video"
    } else {
        return Err("This file type is not supported".into());
    };

    let mut duration = 5.0;
    let mut has_audio = false;
    if kind != "image" {
        let output = media_command(multimedia_binary("ffprobe"))
            .args([
                "-v",
                "error",
                "-show_entries",
                "format=duration:stream=codec_type,duration",
                "-of",
                "json",
            ])
            .arg(path)
            .output()
            .map_err(|e| format!("Could not start FFprobe: {e}"))?;
        if !output.status.success() {
            return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
        }
        let data: Value = serde_json::from_slice(&output.stdout)
            .map_err(|e| format!("Invalid FFprobe output: {e}"))?;
        let seconds = |v: &Value| {
            v.as_f64()
                .or_else(|| v.as_str()?.parse().ok())
                .filter(|n: &f64| n.is_finite() && *n > 0.0)
        };
        has_audio = data["streams"]
            .as_array()
            .is_some_and(|streams| streams.iter().any(|s| s["codec_type"] == "audio"));
        duration = seconds(&data["format"]["duration"])
            .or_else(|| {
                data["streams"]
                    .as_array()?
                    .iter()
                    .filter_map(|s| seconds(&s["duration"]))
                    .reduce(f64::max)
            })
            .ok_or_else(|| "FFprobe did not report a usable duration".to_owned())?;
    }

    // Every progress event from here on carries the duration so the UI can show it on the placeholder.
    let mut report = |progress: f64, stage: &str, thumbnail: Option<&str>| report_raw(progress, stage, thumbnail, Some(duration));
    report(0.02, "Reading file", None);
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("Media");
    let media_hash = media_content_hash(path, &mut |fraction| report(0.02 + fraction * 0.28, "Reading file", None))?;
    let cache_dir = std::env::temp_dir().join("pluto-media-cache");
    let _ = std::fs::create_dir_all(&cache_dir);
    let waveform = cache_dir.join(format!("{media_hash:016x}-wave-v8.png"));
    let thumbnail = cache_dir.join(format!("{media_hash:016x}-thumb-v3.bmp"));
    let proxy = if kind == "video" {
        cache_dir.join(format!("{media_hash:016x}-proxy-1080p-g30-v4.mp4"))
    } else { std::path::PathBuf::new() };
    if kind == "video" { remember_media_proxy(&path.to_string_lossy(), proxy.clone()); }
    let ffmpeg = multimedia_binary("ffmpeg");
    report(0.30, "Creating preview", None);
    let thumbnail_path = if kind == "audio" {
        None
    } else {
        let generated = if thumbnail.metadata().is_ok_and(|meta| meta.len() > 128) {
            true
        } else {
            let _ = std::fs::remove_file(&thumbnail);
            let mut command = media_command(&ffmpeg);
            command.args(["-v", "error"]);
            if kind == "video" {
                let seek = format!("{:.3}", (duration * 0.1).min(2.0));
                command.args(["-ss", seek.as_str()]);
            }
            command.arg("-i").arg(path)
                .args(["-frames:v", "1", "-vf", "scale=320:180:force_original_aspect_ratio=decrease,pad=320:180:(ow-iw)/2:(oh-ih)/2:color=black", "-y"])
                .arg(&thumbnail);
            let first_attempt = command.status().is_ok_and(|status| status.success())
                && thumbnail.metadata().is_ok_and(|meta| meta.len() > 128);
            if first_attempt {
                true
            } else {
                let _ = std::fs::remove_file(&thumbnail);
                let cli_fallback = kind == "video" && media_command(&ffmpeg)
                    .args(["-v", "error", "-i"])
                    .arg(path)
                    .args(["-frames:v", "1", "-vf", "scale=320:180:force_original_aspect_ratio=decrease,pad=320:180:(ow-iw)/2:(oh-ih)/2:color=black", "-y"])
                    .arg(&thumbnail)
                    .status()
                    .is_ok_and(|status| status.success())
                    && thumbnail.metadata().is_ok_and(|meta| meta.len() > 128);
                if cli_fallback {
                    true
                } else if kind != "audio" {
                    // The lightweight package may not ship the FFmpeg CLI. Use the
                    // in-process decoder as a bounded 320x180 fallback for visual media.
                    let _ = std::fs::remove_file(&thumbnail);
                    path.to_str().is_some_and(|source| {
                        decoder::write_thumbnail(source, &thumbnail, 320, 180).is_ok()
                            && thumbnail.metadata().is_ok_and(|meta| meta.len() > 128)
                    })
                } else {
                    false
                }
            }
        };
        generated.then(|| thumbnail.to_string_lossy().into_owned())
    };
    report(0.38, "Preview ready", thumbnail_path.as_deref());
    // Raylib streams cached audio proxies so MP4/MOV audio never needs to be
    // decoded by FFmpeg during playback. OGG is preferred; MP3 is the fallback
    // for bundled FFmpeg builds that omit libvorbis.
    let audio_playback = cache_dir.join(format!("{media_hash:016x}-playback-v2.ogg"));
    let audio_playback_path = if has_audio {
        let ogg_ready = if audio_playback.metadata().is_ok_and(|meta| meta.len() > 256) {
            true
        } else {
            let _ = std::fs::remove_file(&audio_playback);
            let mut command = media_command(&ffmpeg);
            command.args(["-hide_banner", "-loglevel", "error", "-progress", "pipe:1", "-nostats", "-i"])
                .arg(path)
                .args(["-map", "0:a:0", "-vn", "-sn", "-dn", "-ac", "2", "-ar", "48000", "-c:a", "libvorbis", "-q:a", "4", "-y"])
                .arg(&audio_playback);
            run_ffmpeg_with_progress(command, duration, &mut |fraction| report(0.38 + fraction * 0.50, "Preparing audio", None))
                && audio_playback.metadata().is_ok_and(|meta| meta.len() > 256)
        };
        if ogg_ready {
            Some(audio_playback.to_string_lossy().into_owned())
        } else {
            let mp3 = cache_dir.join(format!("{media_hash:016x}-playback-v2.mp3"));
            let mp3_ready = if mp3.metadata().is_ok_and(|meta| meta.len() > 256) {
                true
            } else {
                let _ = std::fs::remove_file(&mp3);
                let mut command = media_command(&ffmpeg);
                command.args(["-hide_banner", "-loglevel", "error", "-progress", "pipe:1", "-nostats", "-i"])
                    .arg(path)
                    .args(["-map", "0:a:0", "-vn", "-sn", "-dn", "-ac", "2", "-ar", "48000", "-c:a", "libmp3lame", "-q:a", "3", "-y"])
                    .arg(&mp3);
                run_ffmpeg_with_progress(command, duration, &mut |fraction| report(0.38 + fraction * 0.50, "Preparing audio", None))
                    && mp3.metadata().is_ok_and(|meta| meta.len() > 256)
            };
            mp3_ready.then(|| mp3.to_string_lossy().into_owned())
        }
    } else { None };
    report(0.88, "Drawing waveform", None);
    // The cached audio proxy is tiny next to a multi-GB video, so reading it
    // avoids a second full pass over the original file.
    let wave_source: std::path::PathBuf = audio_playback_path.as_ref().map(std::path::PathBuf::from).unwrap_or_else(|| path.to_path_buf());
    // Waveform data is a compact peak table (one byte per 10 ms, ~0.5 MB for 3 hours) that the UI
    // draws directly for the visible columns, so any clip length stays sharp at any zoom with no
    // large textures. The old fixed-size picture is no longer generated.
    let peaks = cache_dir.join(format!("{media_hash:016x}-peaks-v1.bin"));
    let peaks_path = if has_audio {
        let ok = peaks.is_file() || generate_audio_peaks(&ffmpeg, &wave_source, &peaks);
        ok.then(|| peaks.to_string_lossy().into_owned())
    } else { None };
    let _ = &waveform;
    report(0.98, "Finishing", None);
    Ok(json!({
        "path": path.to_string_lossy(), "name": name, "duration": duration,
        "kind": kind, "hasAudio": has_audio,
        "proxyPath": proxy.to_string_lossy(),
        "audioPlaybackPath": audio_playback_path,
        "filmstripPath": Value::Null, "waveformPath": Value::Null, "thumbnailPath": thumbnail_path,
        "peaksPath": peaks_path, "peaksPerSec": PEAKS_PER_SEC
    }))
}

#[cfg(test)]
fn parse_srt_timestamp(value: &str) -> Option<f64> {
    let value = value.trim().replace(',', ".");
    let mut parts = value.split(':');
    let hours: f64 = parts.next()?.parse().ok()?;
    let minutes: f64 = parts.next()?.parse().ok()?;
    let seconds: f64 = parts.next()?.parse().ok()?;
    if parts.next().is_some() || hours < 0.0 || minutes < 0.0 || seconds < 0.0 || minutes >= 60.0 || seconds >= 60.0 {
        return None;
    }
    Some(hours * 3600.0 + minutes * 60.0 + seconds)
}

#[cfg(test)]
fn parse_srt_cues(source: &str, clip_duration: f64, clip_start: f64) -> Vec<Value> {
    let normalized = source.trim_start_matches('\u{feff}').replace("\r\n", "\n").replace('\r', "\n");
    let mut cues = Vec::new();
    let mut block: Vec<&str> = Vec::new();

    let flush_block = |lines: &[&str], cues: &mut Vec<Value>| {
        if lines.is_empty() { return; }
        // Search for the timestamp instead of assuming a numeric cue index.
        let Some(timing_index) = lines.iter().position(|line| line.contains("-->")) else { return; };
        let Some((from, to)) = lines[timing_index].split_once("-->") else { return; };
        let Some(start) = parse_srt_timestamp(from) else { return; };
        let Some(end) = parse_srt_timestamp(to.split_whitespace().next().unwrap_or_default()) else { return; };
        let text = lines[timing_index + 1..].iter().map(|line| line.trim())
            .filter(|line| !line.is_empty()).collect::<Vec<_>>().join("\n").trim().to_owned();
        let start = start.clamp(0.0, clip_duration.max(0.0));
        let end = end.clamp(0.0, clip_duration.max(0.0));
        if text.is_empty() || end <= start + 0.015 { return; }
        cues.push(json!({"start": clip_start + start, "end": clip_start + end, "text": text}));
    };

    // SRT files can use blank lines containing spaces; normalize those too.
    for line in normalized.lines().chain(std::iter::once("")) {
        if line.trim().is_empty() {
            flush_block(&block, &mut cues);
            block.clear();
        } else {
            block.push(line);
        }
    }
    cues
}

fn multimedia_binary(name: &str) -> std::path::PathBuf {
    use std::path::PathBuf;
    let filename = if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    };
    if let Ok(dir) = std::env::var("PLUTO_FFMPEG_DIR") {
        let candidate = PathBuf::from(dir).join(&filename);
        if candidate.is_file() {
            return candidate;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            for path in [
                dir.join(&filename),
                dir.join("ffmpeg").join(&filename),
                dir.join("resources/ffmpeg").join(&filename),
            ] {
                if path.is_file() {
                    return path;
                }
            }
        }
    }
    PathBuf::from(filename)
}

const PEAKS_PER_SEC: u32 = 100;

/// Stream mono 8 kHz PCM from ffmpeg and write one peak byte per 10 ms (80 samples).
/// A mild curve keeps quiet passages visible without turning loud ones into a solid block.
fn generate_audio_peaks(ffmpeg: &std::path::Path, source: &std::path::Path, out: &std::path::Path) -> bool {
    use std::io::Read;
    let Ok(mut child) = media_command(ffmpeg)
        .args(["-v", "error", "-i"]).arg(source)
        .args(["-vn", "-ac", "1", "-ar", "8000", "-f", "s16le", "-"])
        .stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::null())
        .spawn() else { return false };
    let Some(mut stdout) = child.stdout.take() else { let _ = child.kill(); return false };
    const BUCKET: usize = 80;
    let mut peaks: Vec<u8> = Vec::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut carry: Option<u8> = None;
    let (mut in_bucket, mut peak) = (0usize, 0u16);
    let push = |peak: u16, peaks: &mut Vec<u8>| {
        let v = (peak as f32 / 32768.0).min(1.0).powf(0.7) * 255.0;
        peaks.push(v.round() as u8);
    };
    loop {
        let n = match stdout.read(&mut buf) { Ok(0) => break, Ok(n) => n, Err(_) => { let _ = child.kill(); return false } };
        let mut i = 0;
        if let Some(lo) = carry.take() {
            let sample = i16::from_le_bytes([lo, buf[0]]);
            peak = peak.max(sample.unsigned_abs());
            in_bucket += 1; i = 1;
            if in_bucket == BUCKET { push(peak, &mut peaks); in_bucket = 0; peak = 0; }
        }
        while i + 1 < n {
            let sample = i16::from_le_bytes([buf[i], buf[i + 1]]);
            peak = peak.max(sample.unsigned_abs());
            in_bucket += 1; i += 2;
            if in_bucket == BUCKET { push(peak, &mut peaks); in_bucket = 0; peak = 0; }
        }
        if i < n { carry = Some(buf[i]); }
    }
    if in_bucket > 0 { push(peak, &mut peaks); }
    let status_ok = child.wait().is_ok_and(|s| s.success());
    if !status_ok || peaks.is_empty() { return false; }
    let tmp = out.with_extension("tmp");
    std::fs::write(&tmp, &peaks).is_ok() && std::fs::rename(&tmp, out).is_ok()
}

fn media_command(program: impl AsRef<std::ffi::OsStr>) -> std::process::Command {
    let mut command = std::process::Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    command
}

fn ffmpeg_uses_option_files(binary: &std::path::Path) -> bool {
    static SUPPORTS_OPTION_FILES: OnceLock<bool> = OnceLock::new();
    *SUPPORTS_OPTION_FILES.get_or_init(|| {
        media_command(binary).arg("-version").output().ok()
            .and_then(|output| String::from_utf8(output.stdout).ok())
            .and_then(|version| {
                let version = version.split_whitespace().nth(2)?;
                if version.starts_with("N-") || version.starts_with("git-") { Some(true) }
                else {
                    let mut parts = version.split('.');
                    let major = parts.next()?.parse::<u32>().ok()?;
                    let minor = parts.next().unwrap_or("0").parse::<u32>().ok()?;
                    Some(major > 7 || (major == 7 && minor >= 1))
                }
            })
            .unwrap_or(false)
    })
}

fn append_filter_graph_arg(command: &mut std::process::Command, binary: &std::path::Path, path: &std::path::Path) {
    if ffmpeg_uses_option_files(binary) {
        command.arg("-/filter_complex").arg(path);
    } else {
        command.arg("-filter_complex_script").arg(path);
    }
}

#[derive(Clone)]
struct RenderInput {
    path: String,
    #[allow(dead_code)] // Used by the retained FFmpeg filter-graph preview path.
    image: bool,
    #[allow(dead_code)] // Used by the retained FFmpeg filter-graph preview path.
    seek: f64,
}

fn render_inputs(timeline: &Timeline, deduplicate: bool) -> Result<(Vec<RenderInput>, HashMap<String, usize>), String> {
    let mut clips: Vec<_> = timeline.clips.iter().filter(|clip| clip.extra.get("path").and_then(Value::as_str).is_some()).collect();
    clips.sort_by(|a, b| {
        let order = |track: TrackId| track.sort_index();
        order(a.track).cmp(&order(b.track)).then_with(|| a.start.total_cmp(&b.start))
    });
    let mut inputs: Vec<RenderInput> = Vec::with_capacity(clips.len());
    let mut indices = HashMap::with_capacity(clips.len());
    let mut path_indices = HashMap::with_capacity(clips.len());
    for clip in clips {
        let path = clip.extra.get("path").and_then(Value::as_str).unwrap_or_default();
        if !std::path::Path::new(&path).is_file() { return Err(format!("Media file is missing: {path}")); }
        if deduplicate {
            if let Some(&input_index) = path_indices.get(path) {
                indices.insert(clip.id.clone(), input_index);
                continue;
            }
        }
        let image = clip.extra.get("kind").and_then(Value::as_str) == Some("image");
        let input_index = inputs.len();
        indices.insert(clip.id.clone(), input_index);
        if deduplicate { path_indices.insert(path.to_owned(), input_index); }
        let seek = clip.extra.get("previewSeek").and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
        inputs.push(RenderInput { path: path.to_owned(), image, seek });
    }
    Ok((inputs, indices))
}

fn project_duration(timeline: &Timeline) -> f64 {
    timeline.clips.iter().map(Clip::end).fold(0.0, f64::max)
}

fn transition_out(clip: &Clip) -> Option<(String, f64)> {
    let transition = &clip.extra["props"]["transitionOut"];
    let stored_kind = transition["type"].as_str()?;
    let kind = match stored_kind {
        "none" => return None,
        "crossfade" | "fade" | "dissolve" => "crossfade",
        "wipe" | "wipeleft" => "wipe",
        "iris" | "circleopen" => "iris",
        "slide" | "slideleft" => "slide",
        "dip" | "fadeblack" => "dip",
        "zoom" | "zoomin" => "zoom",
        "spin" => "spin",
        "blur" | "hblur" => "blur",
        "checker" | "pixelize" => "checker",
        "push" | "pushleft" => "push",
        "flash" | "whiteflash" => "flash",
        value => value,
    };
    if !matches!(kind,
        "fade" | "crossfade" | "dissolve" | "dip" |
        "wipe" | "wipeleft" | "wiperight" | "wipeup" | "wipedown" |
        "diagtl" | "diagtr" | "diagbl" | "diagbr" |
        "slide" | "slideleft" | "slideright" | "slideup" | "slidedown" |
        "iris" | "circleopen" | "circleclose" | "radial" |
        "zoom" | "zoomin" | "spin" | "blur" | "checker" | "push" | "flash" |
        "squeezeh" | "squeezev")
    { return None; }
    let duration = transition["duration"].as_f64().filter(|v| v.is_finite()).unwrap_or(1.0).clamp(0.0, 2.0);
    Some((kind.to_owned(), duration))
}

fn transition_between(left: &Clip, right: &Clip) -> Option<(String, f64)> {
    if left.track != right.track || (left.end() - right.start).abs() > 0.04 { return None; }
    let (mut kind, requested_duration) = transition_out(left)?;
    // Generic Wipe and Slide take an angle in the inspector. Preserve the
    // legacy named-direction strings while passing the new angle alongside
    // the transition kind to the common preview/export shader.
    if kind == "wipe" || kind == "slide" {
        let angle = left.extra.get("props")
            .and_then(|props| props.pointer("/transitionOut/angle"))
            .and_then(Value::as_f64).filter(|value| value.is_finite()).unwrap_or(0.0)
            .clamp(-180.0, 180.0);
        kind = format!("{kind}@{angle:.3}");
    }
    /* One canonical effective duration is shared by the preview compositor,
       export renderer and frontend duration indicator. A stale seek flag must
       never bypass the source-handle limits for either side of an edit. */
    let duration = requested_duration.min(left.duration * 0.5).min(right.duration * 0.5);
    (duration > 0.0).then_some((kind, duration))
}

/// Neighbor pairs are discovered within each video lane, never by looking at
/// adjacent entries in a globally sorted multi-lane list. An overlay clip on
/// V2 must not break a transition between two consecutive clips on V1.
fn same_track_neighbor_indices(clips: &[&Clip]) -> Vec<(usize, usize)> {
    let mut order: Vec<usize> = (0..clips.len()).filter(|index| {
        clips[*index].extra.get("props").and_then(|p| p.get("text"))
            .and_then(|text| text.get("isSubtitle")).and_then(Value::as_bool) != Some(true)
    }).collect();
    order.sort_by(|left, right| {
        clips[*left].track.sort_index().cmp(&clips[*right].track.sort_index())
            .then_with(|| clips[*left].start.total_cmp(&clips[*right].start))
            .then_with(|| clips[*left].id.cmp(&clips[*right].id))
    });
    order.windows(2).filter_map(|pair| {
        (clips[pair[0]].track == clips[pair[1]].track).then_some((pair[0], pair[1]))
    }).collect()
}

/// Shared compositing order for preview and export. Subtitles are always above
/// every ordinary visual layer, including clips stored on the V6 backing lane.
fn merge_json_object(target: &mut Value, source: &Value) {
    let Some(source_object) = source.as_object() else { *target = source.clone(); return; };
    if !target.is_object() { *target = json!({}); }
    let Some(target_object) = target.as_object_mut() else { return; };
    for (key, value) in source_object {
        if value.is_object() {
            merge_json_object(target_object.entry(key.clone()).or_insert_with(|| json!({})), value);
        } else {
            target_object.insert(key.clone(), value.clone());
        }
    }
}

fn is_adjustment_layer(clip: &Clip) -> bool {
    clip.extra.get("props")
        .and_then(|props| props.pointer("/adjustmentLayer/enabled"))
        .and_then(Value::as_bool).unwrap_or(false)
}

/// Apply active adjustment-layer colour/effect properties to clips beneath
/// them without mutating the saved media clips. This keeps adjustment layers
/// non-destructive: moving, trimming, disabling, or deleting the layer changes
/// the render naturally on the next frame.
fn effective_props_for_clip(clip: &Clip, all_clips: &[Clip], at: f64) -> Value {
    let mut props = clip.extra.get("props").cloned().unwrap_or_else(|| json!({}));
    if !props.is_object() { props = json!({}); }
    if !clip.track.is_video() || is_adjustment_layer(clip) { return props; }
    let mut active: Vec<&Clip> = all_clips.iter().filter(|adjustment| {
        is_adjustment_layer(adjustment)
            && adjustment.track.is_video()
            && adjustment.track.sort_index() > clip.track.sort_index()
            && at >= adjustment.start
            && at < adjustment.end()
    }).collect();
    active.sort_by_key(|adjustment| adjustment.track.sort_index());
    for adjustment in active {
        let adjustment_props = adjustment.extra.get("props").unwrap_or(&Value::Null);
        for key in ["effects", "colors"] {
            if !adjustment_props[key].is_null() {
                merge_json_object(&mut props[key], &adjustment_props[key]);
            }
        }
    }
    props
}

/// Returns the active adjustment layer's polygon separately from clip masks.
/// Adjustment masks blend grade/effects, so they must never cut transparency
/// out of the underlying video layer. When adjustment layers are stacked, the
/// highest active video lane owns the merged adjustment mask.
fn adjustment_mask_for_clip(clip: &Clip, all_clips: &[Clip], at: f64) -> Value {
    if !clip.track.is_video() || is_adjustment_layer(clip) {
        return Value::Null;
    }
    all_clips.iter().filter(|adjustment| {
        is_adjustment_layer(adjustment)
            && adjustment.track.is_video()
            && adjustment.track.sort_index() > clip.track.sort_index()
            && at >= adjustment.start
            && at < adjustment.end()
    }).max_by_key(|adjustment| adjustment.track.sort_index())
        .and_then(|adjustment| adjustment.extra.get("props"))
        .and_then(|props| props.get("mask"))
        .cloned()
        .unwrap_or(Value::Null)
}

fn composite_clip_order(a: &&Clip, b: &&Clip) -> std::cmp::Ordering {
    let is_subtitle = |clip: &Clip| clip.extra.get("props").and_then(|p| p.get("text"))
        .and_then(|t| t.get("isSubtitle")).and_then(Value::as_bool).unwrap_or(false);
    is_subtitle(a).cmp(&is_subtitle(b))
        .then_with(|| a.track.sort_index().cmp(&b.track.sort_index()))
        .then_with(|| a.start.total_cmp(&b.start))
        .then_with(|| a.id.cmp(&b.id))
}

fn transition_preroll_source_time(source_offset: f64, duration: f64, elapsed: f64) -> f64 {
    // The incoming shot must keep moving while it is revealed. When trimmed
    // source handles exist, use them before the edit; otherwise consume the
    // first `duration` seconds of source in the transition itself.
    (source_offset.max(0.0) - duration.max(0.0)).max(0.0) + elapsed.max(0.0)
}

fn transition_postroll_source_offset(source_offset: f64, duration: f64) -> f64 {
    source_offset.max(duration.max(0.0))
}

#[allow(dead_code)] // Legacy FFmpeg visual graph helper; WGPU is the active visual renderer.
fn timeline_transition_start_at(timeline: &Timeline, at: f64) -> Option<f64> {
    let mut clips: Vec<_> = timeline.clips.iter()
        .filter(|clip| clip.track.is_video() && clip.extra.get("kind").and_then(Value::as_str) != Some("audio"))
        .collect();
    clips.sort_by(|a, b| {
        let rank = |track: TrackId| track.sort_index();
        rank(a.track).cmp(&rank(b.track)).then_with(|| a.start.total_cmp(&b.start))
    });
    same_track_neighbor_indices(&clips).into_iter().find_map(|(left, right)| {
        let (_, duration) = transition_between(clips[left], clips[right])?;
        let start = clips[right].start - duration;
        (at >= start - 0.02 && at <= clips[right].start + 0.02).then_some(start.max(0.0))
    })
}

fn split_source_streams(
    graph: &mut Vec<String>,
    clips: &[&Clip],
    indices: &HashMap<String, usize>,
    video: bool,
    prefix: &str,
) -> HashMap<String, String> {
    let mut by_input: HashMap<usize, Vec<&Clip>> = HashMap::new();
    for clip in clips {
        if let Some(&input) = indices.get(&clip.id) { by_input.entry(input).or_default().push(*clip); }
    }
    let stream = if video { "v" } else { "a" };
    let splitter = if video { "split" } else { "asplit" };
    let mut labels_by_clip = HashMap::with_capacity(clips.len());
    for (input, uses) in by_input {
        let labels: Vec<_> = uses.iter().enumerate()
            .map(|(ordinal, clip)| format!("{prefix}_{}_{}", clip.id.replace(|c: char| !c.is_ascii_alphanumeric(), "_"), ordinal))
            .collect();
        if labels.len() == 1 {
            let passthrough = if video { "null" } else { "anull" };
            graph.push(format!("[{input}:{stream}]{passthrough}[{}]", labels[0]));
        } else {
            graph.push(format!("[{input}:{stream}]{splitter}={}[{}]", labels.len(), labels.join("][")));
        }
        for (clip, label) in uses.into_iter().zip(labels) { labels_by_clip.insert(clip.id.clone(), label); }
    }
    labels_by_clip
}

#[allow(dead_code)] // Retained for legacy FFmpeg preview compatibility and diagnostics.
fn export_filter_graph(timeline: &Timeline, width: u32, height: u32, fps: u32) -> Result<(String, Vec<RenderInput>, f64, bool), String> {
    export_filter_graph_mode(timeline, width, height, fps, true)
}

#[allow(dead_code)] // Retained for legacy FFmpeg preview compatibility and diagnostics.
fn export_filter_graph_mode(timeline: &Timeline, width: u32, height: u32, fps: u32, deduplicate: bool) -> Result<(String, Vec<RenderInput>, f64, bool), String> {
    let duration = project_duration(timeline);
    if duration <= 0.0 { return Err("Add at least one clip before exporting".into()); }
    let (inputs, indices) = render_inputs(timeline, deduplicate)?;
    let mut graph = vec![format!("color=c=black:s={width}x{height}:r={fps}:d={duration:.5},format=rgba[base0]")];
    let mut video_clips: Vec<_> = timeline.clips.iter().filter(|clip| clip.track.is_video() && clip.extra.get("kind").and_then(Value::as_str) != Some("audio") && indices.contains_key(&clip.id)).collect();
    video_clips.sort_by(|a, b| {
        let order = |track: TrackId| track.sort_index();
        order(a.track).cmp(&order(b.track)).then_with(|| a.start.total_cmp(&b.start))
    });
    let mut outgoing = vec![None; video_clips.len()];
    for (left, right) in same_track_neighbor_indices(&video_clips) {
        outgoing[left] = transition_between(video_clips[left], video_clips[right]);
    }
    let mut incoming = vec![None; video_clips.len()];
    for i in 1..video_clips.len() { incoming[i] = outgoing[i - 1].clone(); }
    let clip_streams = split_source_streams(&mut graph, &video_clips, &indices, true, "vsrc");
    let mut video_branches: Vec<(String, Option<String>, Option<String>)> = Vec::with_capacity(video_clips.len());
    for (i, clip) in video_clips.iter().enumerate() {
        let source = &clip_streams[&clip.id];
        let has_incoming = incoming[i].is_some();
        let has_outgoing = outgoing[i].is_some();
        let mut labels = Vec::with_capacity(1 + usize::from(has_incoming) + usize::from(has_outgoing));
        labels.push(format!("v{i}_body_src"));
        if has_incoming { labels.push(format!("v{i}_in_src")); }
        if has_outgoing { labels.push(format!("v{i}_out_src")); }
        if labels.len() == 1 {
            graph.push(format!("[{source}]null[{}]", labels[0]));
        } else {
            graph.push(format!("[{source}]split={}[{}]", labels.len(), labels.join("][")));
        }
        let mut at = 1;
        let incoming_source = if has_incoming { let label = labels[at].clone(); at += 1; Some(label) } else { None };
        let outgoing_source = if has_outgoing { Some(labels[at].clone()) } else { None };
        video_branches.push((labels[0].clone(), incoming_source, outgoing_source));
    }
    let mut body_layers: Vec<Option<(String, String, String)>> = vec![None; video_clips.len()];
    for (i, clip) in video_clips.iter().enumerate() {
        let value = serde_json::to_value(clip).unwrap_or_default();
        let (filters, x, y) = filters::video_filters(&value, width, height, clip.start, clip.duration, None, None);
        let label = format!("vbody{i}");
        graph.push(format!("[{}]{filters}[{label}]", video_branches[i].0));
        body_layers[i] = Some((label, x, y));
    }

    let mut transition_layers = vec![None; video_clips.len()];
    for i in 0..video_clips.len().saturating_sub(1) {
        let Some((kind, duration)) = outgoing[i].as_ref() else { continue; };
        let left = video_clips[i];
        let right = video_clips[i + 1];
        let transition_start = right.start - duration;
        let left_source = left.extra.get("sourceOffset").and_then(Value::as_f64).unwrap_or(0.0) + left.duration - duration;
        let requested_right_source = right.extra.get("sourceOffset").and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
        let available_preroll = requested_right_source.min(*duration);
        let missing_preroll = (*duration - available_preroll).max(0.0);
        let right_source = requested_right_source - available_preroll;
        let mut left_value = serde_json::to_value(left).map_err(|e| e.to_string())?;
        let mut right_value = serde_json::to_value(right).map_err(|e| e.to_string())?;
        left_value["sourceOffset"] = json!(left_source);
        right_value["sourceOffset"] = json!(right_source);
        let (left_filters, left_x, left_y) = filters::video_filters(&left_value, width, height, 0.0, *duration, None, None);
        let (mut right_filters, right_x, right_y) = filters::video_filters(&right_value, width, height, 0.0, *duration, None, None);
        if missing_preroll > 1.0 / fps.max(1) as f64 {
            right_filters.push_str(&format!(",tpad=start_mode=clone:start_duration={missing_preroll:.5}"));
        }
        let left_raw = format!("tx{i}a_raw");
        let right_raw = format!("tx{i}b_raw");
        let left_full = format!("tx{i}a");
        let right_full = format!("tx{i}b");
        let output = format!("tx{i}_out");
        let left_bg = format!("tx{i}a_bg");
        let right_bg = format!("tx{i}b_bg");
        graph.push(format!("[{}]{left_filters},fps={fps},settb=AVTB,format=rgba[{left_raw}]", video_branches[i].2.as_ref().unwrap()));
        graph.push(format!("[{}]{right_filters},fps={fps},settb=AVTB,format=rgba[{right_raw}]", video_branches[i + 1].1.as_ref().unwrap()));
        graph.push(format!("color=c=black@0:s={width}x{height}:r={fps}:d={duration:.5},format=rgba,settb=AVTB[{left_bg}]"));
        graph.push(format!("color=c=black@0:s={width}x{height}:r={fps}:d={duration:.5},format=rgba,settb=AVTB[{right_bg}]"));
        graph.push(format!("[{left_bg}][{left_raw}]overlay=x={left_x}:y={left_y}:shortest=1:repeatlast=0:format=auto,format=rgba,setpts=PTS-STARTPTS[{left_full}]"));
        graph.push(format!("[{right_bg}][{right_raw}]overlay=x={right_x}:y={right_y}:shortest=1:repeatlast=0:format=auto,format=rgba,setpts=PTS-STARTPTS[{right_full}]"));
        let ffmpeg_base_kind = kind.split_once('@').map(|(base, _)| base).unwrap_or(kind.as_str());
        let ffmpeg_kind = match ffmpeg_base_kind {
            "crossfade" => "fade",
            "dip" => "fadeblack",
            "zoom" => "zoomin",
            "spin" => "radial",
            "blur" => "hblur",
            "checker" => "pixelize",
            "wipe" => "wipeleft",
            "iris" => "circleopen",
            "slide" => "slideleft",
            value => value,
        };
        graph.push(format!("[{left_full}][{right_full}]xfade=transition={ffmpeg_kind}:duration={duration:.5}:offset=0,format=rgba,setpts=PTS-STARTPTS+{transition_start:.5}/TB[{output}]"));
        transition_layers[i] = Some(output);
    }

    let mut base = "base0".to_owned();
    let mut layer_index = 0;
    for i in 0..video_clips.len() {
        if let Some((label, x, y)) = body_layers[i].as_ref() {
            let next = format!("base{}", layer_index + 1);
            graph.push(format!("[{base}][{label}]overlay=x={x}:y={y}:eval=frame:eof_action=pass:repeatlast=0:format=auto[{next}]"));
            base = next;
            layer_index += 1;
        }
        if let Some(label) = transition_layers[i].as_ref() {
            let next = format!("base{}", layer_index + 1);
            graph.push(format!("[{base}][{label}]overlay=x=0:y=0:eof_action=pass:repeatlast=0:format=auto[{next}]"));
            base = next;
            layer_index += 1;
        }
    }
    graph.push(format!("[{base}]format=yuv420p[vout]"));

    let mut audio_labels = Vec::new();
    for clip in &timeline.clips {
        let is_audio = !clip.track.is_video() || clip.extra.get("hasAudio").and_then(Value::as_bool).unwrap_or(false);
        let Some(&input) = indices.get(&clip.id) else { continue; };
        if !is_audio { continue; }
        let kind = clip.extra.get("kind").and_then(Value::as_str).unwrap_or_default();
        if kind == "image" { continue; }
        let value = serde_json::to_value(clip).map_err(|e| e.to_string())?;
        let af = filters::audio_filters(&value, clip.duration, duration);
        let label = format!("a{}", audio_labels.len());
        graph.push(format!("[{input}:a]{af}[{label}]"));
        audio_labels.push(label);
    }
    if audio_labels.len() == 1 {
        // The master limiter is also applied to a single source so export has
        // the same predictable ceiling regardless of how many clips overlap.
        graph.push(format!("[{}]atrim=duration={duration:.5},asetpts=PTS-STARTPTS,alimiter=limit=0.95:attack=5:release=50[aout]", audio_labels[0]));
    } else if !audio_labels.is_empty() {
        let inputs = audio_labels.iter().map(|label| format!("[{label}]")).collect::<String>();
        // Mix every active timeline lane first, then protect the master bus from
        // clipping when several full-level clips overlap.
        graph.push(format!("{inputs}amix=inputs={}:duration=longest:normalize=0,atrim=duration={duration:.5},asetpts=PTS-STARTPTS,alimiter=limit=0.95:attack=5:release=50[aout]", audio_labels.len()));
    }
    Ok((graph.join(";"), inputs, duration, !audio_labels.is_empty()))
}

fn filter_script(id: u64, contents: &str) -> Result<std::path::PathBuf, String> {
    let dir = std::env::temp_dir().join("pluto-media-cache");
    std::fs::create_dir_all(&dir).map_err(|e| format!("Could not create render cache: {e}"))?;
    let path = dir.join(format!("graph-{id}.txt"));
    std::fs::write(&path, contents).map_err(|e| format!("Could not write FFmpeg graph: {e}"))?;
    Ok(path)
}

fn ffmpeg_error(output: std::process::Output) -> String {
    let detail = String::from_utf8_lossy(&output.stderr);
    let detail = detail.trim();
    if detail.is_empty() { "FFmpeg could not render this request".into() }
    else { detail.chars().take(320).collect() }
}

fn resolved_export_path(path: &std::path::Path) -> Result<std::path::PathBuf, String> {
    if path.exists() {
        return path.canonicalize().map_err(|error| format!("Invalid export path: {error}"));
    }
    let file_name = path.file_name().ok_or("Export path must include a file name")?;
    let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    let parent = parent.canonicalize().map_err(|error| format!("Export folder is unavailable: {error}"))?;
    Ok(parent.join(file_name))
}

fn same_filesystem_path(left: &std::path::Path, right: &std::path::Path) -> bool {
    #[cfg(windows)]
    { left.to_string_lossy().eq_ignore_ascii_case(&right.to_string_lossy()) }
    #[cfg(not(windows))]
    { left == right }
}

fn ensure_export_does_not_overwrite_input(output: &str, inputs: &[RenderInput]) -> Result<(), String> {
    let output_path = resolved_export_path(std::path::Path::new(output))?;
    for input in inputs {
        let input_path = std::path::Path::new(&input.path).canonicalize()
            .map_err(|error| format!("Could not resolve source media path: {error}"))?;
        if same_filesystem_path(&output_path, &input_path) {
            return Err(format!("Choose a different export file. The selected output is the same file as source media: {}", input.path));
        }
    }
    Ok(())
}

/// Every visible video-track clip is processed by the WGPU compositor.
/// Audio-only tracks stay in FFmpeg's audio graph and never enter this renderer.
fn is_wgpu_visual_clip(clip: &Clip) -> bool {
    clip.track.is_video() && clip.extra.get("kind").and_then(Value::as_str) != Some("audio")
}

fn export_source_width(width: u32, height: u32) -> u32 {
    width.max(height).clamp(160, 3840) & !1
}

/// Render one timeline timestamp using the exact same ordering, keyframe
/// evaluator, transition uniforms, and WGPU compositor as native preview.
fn render_wgpu_export_frame(
    timeline: &Timeline,
    frame_at: f64,
    width: u32,
    height: u32,
    decoder_pool: &mut DecoderPool,
    output: &mut Vec<u8>,
) -> Result<(), String> {
    let mut ordered_video: Vec<&Clip> = timeline.clips.iter().filter(|clip| {
        clip.track.is_video() && clip.extra.get("kind").and_then(Value::as_str) != Some("audio")
    }).collect();
    ordered_video.sort_by(composite_clip_order);

    let mut incoming_transitions: HashMap<String, (String, f64)> = HashMap::new();
    let mut transition_source_context: HashMap<String, f64> = HashMap::new();
    let mut outgoing_transitions: HashMap<String, (String, f64)> = HashMap::new();
    for (left_index, right_index) in same_track_neighbor_indices(&ordered_video) {
        let left = ordered_video[left_index];
        let right = ordered_video[right_index];
        let Some((kind, duration)) = transition_between(left, right) else { continue; };
        let transition_start = right.start - duration;
        if frame_at + 1e-7 >= transition_start && frame_at < right.end() - 1e-7 {
            transition_source_context.insert(right.id.clone(), duration);
        }
        if frame_at + 1e-7 >= transition_start && frame_at < right.start - 1e-7 {
            incoming_transitions.insert(right.id.clone(), (kind.clone(), duration));
            if kind == "dip" || kind == "push" {
                outgoing_transitions.insert(left.id.clone(), (kind, duration));
            }
        }
    }

    let mut active: Vec<&Clip> = timeline.clips.iter().filter(|clip| {
        clip.track.is_video()
            && clip.extra.get("kind").and_then(Value::as_str) != Some("audio")
            && frame_at + 1e-7 >= clip.start
            && frame_at < clip.end() - 1e-7
    }).collect();
    for clip in &ordered_video {
        if incoming_transitions.contains_key(&clip.id) && !active.iter().any(|current| current.id == clip.id) {
            active.push(*clip);
        }
    }
    active.sort_by(composite_clip_order);

    let max_source_width = export_source_width(width, height);
    let mut decoded_frames = Vec::with_capacity(active.len());
    let mut uniforms = Vec::with_capacity(active.len());
    let mut source_keys = Vec::with_capacity(active.len());

    for clip in &active {
        let path = clip.extra.get("path").and_then(Value::as_str)
            .filter(|path| !path.is_empty())
            .ok_or_else(|| format!("Video clip '{}' has no source path", clip.id))?;
        let source_offset = clip.extra.get("sourceOffset").and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
        let props = effective_props_for_clip(clip, &timeline.clips, frame_at);
        let base_props = clip.extra.get("props").unwrap_or(&Value::Null);
        let adjustment_mask = adjustment_mask_for_clip(clip, &timeline.clips, frame_at);
        let speed = props.pointer("/transform/speed").and_then(Value::as_f64)
            .unwrap_or(1.0).clamp(0.25, 10.0);
        let speed_ramp = speed_ramp_points(base_props);
        let speed = if speed_ramp.is_some() { clip_mean_speed(base_props) } else { speed };
        let source_time = if let Some(duration) = transition_source_context.get(&clip.id) {
            if frame_at < clip.start {
                transition_preroll_source_time(source_offset, *duration * speed, (frame_at - (clip.start - duration)) * speed)
            } else {
                transition_postroll_source_offset(source_offset, *duration * speed) + (frame_at - clip.start).max(0.0) * speed
            }
        } else if let Some(points) = &speed_ramp {
            let span = clip.duration.max(1e-9);
            let u = ((frame_at - clip.start) / span).clamp(0.0, 1.0);
            (source_offset + span * speed_ramp_integral(points, u)).max(0.0)
        } else {
            (source_offset + (frame_at - clip.start) * speed).max(0.0)
        };
        let keyframes = clip.extra.get("keyframes").unwrap_or(&Value::Null);
        let transition = incoming_transitions.get(&clip.id).map(|(kind, duration)| {
            (kind.as_str(), ((frame_at - (clip.start - duration)) / duration.max(1e-9)) as f32)
        });
        let transition_out = outgoing_transitions.get(&clip.id).map(|(kind, duration)| {
            (kind.as_str(), ((frame_at - (clip.end() - duration)) / duration.max(1e-9)) as f32)
        });
        let layer_uniforms = LayerUniforms::from_props_with_keyframes_and_transitions_and_adjustment_mask(
            &props, base_props, &adjustment_mask, frame_at, keyframes, transition, transition_out,
        );
        // Match preview's resolution-aware decode policy, but use the export
        // canvas dimensions instead of its smaller preview-quality dimensions.
        let layer_scale = layer_uniforms.geo0[0].max(layer_uniforms.geo0[1]).clamp(0.01, 10.0);
        let layer_max_width = ((max_source_width as f32 * layer_scale).ceil() as u32)
            .clamp(160, max_source_width);
        let is_still_image = clip.extra.get("kind").and_then(Value::as_str) == Some("image");
        let frame = if is_still_image {
            decoder_pool.still_frame(path, layer_max_width)?
        } else {
            decoder_pool.frame_at(&clip.id, path, source_time, layer_max_width, false)?
        };
        let source_key = if is_still_image {
            format!("still:{}:{}:{}x{}", path, frame.pts_seconds.to_bits(), frame.width, frame.height)
        } else {
            format!("{}:{}:{}x{}", path, frame.pts_seconds.to_bits(), frame.width, frame.height)
        };
        source_keys.push(source_key);
        uniforms.push(layer_uniforms);
        decoded_frames.push(frame);
    }

    let export_indices: Vec<usize> = (0..decoded_frames.len()).collect();
    let first_kept = first_visible_layer(&decoded_frames, &export_indices, &uniforms, width, height);
    let layers: Vec<GpuLayerFrame<'_>> = active.iter().enumerate().skip(first_kept).map(|(index, clip)| {
        let frame = &decoded_frames[index];
        GpuLayerFrame {
            key: clip.id.as_str(),
            source_key: source_keys[index].as_str(),
            pixels: frame.rgba.as_slice(),
            width: frame.width,
            height: frame.height,
            uniforms: uniforms[index],
        }
    }).collect();

    GpuPreviewRenderer::composite_rgba_into(&layers, width, height, output)
}

/// Keep only source files that actually contribute audio to the final mux.
/// Source paths are deduplicated by `render_inputs`; this remaps those original
/// indices to a compact FFmpeg input list after raw WGPU video has claimed input 0.
fn export_audio_inputs(
    timeline: &Timeline,
    inputs: &[RenderInput],
    source_indices: &HashMap<String, usize>,
) -> (Vec<RenderInput>, HashMap<String, usize>) {
    let mut audio_inputs = Vec::new();
    let mut remapped_sources = HashMap::<usize, usize>::new();
    let mut audio_indices = HashMap::new();

    for clip in &timeline.clips {
        let is_audio = !clip.track.is_video()
            || clip.extra.get("hasAudio").and_then(Value::as_bool).unwrap_or(false);
        if !is_audio || clip.extra.get("kind").and_then(Value::as_str) == Some("image") {
            continue;
        }
        let Some(&source_index) = source_indices.get(&clip.id) else { continue; };
        let compact_index = if let Some(&existing) = remapped_sources.get(&source_index) {
            existing
        } else {
            let next = audio_inputs.len();
            let Some(input) = inputs.get(source_index) else { continue; };
            audio_inputs.push(input.clone());
            remapped_sources.insert(source_index, next);
            next
        };
        audio_indices.insert(clip.id.clone(), compact_index);
    }
    (audio_inputs, audio_indices)
}

/// The video input is raw RGBA from WGPU (input 0). Audio-only source media
/// follow it and are addressed through the compacted `audio_indices` map.
fn export_audio_filter_graph(
    timeline: &Timeline,
    indices: &HashMap<String, usize>,
    input_offset: usize,
) -> (String, bool) {
    let duration = project_duration(timeline);
    let mut graph = Vec::new();
    let audio_clips: Vec<&Clip> = timeline.clips.iter().filter(|clip| {
        let is_audio = !clip.track.is_video()
            || clip.extra.get("hasAudio").and_then(Value::as_bool).unwrap_or(false);
        is_audio
            && clip.extra.get("kind").and_then(Value::as_str) != Some("image")
            && indices.contains_key(&clip.id)
    }).collect();

    // A media input can feed more than one timeline clip. Split its audio
    // stream once so each independently trimmed/positioned clip has its own
    // consumer, matching the established FFmpeg export graph's behavior.
    let shifted_indices: HashMap<String, usize> = indices.iter()
        .map(|(clip_id, input)| (clip_id.clone(), *input + input_offset))
        .collect();
    let audio_streams = split_source_streams(
        &mut graph, &audio_clips, &shifted_indices, false, "wgpu_asrc",
    );
    let mut audio_labels = Vec::new();
    for clip in &audio_clips {
        let Some(source) = audio_streams.get(&clip.id) else { continue; };
        let value = serde_json::to_value(clip).unwrap_or_default();
        let audio = filters::audio_filters(&value, clip.duration, duration);
        let label = format!("a{}", audio_labels.len());
        graph.push(format!("[{source}]{audio}[{label}]"));
        audio_labels.push(label);
    }

    if audio_labels.len() == 1 {
        graph.push(format!(
            "[{}]atrim=duration={duration:.5},asetpts=PTS-STARTPTS,alimiter=limit=0.95:attack=5:release=50[aout]",
            audio_labels[0]
        ));
    } else if !audio_labels.is_empty() {
        let inputs = audio_labels.iter().map(|label| format!("[{label}]")).collect::<String>();
        graph.push(format!(
            "{inputs}amix=inputs={}:duration=longest:normalize=0,atrim=duration={duration:.5},asetpts=PTS-STARTPTS,alimiter=limit=0.95:attack=5:release=50[aout]",
            audio_labels.len()
        ));
    }
    (graph.join(";"), !audio_labels.is_empty())
}

fn preflight_wgpu_export(
    timeline: &Timeline,
    width: u32,
    height: u32,
) -> Result<(Vec<u8>, DecoderPool), String> {
    // Validate every visual source before creating the output file. Use a
    // throwaway pool: pre-decoding a 2px frame advances a sequential decoder,
    // and reusing that decoder for the full-resolution first frame can skip to
    // the next source frame when its conversion width changes.
    {
        let mut validation_pool = DecoderPool::default();
        for clip in timeline.clips.iter().filter(|clip| is_wgpu_visual_clip(clip)) {
            let path = clip.extra.get("path").and_then(Value::as_str)
                .filter(|path| !path.is_empty())
                .ok_or_else(|| format!("Visual clip '{}' has no source path", clip.id))?;
            let source_offset = clip.extra.get("sourceOffset").and_then(Value::as_f64).unwrap_or(0.0).max(0.0);
            if clip.extra.get("kind").and_then(Value::as_str) == Some("image") {
                validation_pool.still_frame(path, 2)?;
            } else {
                validation_pool.frame_at(&clip.id, path, source_offset, 2, false)?;
            }
        }
    }

    // Render frame zero with a fresh pool at the actual export sampling size.
    // Keep that pool for the remaining frames so sequential decode continues
    // from the correct first-frame position without decoding it twice.
    let mut decoder_pool = DecoderPool::default();
    let mut first_frame = Vec::new();
    render_wgpu_export_frame(timeline, 0.0, width, height, &mut decoder_pool, &mut first_frame)?;
    Ok((first_frame, decoder_pool))
}

/// True when this FFmpeg build lists `name` among its encoders (checked once per name).
fn ffmpeg_has_encoder(ffmpeg: &std::path::Path, name: &str) -> bool {
    use std::sync::{Mutex, OnceLock};
    static CACHE: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(known) = cache.lock().ok().and_then(|map| map.get(name).copied()) { return known; }
    let found = media_command(ffmpeg)
        .args(["-hide_banner", "-encoders"])
        .stdin(Stdio::null()).stderr(Stdio::null())
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).split_whitespace().any(|word| word == name))
        .unwrap_or(false);
    if let Ok(mut map) = cache.lock() { map.insert(name.to_owned(), found); }
    found
}

static EXPORT_CANCEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn export_project_wgpu(
    timeline: &Timeline,
    output_path: &str,
    width: u32,
    height: u32,
    fps: u32,
    id: u64,
    inputs: &[RenderInput],
    indices: &HashMap<String, usize>,
    duration: f64,
    decoder_pool: &mut DecoderPool,
    mut frame_pixels: Vec<u8>,
    include_audio: bool,
    crf: u32,
    format: &str,
    report_progress: &mut dyn FnMut(f64),
) -> Result<Value, String> {
    let is_avi = format == "avi";
    let (audio_inputs, audio_indices) = if include_audio {
        export_audio_inputs(timeline, inputs, indices)
    } else {
        (Vec::<RenderInput>::new(), HashMap::<String, usize>::new())
    };
    let (audio_graph, has_audio) = if include_audio {
        export_audio_filter_graph(timeline, &audio_indices, 1)
    } else {
        (String::new(), false)
    };
    let ffmpeg = multimedia_binary("ffmpeg");
    let audio_script = if has_audio { Some(filter_script(id, &audio_graph)?) } else { None };
    let mut command = media_command(&ffmpeg);
    command.args([
        "-hide_banner", "-loglevel", "error",
        "-f", "rawvideo", "-pixel_format", "rgba",
        "-video_size", &format!("{width}x{height}"),
        "-framerate", &fps.to_string(), "-i", "pipe:0",
    ]);
    for input in &audio_inputs {
        command.arg("-i").arg(&input.path);
    }
    if let Some(script) = audio_script.as_ref() {
        append_filter_graph_arg(&mut command, &ffmpeg, script);
    }
    command.args(["-map", "0:v:0"]);
    if has_audio {
        command.args(["-map", "[aout]"]);
    }
    command.args([
        "-t", &format!("{duration:.5}"), "-r", &fps.to_string(),
        "-c:v", "libx264", "-preset", "veryfast", "-crf", &crf.to_string(), "-pix_fmt", "yuv420p",
    ]);
    if has_audio {
        // AVI's classic audio codec is MP3, which every AVI player handles; AAC is the fallback.
        if is_avi && ffmpeg_has_encoder(&ffmpeg, "libmp3lame") {
            command.args(["-c:a", "libmp3lame", "-b:a", "192k"]);
        } else {
            command.args(["-c:a", "aac", "-b:a", "192k"]);
        }
    } else {
        command.arg("-an");
    }
    if is_avi {
        // AVI has no moov atom, so there is nothing to move to the front.
        command.arg("-y");
    } else {
        // MP4 and MOV (QuickTime) share the same H.264 + AAC streams.
        command.args(["-movflags", "+faststart", "-y"]);
    }
    command.arg(output_path)
        .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());

    let mut child = command.spawn().map_err(|error| {
        if let Some(script) = audio_script.as_ref() { let _ = std::fs::remove_file(script); }
        format!("Could not start FFmpeg encoder: {error}")
    })?;
    let stderr_reader = child.stderr.take().map(|mut stderr| thread::spawn(move || {
        // Drain stderr while frames are being written so a verbose encoder can
        // never fill the OS pipe and stall the render worker. Retain only a
        // bounded diagnostic tail.
        let mut captured = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            match stderr.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(read) => {
                    if captured.len() < 1024 * 1024 {
                        let keep = read.min(1024 * 1024 - captured.len());
                        captured.extend_from_slice(&chunk[..keep]);
                    }
                }
            }
        }
        captured
    }));

    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        let _ = stderr_reader.and_then(|reader| reader.join().ok());
        if let Some(script) = audio_script.as_ref() { let _ = std::fs::remove_file(script); }
        return Err("FFmpeg encoder did not expose its frame input".into());
    };
    let frame_count = (duration * fps as f64).ceil().max(1.0) as u64;
    // The frontend treats the first report as "rendering has started". The last
    // one percent is reserved for FFmpeg finishing the file.
    report_progress(0.0);
    let mut reported_percent = 0;
    let render_result = (|| -> Result<(), String> {
        for frame_index in 0..frame_count {
            if EXPORT_CANCEL.load(Ordering::Acquire) { return Err("Export cancelled".into()); }
            if frame_index > 0 {
                let frame_at = frame_index as f64 / fps as f64;
                render_wgpu_export_frame(timeline, frame_at, width, height, decoder_pool, &mut frame_pixels)?;
            }
            stdin.write_all(&frame_pixels)
                .map_err(|error| format!("FFmpeg stopped accepting WGPU-rendered frames: {error}"))?;
            // At most one event per whole percent, so polling is never flooded.
            let percent = (frame_index + 1) * 99 / frame_count;
            if percent > reported_percent {
                reported_percent = percent;
                report_progress(percent as f64 / 100.0);
            }
        }
        Ok(())
    })();
    drop(stdin);
    if render_result.is_err() {
        let _ = child.kill();
    }
    let status_result = child.wait();
    let stderr = stderr_reader.and_then(|reader| reader.join().ok()).unwrap_or_default();
    if let Some(script) = audio_script.as_ref() { let _ = std::fs::remove_file(script); }
    if let Err(error) = render_result {
        let _ = std::fs::remove_file(output_path);
        return Err(error);
    }
    let status = status_result.map_err(|error| format!("Could not wait for FFmpeg encoder: {error}"))?;
    if !status.success() {
        let _ = std::fs::remove_file(output_path);
        let detail = String::from_utf8_lossy(&stderr).trim().to_owned();
        return Err(if detail.is_empty() {
            "FFmpeg could not encode the WGPU-rendered export".into()
        } else {
            detail.chars().take(320).collect()
        });
    }
    Ok(json!({
        "outputPath": output_path, "duration": duration, "width": width, "height": height,
        "fps": fps, "renderBackend": "wgpu"
    }))
}

fn export_project(request: &Value, id: u64, report_progress: &mut dyn FnMut(f64)) -> Result<Value, String> {
    EXPORT_CANCEL.store(false, Ordering::Release);
    let timeline: Timeline = serde_json::from_value(request["timeline"].clone()).map_err(|e| format!("Invalid timeline: {e}"))?;
    let output_path = request["path"].as_str().ok_or("Export path is required")?;
    // H.264 4:2:0 output needs even dimensions. Normalize once so WGPU's
    // render target and FFmpeg's encoder always receive the same valid size.
    let width = (request["width"].as_u64().unwrap_or(1920).clamp(320, 3840) as u32) & !1;
    let height = (request["height"].as_u64().unwrap_or(1080).clamp(180, 2160) as u32) & !1;
    let fps = request["fps"].as_u64().unwrap_or(30).clamp(1, 120) as u32;
    // The export drawer maps Low/Medium/High/Max to progressively higher
    // H.264 quality while keeping the same WGPU render path and preset.
    let quality = request["quality"].as_u64().unwrap_or(2).min(3) as usize;
    let crf = [28u32, 23u32, 18u32, 15u32][quality];
    let include_audio = request["includeAudio"].as_bool().unwrap_or(true);
    let format = request["format"].as_str().unwrap_or("mp4").to_ascii_lowercase();
    let duration = project_duration(&timeline);
    if duration <= 0.0 { return Err("Add at least one clip before exporting".into()); }

    let (inputs, indices) = render_inputs(&timeline, true)?;
    ensure_export_does_not_overwrite_input(output_path, &inputs)?;

    if matches!(format.as_str(), "png" | "jpg" | "jpeg" | "webp" | "avif") {
        let at = request["at"].as_f64().unwrap_or(0.0).clamp(0.0, (duration - 1.0 / 120.0).max(0.0));
        let transparent = request["transparent"].as_bool().unwrap_or(false);
        let keep_metadata = request["metadata"].as_bool().unwrap_or(true);
        return export_still_image(
            &timeline, output_path, width, height, quality, &format, at, transparent, keep_metadata, report_progress,
        );
    }
    if !matches!(format.as_str(), "mp4" | "mov" | "avi") {
        return Err(format!("Unsupported video format: {format}"));
    }

    // WGPU is the sole video renderer for export. FFmpeg receives already
    // composited RGBA frames and handles audio filtering, encoding, and muxing.
    // A source WGPU cannot decode/render is reported before output starts;
    // never silently switch to a second visual implementation.
    let (first_frame, mut decoder_pool) = preflight_wgpu_export(&timeline, width, height)
        .map_err(|error| format!("WGPU export preflight failed: {error}"))?;
    export_project_wgpu(
        &timeline, output_path, width, height, fps, id,
        &inputs, &indices, duration, &mut decoder_pool, first_frame,
        include_audio, crf, &format, report_progress,
    )
}

/// Renders one WGPU frame at `at` seconds (the playhead) and encodes it with FFmpeg.
fn export_still_image(
    timeline: &Timeline,
    output_path: &str,
    width: u32,
    height: u32,
    quality: usize,
    format: &str,
    at: f64,
    transparent: bool,
    keep_metadata: bool,
    report_progress: &mut dyn FnMut(f64),
) -> Result<Value, String> {
    report_progress(0.0);
    let mut pool = DecoderPool::default();
    let mut pixels = Vec::new();
    render_wgpu_export_frame(timeline, at, width, height, &mut pool, &mut pixels)
        .map_err(|error| format!("WGPU image render failed: {error}"))?;
    if pixels.len() != (width as usize) * (height as usize) * 4 {
        return Err("Rendered frame has an unexpected size".into());
    }
    report_progress(0.6);

    let ffmpeg = multimedia_binary("ffmpeg");
    // Encoder argument sets to try in order; the first one this FFmpeg build accepts wins.
    let strings = |items: &[&str]| -> Vec<String> { items.iter().map(|item| item.to_string()).collect() };
    let candidates: Vec<Vec<String>> = match format {
        "png" => vec![strings(&["-c:v", "png", "-pix_fmt", if transparent { "rgba" } else { "rgb24" }])],
        "jpg" | "jpeg" => {
            let q = ["9", "5", "3", "1"][quality];
            vec![
                strings(&["-c:v", "mjpeg", "-q:v", q, "-pix_fmt", "yuvj420p"]),
                strings(&["-c:v", "mjpeg", "-q:v", q, "-strict", "unofficial", "-pix_fmt", "yuv420p"]),
            ]
        }
        "webp" => {
            let mut args = strings(&["-c:v", "libwebp"]);
            if quality == 3 { args.extend(strings(&["-lossless", "1"])); }
            else { args.extend(strings(&["-quality", ["60", "80", "92", "100"][quality]])); }
            if !transparent { args.extend(strings(&["-pix_fmt", "yuv420p"])); }
            vec![args]
        }
        "avif" => vec![
            strings(&["-c:v", "libaom-av1", "-still-picture", "1", "-cpu-used", "6",
                      "-crf", ["42", "32", "24", "12"][quality], "-b:v", "0", "-pix_fmt", "yuv420p"]),
            strings(&["-c:v", "libsvtav1", "-crf", ["52", "42", "32", "18"][quality], "-pix_fmt", "yuv420p"]),
        ],
        other => return Err(format!("Unsupported image format: {other}")),
    };

    let mut last_error = String::new();
    for encoder_args in &candidates {
        let mut command = media_command(&ffmpeg);
        command.args([
            "-hide_banner", "-loglevel", "error",
            "-f", "rawvideo", "-pixel_format", "rgba",
            "-video_size", &format!("{width}x{height}"), "-i", "pipe:0",
            "-frames:v", "1",
        ]);
        if !keep_metadata { command.args(["-map_metadata", "-1"]); }
        command.args(encoder_args).arg("-y").arg(output_path)
            .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(error) => return Err(format!("Could not start FFmpeg encoder: {error}")),
        };
        let stderr_reader = child.stderr.take().map(|mut stderr| thread::spawn(move || {
            let mut captured = Vec::new();
            let _ = stderr.read_to_end(&mut captured);
            captured
        }));
        if let Some(mut stdin) = child.stdin.take() {
            // A write error just means FFmpeg exited early; its status and stderr explain why.
            let _ = stdin.write_all(&pixels);
        }
        let status = child.wait().map_err(|error| format!("Could not wait for FFmpeg encoder: {error}"))?;
        let stderr = stderr_reader.and_then(|reader| reader.join().ok()).unwrap_or_default();
        let wrote_file = std::fs::metadata(output_path).map(|meta| meta.len() > 0).unwrap_or(false);
        if status.success() && wrote_file {
            last_error.clear();
            break;
        }
        let _ = std::fs::remove_file(output_path);
        last_error = String::from_utf8_lossy(&stderr).trim().to_owned();
        if last_error.is_empty() {
            last_error = format!("FFmpeg could not encode the {} image", format.to_ascii_uppercase());
        }
    }
    if !last_error.is_empty() {
        let hint = if matches!(format, "webp" | "avif") {
            format!("This FFmpeg build may not include a {} encoder. {}", format.to_ascii_uppercase(), last_error)
        } else { last_error };
        return Err(hint.chars().take(320).collect());
    }
    report_progress(1.0);
    Ok(json!({"outputPath": output_path, "width": width, "height": height, "renderBackend": "wgpu"}))
}

#[allow(dead_code)] // Legacy FFmpeg stream identity helper; WGPU requests use request ids.
fn preview_signature(timeline: &Timeline, width: u32, height: u32, fps: u32) -> Result<u64, String> {
    let mut hasher = DefaultHasher::new();
    "stella-preview-stream-v2".hash(&mut hasher);
    serde_json::to_vec(timeline).map_err(|e| e.to_string())?.hash(&mut hasher);
    width.hash(&mut hasher); height.hash(&mut hasher); fps.hash(&mut hasher);
    Ok(hasher.finish())
}

#[allow(dead_code)] // Kept as a compatibility path; visual preview currently uses WGPU only.
fn start_preview_stream(timeline: &Timeline, width: u32, height: u32, fps: u32, id: u64, signature: u64, origin_index: u64) -> Result<PreviewStream, String> {
    let (graph, inputs, duration, _) = export_filter_graph_mode(timeline, width, height, fps, false)?;
    let script = filter_script(id, &graph)?;
    let ffmpeg = multimedia_binary("ffmpeg");
    let mut command = media_command(&ffmpeg);
    command.args(["-hide_banner", "-loglevel", "error", "-filter_complex_threads", "4"]);
    append_filter_graph_arg(&mut command, &ffmpeg, &script);
    for input in inputs {
        if input.image { command.args(["-loop", "1", "-framerate", &fps.to_string()]); }
        else if input.seek > 0.0001 { command.args(["-accurate_seek", "-ss", &format!("{:.6}", input.seek)]); }
        command.args(["-threads", "0", "-i"]).arg(input.path);
    }
    command.args(["-map", "[vout]", "-an", "-t", &format!("{duration:.5}"),
        "-r", &fps.to_string(), "-fps_mode", "cfr", "-s", &format!("{width}x{height}"),
        "-pix_fmt", "rgba", "-flush_packets", "1", "-f", "rawvideo", "pipe:1"])
        .stdout(Stdio::piped()).stderr(Stdio::null()).stdin(Stdio::null());
    let mut child = command.spawn().map_err(|error| {
        let _ = std::fs::remove_file(&script);
        format!("Could not start FFmpeg preview stream: {error}")
    })?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill(); let _ = child.wait(); let _ = std::fs::remove_file(&script);
        return Err("FFmpeg preview stream has no output pipe".into());
    };
    let frame_bytes = width as usize * height as usize * 4;
    let capacity = (96 * 1024 * 1024 / frame_bytes.max(1)).clamp(4, 24);
    let ring = Arc::new(FrameRing {
        state: Mutex::new(RingState { frames: VecDeque::new(), free: Vec::new(), closed: false, ended: false }),
        changed: Condvar::new(),
        capacity,
    });
    let reader_ring = Arc::clone(&ring);
    thread::Builder::new()
        .name("stella-preview-reader".into())
        .spawn(move || preview_reader(stdout, reader_ring, frame_bytes))
        .map_err(|error| format!("Could not start preview reader: {error}"))?;
    Ok(PreviewStream {
        signature, width, height, fps, origin_index, child, ring, script, next_index: 0,
        last_index: None,
    })
}

/// Returns true only when a decoded frame can provably hide every layer below
/// it. Conditions are deliberately strict: alpha must be fully opaque, opacity
/// must be 1, and no crop/distortion/transition may expose anything underneath.
fn layer_fully_covers_canvas(frame: &DecodedFrame, uniforms: LayerUniforms, tw: u32, th: u32) -> bool {
    if !frame.opaque || tw == 0 || th == 0 || frame.width == 0 || frame.height == 0 {
        return false;
    }
    let epsilon = 0.0001_f32;
    if uniforms.geo0[3] < 0.9999
        || uniforms.transition[3].round() != 0.0
        // Non-Normal modes read the backdrop; layers below must stay available.
        || uniforms.fx2[1].round() != 0.0
        || uniforms.mask0[0] > 0.5
        || uniforms.adjustment_mask0[0] > 0.5
        || uniforms.crop.iter().any(|value| value.abs() > epsilon)
        || uniforms.distort.iter().any(|value| value.abs() > epsilon)
        || uniforms.geo0[..3].iter().any(|value| !value.is_finite())
        || uniforms.geo1[..2].iter().any(|value| !value.is_finite())
        || uniforms.geo0[0] <= 0.0 || uniforms.geo0[1] <= 0.0
    {
        return false;
    }

    let target_w = tw as f32;
    let target_h = th as f32;
    let source_aspect = frame.width as f32 / frame.height as f32;
    let target_aspect = target_w / target_h;
    let (fit_w, fit_h) = if source_aspect > target_aspect {
        (1.0, target_aspect / source_aspect)
    } else {
        (source_aspect / target_aspect, 1.0)
    };
    let layer_w = fit_w * target_w * uniforms.geo0[0];
    let layer_h = fit_h * target_h * uniforms.geo0[1];
    // Fragment coordinates are pixel centres, so keep a half-pixel safety
    // margin to ensure the anti-aliased edge never lets a lower layer show.
    let half_w = layer_w * 0.5 - 0.5;
    let half_h = layer_h * 0.5 - 0.5;
    if half_w <= 0.0 || half_h <= 0.0 {
        return false;
    }

    let center_x = uniforms.geo1[0] * target_w;
    let center_y = uniforms.geo1[1] * target_h;
    let angle = uniforms.geo0[2];
    let cos = angle.cos();
    let sin = angle.sin();
    let screen_half_w = target_w * 0.5 - 0.5;
    let screen_half_h = target_h * 0.5 - 0.5;
    for sx in [-screen_half_w, screen_half_w] {
        for sy in [-screen_half_h, screen_half_h] {
            let dx = sx - center_x;
            let dy = sy - center_y;
            // Inverse rotation exactly matches preview.wgsl's layer transform.
            let local_x = cos * dx + sin * dy;
            let local_y = -sin * dx + cos * dy;
            if local_x.abs() > half_w || local_y.abs() > half_h {
                return false;
            }
        }
    }
    true
}

/// Cheap necessary conditions for a layer to cover the canvas. Decode the top
/// candidate first, then confirm it against its actual frame dimensions below.
fn uniforms_may_cover_canvas(uniforms: &LayerUniforms) -> bool {
    let epsilon = 0.0001_f32;
    uniforms.geo0[3] >= 0.9999
        && uniforms.transition[3].round() == 0.0
        && uniforms.fx2[1].round() == 0.0
        && uniforms.mask0[0] <= 0.5
        && uniforms.adjustment_mask0[0] <= 0.5
        && uniforms.crop.iter().all(|value| value.abs() <= epsilon)
        && uniforms.distort.iter().all(|value| value.abs() <= epsilon)
        && uniforms.geo0[0] > 0.0 && uniforms.geo0[1] > 0.0
        && uniforms.geo0[0].max(uniforms.geo0[1]) >= 0.999
}

/// Layers are ordered bottom-to-top. The highest fully covering opaque layer
/// makes every lower draw redundant, while preserving all layers above it.
fn first_visible_layer(
    decoded: &[DecodedFrame],
    source_indices: &[usize],
    uniforms: &[LayerUniforms],
    tw: u32,
    th: u32,
) -> usize {
    for index in (0..source_indices.len()).rev() {
        let source_index = source_indices[index];
        if let (Some(frame), Some(layer_uniforms)) = (decoded.get(source_index), uniforms.get(index)) {
            if layer_fully_covers_canvas(frame, *layer_uniforms, tw, th) {
                return index;
            }
        }
    }
    0
}

impl PreviewEngine {
    /// Sole visual preview path: decode video/still-image frames in-process,
    /// then evaluate all active transforms, colors, effects and transitions in WGPU.
    /// Unsupported sources fail visibly rather than using a second visual engine.
    fn render_native(
        &mut self,
        timeline: &Timeline,
        frame_at: f64,
        width: u32,
        height: u32,
        request_id: u64,
        fps: u32,
        playing: bool,
        stepping: bool,
        decode_ms: &mut f64,
        ring_depth: &mut usize,
    ) -> Result<Option<PreviewRenderResult>, String> {
        // During an edit transition the incoming clip becomes a second GPU
        // layer before its timeline cut. The shader applies its transition mask;
        // the outgoing clip remains underneath, so no expensive FFmpeg graph is
        // started merely because the playhead is inside a transition.
        let mut ordered_video: Vec<&Clip> = timeline.clips.iter().filter(|clip| {
            clip.track.is_video() && clip.extra.get("kind").and_then(Value::as_str) != Some("audio")
        }).collect();
        ordered_video.sort_by(composite_clip_order);
        let mut incoming_transitions: HashMap<String, (String, f64)> = HashMap::new();
        let mut transition_source_context: HashMap<String, f64> = HashMap::new();
        let mut outgoing_transitions: HashMap<String, (String, f64)> = HashMap::new();
        for (left_index, right_index) in same_track_neighbor_indices(&ordered_video) {
            let left = ordered_video[left_index];
            let right = ordered_video[right_index];
            let (kind, duration) = match transition_between(left, right) {
                Some(value) => value,
                None => continue,
            };
            let transition_start = right.start - duration;
            if frame_at + 1e-7 >= transition_start && frame_at < right.end() - 1e-7 {
                transition_source_context.insert(right.id.clone(), duration);
            }
            if frame_at + 1e-7 >= transition_start && frame_at < right.start - 1e-7 {
                incoming_transitions.insert(right.id.clone(), (kind.clone(), duration));
                if kind == "dip" || kind == "push" {
                    outgoing_transitions.insert(left.id.clone(), (kind, duration));
                }
            }
        }

        let mut active: Vec<&Clip> = timeline.clips.iter().filter(|clip| {
            clip.track.is_video()
                && clip.extra.get("kind").and_then(Value::as_str) != Some("audio")
                && frame_at + 1e-7 >= clip.start
                && frame_at < clip.end() - 1e-7
        }).collect();
        for clip in &ordered_video {
            if incoming_transitions.contains_key(&clip.id) && !active.iter().any(|current| current.id == clip.id) {
                active.push(*clip);
            }
        }

        // Keep compositing order stable for every layer. Within one track, the
        // incoming clip must sit above the outgoing clip during its transition.
        active.sort_by(composite_clip_order);

        // Resolution-aware source sizing. Decode enough pixels to keep the
        // selected preview crisp without paying 1080p conversion/upload costs
        // when the user deliberately chooses a smaller preview quality.
        // The caps are 4:2:0 friendly and retain modest oversampling before the
        // GPU compositor scales to the exact selected output size.
        let max_source_width = match height {
            0..=240 => 640,   // 240p output: 426x240
            241..=480 => 960, // 480p output: 854x480
            481..=720 => 1440,// 720p output: 1280x720
            _ => 1920,        // 1080p output: 1920x1080
        };

        // Resolve animation and adjustment properties before scheduling source
        // work. A layer with zero resolved opacity contributes no pixels, so it
        // can be omitted from decoding, prefetch, upload, and compositing.
        let mut visible_active = Vec::with_capacity(active.len());
        let mut layer_uniforms = Vec::with_capacity(active.len());
        let mut source_speeds = Vec::with_capacity(active.len());
        let mut source_ramps: Vec<Option<Vec<(f64, f64)>>> = Vec::with_capacity(active.len());
        for clip in active.iter().copied() {
            let props = effective_props_for_clip(clip, &timeline.clips, frame_at);
            let base_props = clip.extra.get("props").unwrap_or(&Value::Null);
            let adjustment_mask = adjustment_mask_for_clip(clip, &timeline.clips, frame_at);
            let speed = props.pointer("/transform/speed").and_then(Value::as_f64)
                .unwrap_or(1.0).clamp(0.25, 10.0);
            let speed_ramp = speed_ramp_points(base_props);
            let speed = if speed_ramp.is_some() { clip_mean_speed(base_props) } else { speed };
            let keyframes = clip.extra.get("keyframes").unwrap_or(&Value::Null);
            let transition = incoming_transitions.get(&clip.id).map(|(kind, duration)| {
                (kind.as_str(), ((frame_at - (clip.start - duration)) / duration.max(1e-9)) as f32)
            });
            let transition_out = outgoing_transitions.get(&clip.id).map(|(kind, duration)| {
                (kind.as_str(), ((frame_at - (clip.end() - duration)) / duration.max(1e-9)) as f32)
            });
            let uniforms = LayerUniforms::from_props_with_keyframes_and_transitions_and_adjustment_mask(
                &props, base_props, &adjustment_mask, frame_at, keyframes, transition, transition_out,
            );
            if uniforms.opacity() <= 0.0 {
                continue;
            }
            visible_active.push(clip);
            layer_uniforms.push(uniforms);
            source_speeds.push(speed);
            source_ramps.push(speed_ramp);
        }
        active = visible_active;

        // A gap or an entirely transparent stack is a valid black frame and
        // should not start an FFmpeg process.
        if active.is_empty() {
            self.stream = None;
            let publish_started = Instant::now();
            publish_black_frame(request_id, width, height, frame_at)?;
            PREVIEW_PUBLISH_US.with(|value| value.set(publish_started.elapsed().as_micros() as u64));
            return Ok(Some(PreviewRenderResult::Published {
                width, height, at: frame_at, decode_ms: *decode_ms, ring_depth: *ring_depth,
            }));
        }

        // Several timeline layers may intentionally reference the same source
        // frame (for example, stacked copies with different transforms/opacity).
        // Decode that source/time only once, then fan the shared Arc pixel buffer
        // back out to every layer. Keep each layer's own index so compositing order
        // and per-layer uniforms remain unchanged.
        let mut sources: Vec<DecodeSource> = Vec::with_capacity(active.len());
        let mut source_indices = Vec::with_capacity(active.len());
        let mut source_lookup: HashMap<(String, i64), usize> = HashMap::new();
        for (layer_index, clip) in active.iter().enumerate() {
            let source = preview_source_path(clip);
            if source.is_empty() {
                return note_wgpu_preview_failure(4, format!("visual clip '{}' has an empty source path", clip.id));
            }
            if !std::path::Path::new(&source).is_file() {
                return note_wgpu_preview_failure(4, format!("source media is missing: {source}"));
            }
            let source_offset = clip.extra.get("sourceOffset").and_then(Value::as_f64).unwrap_or(0.0);
            let speed = source_speeds[layer_index];
            let source_time = if let Some(duration) = transition_source_context.get(&clip.id) {
                if frame_at < clip.start {
                    transition_preroll_source_time(source_offset, *duration * speed, (frame_at - (clip.start - duration)) * speed)
                } else {
                    transition_postroll_source_offset(source_offset, *duration * speed) + (frame_at - clip.start).max(0.0) * speed
                }
            } else if let Some(points) = &source_ramps[layer_index] {
                let span = clip.duration.max(1e-9);
                let u = ((frame_at - clip.start) / span).clamp(0.0, 1.0);
                (source_offset + span * speed_ramp_integral(points, u)).max(0.0)
            } else {
                (source_offset + (frame_at - clip.start) * speed).max(0.0)
            };
            let remaining = if let Some(points) = &source_ramps[layer_index] {
                let span = clip.duration.max(1e-9);
                let u = ((frame_at - clip.start) / span).clamp(0.0, 1.0);
                span * (speed_ramp_integral(points, 1.0) - speed_ramp_integral(points, u))
            } else {
                (clip.end() - frame_at).max(0.0) * speed
            };
            let uniforms = layer_uniforms[layer_index];
            // Decode close to the layer's displayed pixel size. A 15% picture-in-picture
            // clip needs far fewer source pixels than a full-canvas background. Keep a
            // 160px floor for motion/detail and use the largest scale axis for rotation.
            let layer_scale = uniforms.geo0[0].max(uniforms.geo0[1]).clamp(0.01, 10.0);
            let layer_max_width = ((max_source_width as f32 * layer_scale).ceil() as u32)
                .clamp(160, max_source_width);
            // Microsecond identity is deliberately finer than a video frame:
            // it merges duplicate layer requests without merging neighbouring
            // source frames from high-frame-rate footage.
            let is_still_image = clip.extra.get("kind").and_then(Value::as_str) == Some("image");
            let source_time_key = if is_still_image { 0 } else { (source_time * 1_000_000.0).round() as i64 };
            let lookup_key = (source.clone(), source_time_key);
            if let Some(&index) = source_lookup.get(&lookup_key) {
                sources[index].remaining = sources[index].remaining.max(remaining);
                sources[index].max_width = sources[index].max_width.max(layer_max_width);
                source_indices.push(index);
            } else {
                let index = sources.len();
                source_lookup.insert(lookup_key, index);
                sources.push(DecodeSource {
                    stream_key: clip.id.clone(), path: source, source_time, remaining,
                    max_width: layer_max_width, is_still_image,
                });
                source_indices.push(index);
            }
        }

        let source_paths: Vec<String> = sources.iter().map(|source| source.path.clone()).collect();
        // Both preview workers share one decoder coordinator. Each clip still
        // owns a dedicated decode thread, but the two render workers no longer
        // open duplicate FFmpeg contexts for the same clip or race its cursor.
        // The coordinator lock is released before GPU composition/readback, so
        // the next frame can decode while the previous frame is being presented.
        let decode_batch = |batch_sources: Vec<DecodeSource>| -> Result<DecodeBatch, String> {
            static DECODERS: OnceLock<Mutex<DecodeAheadWorker>> = OnceLock::new();
            let coordinator = DECODERS.get_or_init(|| Mutex::new(DecodeAheadWorker::new()));
            let mut coordinator = coordinator.lock()
                .map_err(|_| "per-clip decoder coordinator lock failed".to_owned())?;
            coordinator.decode(DecodeTask {
                sources: batch_sources,
                fps: fps as f64,
                prefetch: playing,
                stepping,
            })
        };
        let source_count = sources.len();
        let mut frames_by_source: Vec<Option<DecodedFrame>> = (0..source_count).map(|_| None).collect();
        let (mut total_decode_ms, mut total_transfer_us, mut total_convert_us, mut total_prefetched) =
            (0.0f64, 0u64, 0u64, 0usize);
        let top_layer = active.len() - 1;
        let top_source = source_indices[top_layer];
        let mut top_covers_canvas = false;

        // Decode the top opaque candidate first. If its actual frame covers the
        // canvas, all lower layers are invisible and do not need decode work.
        if active.len() > 1 && uniforms_may_cover_canvas(&layer_uniforms[top_layer]) {
            let batch = match decode_batch(vec![sources[top_source].clone()]) {
                Ok(batch) => batch,
                Err(error) => return note_wgpu_preview_failure(5, format!("source decoding failed: {error}")),
            };
            total_decode_ms += batch.decode_ms;
            total_transfer_us += batch.transfer_us;
            total_convert_us += batch.convert_us;
            total_prefetched += batch.prefetched_frames;
            if let Some(frame) = batch.frames.into_iter().next() {
                top_covers_canvas = layer_fully_covers_canvas(&frame, layer_uniforms[top_layer], width, height);
                frames_by_source[top_source] = Some(frame);
            }
        }

        if !top_covers_canvas {
            let remaining: Vec<usize> = (0..source_count)
                .filter(|&index| frames_by_source[index].is_none())
                .collect();
            if !remaining.is_empty() {
                let batch = match decode_batch(remaining.iter().map(|&index| sources[index].clone()).collect()) {
                    Ok(batch) => batch,
                    Err(error) => return note_wgpu_preview_failure(5, format!("source decoding failed: {error}")),
                };
                total_decode_ms += batch.decode_ms;
                total_transfer_us += batch.transfer_us;
                total_convert_us += batch.convert_us;
                total_prefetched += batch.prefetched_frames;
                for (index, frame) in remaining.into_iter().zip(batch.frames) {
                    frames_by_source[index] = Some(frame);
                }
            }
        }

        *decode_ms = total_decode_ms;
        PREVIEW_TRANSFER_US.with(|value| value.set(total_transfer_us));
        PREVIEW_CONVERT_US.with(|value| value.set(total_convert_us));
        *ring_depth = total_prefetched;
        // Hidden sources are not read below `first_kept`; their tiny placeholders
        // keep source indices stable without allocating a full RGBA frame.
        let decoded: Vec<DecodedFrame> = frames_by_source.into_iter().map(|frame| {
            frame.unwrap_or_else(|| DecodedFrame {
                width: 1, height: 1, pts_seconds: 0.0, rgba: Arc::new(vec![0u8; 4]), opaque: true,
            })
        }).collect();
        // Stable source-frame keys let the GPU keep one uploaded texture for
        // identical source frames shared by multiple clip layers.
        let source_keys: Vec<String> = active.iter().zip(source_indices.iter()).map(|(clip, &source_index)| {
            let frame = &decoded[source_index];
            let path = &source_paths[source_index];
            if clip.extra.get("kind").and_then(Value::as_str) == Some("image") {
                format!("still:{}:{}:{}x{}", path, frame.pts_seconds.to_bits(), frame.width, frame.height)
            } else {
                format!("{}:{}:{}x{}", path, frame.pts_seconds.to_bits(), frame.width, frame.height)
            }
        }).collect();
        let first_kept = if top_covers_canvas {
            top_layer
        } else {
            first_visible_layer(&decoded, &source_indices, &layer_uniforms, width, height)
        };
        let layers: Vec<GpuLayerFrame<'_>> = active.iter().enumerate().skip(first_kept).map(|(index, clip)| {
            let frame = &decoded[source_indices[index]];
            GpuLayerFrame {
                key: clip.id.as_str(),
                source_key: source_keys[index].as_str(),
                pixels: frame.rgba.as_slice(),
                width: frame.width,
                height: frame.height,
                uniforms: layer_uniforms[index],
            }
        }).collect();

        let composite_started = Instant::now();
        self.stream = None;
        PREVIEW_PATH.store(1, Ordering::Relaxed);
        PREVIEW_FALLBACK_REASON.store(0, Ordering::Relaxed);

        // On Windows, the preferred path renders into one of three WGPU-owned
        // GL textures shared with Raylib. A ready fence crosses the context
        // boundary; there is no mapped staging buffer or CPU pixel transfer.
        if GpuPreviewRenderer::shared_gl_available() {
            // WGPU/HAL or a vendor GL driver can panic on a lost shared context.
            // Catch that at the interop boundary so one panic cannot terminate
            // this preview job. The renderer mutex will be recovered by the
            // CPU-readback compositor on the next call, and shared GL stays off
            // for the remainder of this process.
            let shared_attempt = catch_unwind(AssertUnwindSafe(|| {
                GpuPreviewRenderer::composite_shared_gl(&layers, width, height)
            }));
            match shared_attempt {
                Ok(Ok(frame)) => {
                    PREVIEW_COMPOSITE_US.with(|value| value.set(composite_started.elapsed().as_micros() as u64));
                    return Ok(Some(PreviewRenderResult::SharedGl {
                        width, height, at: frame_at, decode_ms: *decode_ms,
                        ring_depth: *ring_depth, frame,
                    }));
                }
                Ok(Err(error)) => {
                    // If shared presentation cannot provide a safe slot, use the
                    // asynchronous readback path for this frame. Emit the exact
                    // first failure through the Windows debugger for diagnosis.
                    renderer::report_shared_gl_fallback(&format!(
                        "Stella shared GL preview fell back to CPU readback: {error}\n"
                    ));
                }
                Err(payload) => {
                    GpuPreviewRenderer::disable_shared_gl();
                    let detail = payload.downcast_ref::<&str>().map(|s| (*s).to_owned())
                        .or_else(|| payload.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "non-string panic payload".to_owned());
                    renderer::report_shared_gl_fallback(&format!(
                        "Stella shared GL preview panicked; disabling interop and retrying through WGPU CPU readback: {detail}\n"
                    ));
                }
            }
        }

        let readback = match GpuPreviewRenderer::composite_rgba_async(&layers, width, height) {
            Ok(receiver) => receiver,
            Err(error) => return note_wgpu_preview_failure(6, format!("GPU compositing submission failed: {error}")),
        };
        PREVIEW_COMPOSITE_US.with(|value| value.set(composite_started.elapsed().as_micros() as u64));
        // If interop is not available, preserve the existing mapped readback path.
        Ok(Some(PreviewRenderResult::Pending {
            width, height, at: frame_at, decode_ms: *decode_ms, ring_depth: *ring_depth, readback,
        }))
    }

    fn render(&mut self, request: &Value, id: u64) -> Result<PreviewRenderResult, String> {
        let mut decode_ms = 0.0;
        PREVIEW_TRANSFER_US.with(|value| value.set(0));
        PREVIEW_CONVERT_US.with(|value| value.set(0));
        PREVIEW_COMPOSITE_US.with(|value| value.set(0));
        PREVIEW_PUBLISH_US.with(|value| value.set(0));
        let mut ring_depth = 0usize;
        let result = (|| -> Result<PreviewRenderResult, String> {
            let timeline: Arc<Timeline> = if request["useSnapshot"].as_bool() == Some(true) {
                PREVIEW_SNAPSHOT.get()
                    .and_then(|slot| slot.lock().ok().and_then(|slot| slot.as_ref().map(|(_, timeline)| Arc::clone(timeline))))
                    .ok_or("Preview timeline snapshot is unavailable")?
            } else {
                Arc::new(serde_json::from_value(request["timeline"].clone()).map_err(|e| format!("Invalid timeline: {e}"))?)
            };
            let playing = request["playing"].as_bool().unwrap_or(false);
            let stepping = request["stepping"].as_bool().unwrap_or(false);
            let at = request["at"].as_f64().filter(|value| value.is_finite() && *value >= 0.0).unwrap_or(0.0);
            let height = request["height"].as_u64().unwrap_or(720).clamp(240, 1080) as u32;
            let width = ((height as f64 * 16.0 / 9.0).round() as u32) & !1;
            let fps = request["fps"].as_u64().unwrap_or(30).clamp(1, 120) as u32;
            let target_index = (at * fps as f64).round() as u64;
            let frame_at = target_index as f64 / fps as f64;

            // Both preview and export use the same in-process decoder and WGPU
            // compositor. There is deliberately no FFmpeg video-filter fallback:
            // a source WGPU cannot process fails visibly instead of rendering with
            // a second, visually different implementation.
            let native = self.render_native(
                &timeline, frame_at, width, height, id, fps, playing, stepping,
                &mut decode_ms, &mut ring_depth,
            )?;
            native.ok_or_else(|| "WGPU preview did not produce a frame; FFmpeg visual fallback is disabled".to_owned())
        })();
        if result.is_err() { self.stream = None; }
        result
    }
}

fn dispatch(request: Value) -> Result<Value, String> {
    if request["command"].as_str() == Some("models_status") {
        return models::model_status();
    }
    let backend = backend();
    let mut timeline = backend
        .timeline
        .lock()
        .map_err(|_| "Timeline lock failed".to_owned())?;
    let command = request["command"].as_str().ok_or("Command is required")?;
    let result = match command {
        "timeline_get" => serde_json::to_value(timeline.clone()).map_err(|e| e.to_string()),
        "timeline_inspector_at" => {
            let id = request["id"].as_str().ok_or("Clip id is required")?;
            let at = request["at"].as_f64()
                .filter(|value| value.is_finite() && *value >= 0.0)
                .ok_or("Inspector time is invalid")?;
            let clip = timeline.clips.iter().find(|clip| clip.id == id)
                .ok_or_else(|| format!("Clip {id} was not found"))?;
            let mut resolved_clip = clip.clone();
            let props = resolved_clip.extra.get("props").cloned().unwrap_or(Value::Null);
            let keyframes = resolved_clip.extra.get("keyframes").cloned().unwrap_or(Value::Null);
            resolved_clip.extra.insert(
                "props".into(),
                renderer::resolve_keyframed_props(&props, &keyframes, at),
            );
            resolved_clip.extra.remove("keyframes");
            Ok(json!({"clip": resolved_clip}))
        }
        "timeline_undo" => {
            let previous = backend.undo.lock().map_err(|_| "Undo history lock failed")?.pop()
                .ok_or("Nothing to undo")?;
            backend.redo.lock().map_err(|_| "Redo history lock failed")?.push(timeline.clone());
            *timeline = previous;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_redo" => {
            let next = backend.redo.lock().map_err(|_| "Redo history lock failed")?.pop()
                .ok_or("Nothing to redo")?;
            backend.undo.lock().map_err(|_| "Undo history lock failed")?.push(timeline.clone());
            *timeline = next;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_restore" => {
            // Recovery restores a complete, validated snapshot. It starts a fresh
            // undo history so pre-crash actions cannot be replayed against the
            // recovered state, and discards any half-finished live property edit.
            let restored: Timeline = serde_json::from_value(request["timeline"].clone())
                .map_err(|e| format!("Invalid recovery timeline: {e}"))?;
            let mut validated = Timeline::new(restored.clips)
                .map_err(|e| format!("Invalid recovery timeline: {e:?}"))?;
            validated.snapping = restored.snapping;
            // Magnetic editing is permanently off; ignore any saved value.
            validated.magnetic = false;
            *timeline = validated;
            *backend.property_edit.lock().map_err(|_| "Property edit lock failed")? = None;
            backend.undo.lock().map_err(|_| "Undo history lock failed")?.clear();
            backend.redo.lock().map_err(|_| "Redo history lock failed")?.clear();
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_initialize" => {
            let before = timeline.clone();
            let clips: Vec<Clip> =
                serde_json::from_value(request["clips"].clone()).map_err(|e| e.to_string())?;
            let snapping = timeline.snapping;
            *timeline = Timeline::new(clips).map_err(|e| format!("{e:?}"))?;
            timeline.snapping = snapping;
            timeline.magnetic = false;
            save_history(backend, before)?;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_add_clip" => {
            let before = timeline.clone();
            let clip: Clip =
                serde_json::from_value(request["clip"].clone()).map_err(|e| e.to_string())?;
            timeline.add_clip(clip).map_err(|e| format!("{e:?}"))?;
            save_history(backend, before)?;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_add_clips" => {
            let before = timeline.clone();
            let clips: Vec<Clip> =
                serde_json::from_value(request["clips"].clone()).map_err(|e| e.to_string())?;
            if clips.is_empty() { return Err("At least one clip is required".into()); }
            for clip in clips {
                timeline.add_clip(clip).map_err(|e| format!("{e:?}"))?;
            }
            save_history(backend, before)?;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_delete_clips" => {
            let before = timeline.clone();
            let ids = request["ids"].as_array().ok_or("Clip ids are required")?;
            if ids.is_empty() { return Err("At least one clip id is required".into()); }
            for id in ids {
                let id = id.as_str().ok_or("Clip ids must be strings")?;
                timeline.delete_clip(id).map_err(|e| format!("{e:?}"))?;
            }
            save_history(backend, before)?;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_replace_subtitles" => {
            let source_id = request["sourceClipId"].as_str().filter(|value| !value.is_empty())
                .ok_or("Subtitle source clip id is required")?;
            let source_clip = timeline.clips.iter().find(|clip| clip.id == source_id)
                .ok_or("The source video clip no longer exists")?;
            let source_kind = source_clip.extra.get("kind").and_then(Value::as_str).unwrap_or_default();
            let source_has_audio = source_clip.extra.get("hasAudio").and_then(Value::as_bool).unwrap_or(false)
                || source_kind == "audio";
            if !source_has_audio {
                return Err("The selected clip has no audio stream".into());
            }
            let clips: Vec<Clip> = serde_json::from_value(request["clips"].clone())
                .map_err(|e| e.to_string())?;
            if clips.is_empty() { return Err("At least one subtitle cue is required".into()); }
            for clip in &clips {
                let is_subtitle = clip.extra.get("props").and_then(|p| p.get("text"))
                    .and_then(|t| t.get("isSubtitle")).and_then(Value::as_bool) == Some(true);
                let belongs_to_source = clip.extra.get("props").and_then(|p| p.get("text"))
                    .and_then(|t| t.get("sourceClipId")).and_then(Value::as_str) == Some(source_id);
                if !is_subtitle || !belongs_to_source {
                    return Err("Subtitle cue metadata does not match its source clip".into());
                }
            }
            let before = timeline.clone();
            let old_ids: Vec<String> = timeline.clips.iter().filter(|clip| {
                clip.extra.get("props").and_then(|p| p.get("text"))
                    .and_then(|t| t.get("isSubtitle")).and_then(Value::as_bool) == Some(true)
                    && clip.extra.get("props").and_then(|p| p.get("text"))
                        .and_then(|t| t.get("sourceClipId")).and_then(Value::as_str) == Some(source_id)
            }).map(|clip| clip.id.clone()).collect();
            let replacement = (|| -> Result<(), String> {
                for id in old_ids { timeline.delete_clip(&id).map_err(|e| format!("{e:?}"))?; }
                for clip in clips { timeline.add_clip(clip).map_err(|e| format!("{e:?}"))?; }
                Ok(())
            })();
            if let Err(error) = replacement {
                *timeline = before;
                return Err(error);
            }
            save_history(backend, before)?;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_update_title_clip" => {
            let live = request["live"].as_bool().unwrap_or(false);
            let before = begin_history_change(backend, &timeline, live)?;
            let id = request["id"].as_str().ok_or("Title clip id is required")?;
            let path = request["path"].as_str().ok_or("Title image path is required")?;
            let text = request["text"].clone();
            let requested_at = request["at"].as_f64().filter(|value| value.is_finite());
            if !text.is_object() { return Err("Title properties must be an object".into()); }
            let clip = timeline.clips.iter_mut().find(|clip| clip.id == id)
                .ok_or_else(|| format!("Title clip {id} was not found"))?;
            if clip.extra.get("kind").and_then(Value::as_str) != Some("image") ||
               clip.extra.get("props").and_then(|props| props.get("text")).and_then(|value| value.get("isTitle")).and_then(Value::as_bool) != Some(true) {
                return Err("The selected clip is not a Stella title".into());
            }
            let old_text = clip.extra.get("props").and_then(|props| props.get("text"))
                .cloned().unwrap_or_else(|| json!({}));
            let mut keyed_text_properties = Vec::new();
            collect_changed_keyframeable_properties(&old_text, &text, "text", &mut keyed_text_properties);
            let previous_text_values: Vec<Option<Value>> = keyed_text_properties.iter().map(|(property_path, _)| {
                json_value_at_path(&old_text, property_path.strip_prefix("text.").unwrap_or(property_path)).cloned()
            }).collect();
            let at = requested_at.unwrap_or(clip.start).clamp(clip.start, clip.end());
            clip.extra.insert("path".into(), json!(path));
            clip.extra.insert("kind".into(), json!("image"));
            clip.extra.insert("hasAudio".into(), json!(false));
            let props = clip.extra.entry("props".into()).or_insert_with(|| json!({}));
            if !props.is_object() { *props = json!({}); }
            props["text"] = text;
            for ((property_path, value), previous_value) in keyed_text_properties.into_iter().zip(previous_text_values) {
                update_keyframe_property_on_clip_with_previous(clip, &property_path, value, at, previous_value);
            }
            commit_history_change(backend, before)?;
            if live { Ok(json!({"changed": true})) }
            else { serde_json::to_value(timeline.clone()).map_err(|e| e.to_string()) }
        }
        "timeline_group_clips" => {
            let before = timeline.clone();
            let ids: Vec<String> = serde_json::from_value(request["ids"].clone()).map_err(|e| e.to_string())?;
            let group_id = request["groupId"].as_str().ok_or("Group id is required")?;
            timeline.group_clips(&ids, group_id).map_err(|e| format!("{e:?}"))?;
            save_history(backend, before)?;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_ungroup_clip" => {
            let before = timeline.clone();
            timeline.ungroup_clip(request["id"].as_str().ok_or("Clip id is required")?)
                .map_err(|e| format!("{e:?}"))?;
            save_history(backend, before)?;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_separate_audio" => {
            let before = timeline.clone();
            let id = request["id"].as_str().ok_or("Clip id is required")?;
            let audio_id = request["audioId"].as_str().ok_or("Audio clip id is required")?;
            timeline.separate_audio(id, audio_id.to_owned()).map_err(|e| format!("{e:?}"))?;
            save_history(backend, before)?;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_link_clips" => {
            let before = timeline.clone();
            let video_id = request["videoId"].as_str().ok_or("Video clip id is required")?;
            let audio_id = request["audioId"].as_str().ok_or("Audio clip id is required")?;
            timeline.link_clips(video_id, audio_id).map_err(|e| format!("{e:?}"))?;
            save_history(backend, before)?;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_relink_clip" => {
            let before = timeline.clone();
            let id = request["id"].as_str().ok_or("Clip id is required")?;
            let path = request["path"].as_str().ok_or("Media path is required")?;
            let label = request["label"].as_str().unwrap_or_default();
            let duration = request["sourceDuration"].as_f64().ok_or("Media duration is required")?;
            let kind = request["kind"].as_str().unwrap_or_default();
            let has_audio = request["hasAudio"].as_bool().unwrap_or(false);
            timeline.relink_clip(id, path, label, duration, kind, has_audio).map_err(|e| format!("{e:?}"))?;
            save_history(backend, before)?;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_reattach_audio" => {
            let before = timeline.clone();
            let video_id = request["videoId"].as_str().ok_or("Video clip id is required")?;
            let audio_id = request["audioId"].as_str().ok_or("Audio clip id is required")?;
            timeline.reattach_audio(video_id, audio_id).map_err(|e| format!("{e:?}"))?;
            save_history(backend, before)?;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_unlink_clip" => {
            let before = timeline.clone();
            timeline.unlink_clip(request["id"].as_str().ok_or("Clip id is required")?)
                .map_err(|e| format!("{e:?}"))?;
            save_history(backend, before)?;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_move_clip" => {
            let before = timeline.clone();
            let track: TrackId =
                serde_json::from_value(request["track"].clone()).map_err(|e| e.to_string())?;
            timeline
                .move_clip(
                    request["id"].as_str().ok_or("Clip id is required")?,
                    request["start"].as_f64().ok_or("Start is required")?,
                    track,
                    request["playhead"].as_f64().unwrap_or(0.0),
                    request["snapThreshold"].as_f64().unwrap_or(0.0),
                )
                .map_err(|e| format!("{e:?}"))?;
            save_history(backend, before)?;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_trim_clip" => {
            let before = timeline.clone();
            timeline
                .trim_clip(
                    request["id"].as_str().ok_or("Clip id is required")?,
                    request["start"].as_f64().ok_or("Start is required")?,
                    request["end"].as_f64().ok_or("End is required")?,
                    request["sourceDuration"].as_f64(),
                )
                .map_err(|e| format!("{e:?}"))?;
            save_history(backend, before)?;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_split_clip" => {
            let before = timeline.clone();
            timeline
                .split_clip(
                    request["id"].as_str().ok_or("Clip id is required")?,
                    request["at"].as_f64().ok_or("Split time is required")?,
                    request["rightId"]
                        .as_str()
                        .ok_or("New clip id is required")?
                        .to_owned(),
                )
                .map_err(|e| format!("{e:?}"))?;
            save_history(backend, before)?;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_delete_clip" => {
            let before = timeline.clone();
            timeline
                .delete_clip(request["id"].as_str().ok_or("Clip id is required")?)
                .map_err(|e| format!("{e:?}"))?;
            save_history(backend, before)?;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_set_snapping" => {
            let before = timeline.clone();
            timeline.snapping = request["enabled"]
                .as_bool()
                .ok_or("Snapping value is required")?;
            save_history(backend, before)?;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_add_keyframe" => {
            let id = request["id"].as_str().ok_or("Clip id is required")?;
            let at = request["at"].as_f64().filter(|value| value.is_finite() && *value >= 0.0).ok_or("Keyframe time is invalid")?;
            let (current_props, current_keyframes, touched_paths) = {
                let clip = timeline.clips.iter().find(|clip| clip.id == id)
                    .ok_or_else(|| format!("Clip {id} was not found"))?;
                (clip.extra.get("props").cloned().unwrap_or_else(|| json!({})),
                 clip.extra.get("keyframes").cloned().unwrap_or_else(|| json!([])),
                 clip.extra.get("_keyframeEditedPaths").and_then(Value::as_array)
                    .map(|paths| paths.iter().filter_map(Value::as_str).map(str::to_owned).collect::<Vec<_>>())
                    .unwrap_or_default())
            };
            {
                let clip = timeline.clips.iter().find(|clip| clip.id == id)
                    .ok_or_else(|| format!("Clip {id} was not found"))?;
                if at < clip.start - 1e-4 || at > clip.end() + 1e-4 {
                    return Err("Keyframe must be inside the selected clip".into());
                }
                if let Some(keyframes) = clip.extra.get("keyframes") {
                    if !keyframes.is_array() { return Err("Clip keyframes are invalid".into()); }
                }
            }
            /* Seed each key with the clip's already-edited inspector values.
               Existing animated properties are sampled at this time so adding
               a key does not pull their curves back to the static clip value. */
            let mut properties = keyframeable_properties_at(&current_props, &current_keyframes, at, &touched_paths);
            /* Keyframes are per inspector tab: only that tab's properties are keyed. */
            let tab = request["tab"].as_str().filter(|t| matches!(*t, "transform" | "colors" | "effects" | "text"));
            let keyed_values = match tab {
                Some("transform") | None => request["values"].clone(),
                Some(_) => json!({}),
            };
            if let Some(tab) = tab {
                let prefix = format!("{tab}.");
                properties.retain(|(path, _)| path.strip_prefix("props.").unwrap_or(path).starts_with(&prefix));
                if tab != "transform" && properties.is_empty() {
                    return Err("Change a value in this tab first, then add its keyframe".into());
                }
            }
            let before = begin_history_change(backend, &timeline, false)?;
            let clip = timeline.clips.iter_mut().find(|clip| clip.id == id)
                .ok_or_else(|| format!("Clip {id} was not found"))?;
            let keyframes = clip.extra.entry("keyframes".into()).or_insert_with(|| json!([]));
            let list = keyframes.as_array_mut().ok_or("Clip keyframes are invalid")?;
            if let Some(existing) = list.iter_mut().find(|keyframe| (keyframe["time"].as_f64().unwrap_or(-1.0) - at).abs() < 0.0001) {
                if matches!(tab, Some("transform") | None) { existing["values"] = keyed_values.clone(); }
                for (path, value) in properties {
                    set_keyframe_property_value(existing, &path, value);
                }
            } else {
                let properties: Vec<Value> = properties.into_iter()
                    .take(MAX_KEYFRAME_PROPERTIES)
                    .map(|(path, value)| json!({"path": path, "value": value}))
                    .collect();
                list.push(json!({"time": at, "values": keyed_values.clone(),
                    "properties": properties, "curve": [0.3333, 0.3333, 0.6667, 0.6667]}));
            }
            list.sort_by(|a, b| a["time"].as_f64().unwrap_or(0.0).total_cmp(&b["time"].as_f64().unwrap_or(0.0)));
            commit_history_change(backend, before)?;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_delete_keyframe" => {
            let id = request["id"].as_str().ok_or("Clip id is required")?;
            let at = request["at"].as_f64().filter(|value| value.is_finite())
                .ok_or("Keyframe time is invalid")?;
            // Validate before opening an undo transaction, so an accidental
            // delete click away from a marker never creates an empty undo step.
            {
                let clip = timeline.clips.iter().find(|clip| clip.id == id)
                    .ok_or_else(|| format!("Clip {id} was not found"))?;
                let list = clip.extra.get("keyframes").and_then(Value::as_array)
                    .ok_or("Clip has no keyframes")?;
                if !list.iter().any(|keyframe|
                    (keyframe["time"].as_f64().unwrap_or(f64::NAN) - at).abs() < 0.00005) {
                    return Err("Keyframe could not be found".into());
                }
            }
            let before = begin_history_change(backend, &timeline, false)?;
            let clip = timeline.clips.iter_mut().find(|clip| clip.id == id)
                .ok_or_else(|| format!("Clip {id} was not found"))?;
            let list = clip.extra.get_mut("keyframes").and_then(Value::as_array_mut)
                .ok_or("Clip has no keyframes")?;
            let index = list.iter().position(|keyframe|
                (keyframe["time"].as_f64().unwrap_or(f64::NAN) - at).abs() < 0.00005)
                .ok_or("Keyframe could not be found")?;
            match request["tab"].as_str().filter(|t| matches!(*t, "transform" | "colors" | "effects" | "text")) {
                Some(tab) => {
                    /* Remove only this tab's data; drop the keyframe once nothing is left. */
                    let prefix = format!("{tab}.");
                    let keyframe = &mut list[index];
                    if tab == "transform" { keyframe["values"] = json!({}); }
                    if let Some(props) = keyframe["properties"].as_array_mut() {
                        props.retain(|p| !p["path"].as_str().map(|s| s.strip_prefix("props.").unwrap_or(s).starts_with(&prefix)).unwrap_or(false));
                    }
                    let no_values = keyframe["values"].as_object().map(|o| o.is_empty()).unwrap_or(true);
                    let no_props = keyframe["properties"].as_array().map(|a| a.is_empty()).unwrap_or(true);
                    if no_values && no_props { list.remove(index); }
                }
                None => { list.remove(index); }
            }
            commit_history_change(backend, before)?;
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_move_keyframe" => {
            let id = request["id"].as_str().ok_or("Clip id is required")?;
            let from = request["from"].as_f64().filter(|value| value.is_finite()).ok_or("Original keyframe time is invalid")?;
            let to = request["to"].as_f64().filter(|value| value.is_finite()).ok_or("New keyframe time is invalid")?;
            let live = request["live"].as_bool().unwrap_or(false);
            // Validate the move before opening an undo transaction. A blocked
            // drag (for example, dropping onto another keyframe) must not leave
            // an empty history snapshot behind.
            {
                let clip = timeline.clips.iter().find(|clip| clip.id == id)
                    .ok_or_else(|| format!("Clip {id} was not found"))?;
                if to < clip.start - 1e-4 || to > clip.end() + 1e-4 {
                    return Err("Keyframe must stay inside the selected clip".into());
                }
                let list = clip.extra.get("keyframes").and_then(Value::as_array)
                    .ok_or("Clip has no keyframes")?;
                let index = list.iter().position(|keyframe| (keyframe["time"].as_f64().unwrap_or(-1.0) - from).abs() < 0.00005)
                    .ok_or("Keyframe could not be found")?;
                if list.iter().enumerate().any(|(other, keyframe)| other != index &&
                    (keyframe["time"].as_f64().unwrap_or(-1.0) - to).abs() < 0.0001) {
                    return Err("Another keyframe already exists at that time".into());
                }
            }
            let before = begin_history_change(backend, &timeline, live)?;
            let clip = timeline.clips.iter_mut().find(|clip| clip.id == id)
                .ok_or_else(|| format!("Clip {id} was not found"))?;
            let list = clip.extra.get_mut("keyframes").and_then(Value::as_array_mut)
                .ok_or("Clip has no keyframes")?;
            let index = list.iter().position(|keyframe| (keyframe["time"].as_f64().unwrap_or(-1.0) - from).abs() < 0.00005)
                .ok_or("Keyframe could not be found")?;
            list[index]["time"] = json!(to);
            list.sort_by(|a, b| a["time"].as_f64().unwrap_or(0.0).total_cmp(&b["time"].as_f64().unwrap_or(0.0)));
            commit_history_change(backend, before)?;
            if live { Ok(json!({"changed": true})) }
            else { serde_json::to_value(timeline.clone()).map_err(|e| e.to_string()) }
        }
        "timeline_set_keyframe_curve" => {
            let id = request["id"].as_str().ok_or("Clip id is required")?;
            let at = request["at"].as_f64().filter(|value| value.is_finite()).ok_or("Keyframe time is invalid")?;
            let points = request["curve"].as_array().filter(|points| points.len() == 4).ok_or("Curve requires four control points")?;
            let mut curve = [0.0f64; 4];
            for (index, point) in points.iter().enumerate() {
                curve[index] = point.as_f64().filter(|value| value.is_finite()).ok_or("Curve control point is invalid")?;
            }
            curve[0] = curve[0].clamp(0.0, 1.0); curve[2] = curve[2].clamp(0.0, 1.0);
            curve[1] = curve[1].clamp(-1.0, 2.0); curve[3] = curve[3].clamp(-1.0, 2.0);
            let live = request["live"].as_bool().unwrap_or(false);
            let before = begin_history_change(backend, &timeline, live)?;
            let clip = timeline.clips.iter_mut().find(|clip| clip.id == id).ok_or_else(|| format!("Clip {id} was not found"))?;
            let keyframes = clip.extra.get_mut("keyframes").and_then(Value::as_array_mut).ok_or("Clip has no keyframes")?;
            let keyframe = keyframes.iter_mut().find(|frame| (frame["time"].as_f64().unwrap_or(f64::NAN) - at).abs() < 0.00005).ok_or("Keyframe could not be found")?;
            keyframe["curve"] = json!(curve);
            commit_history_change(backend, before)?;
            if live { Ok(json!({"changed": true})) }
            else { serde_json::to_value(timeline.clone()).map_err(|e| e.to_string()) }
        }
        "timeline_end_property_edit" => {
            let before = backend.property_edit.lock().map_err(|_| "Property edit lock failed")?.take();
            if let Some(before) = before { save_history(backend, before)?; }
            serde_json::to_value(timeline.clone()).map_err(|e| e.to_string())
        }
        "timeline_set_clip_property" => {
            let live = request["live"].as_bool().unwrap_or(false);
            let before = begin_history_change(backend, &timeline, live)?;
            let id = request["id"].as_str().ok_or("Clip id is required")?;
            let path = request["path"].as_str().ok_or("Property path is required")?;
            let value = request["value"].clone();
            let previous_value = timeline.clips.iter().find(|clip| clip.id == id)
                .and_then(|clip| clip.extra.get("props"))
                .and_then(|props| json_value_at_path(props, path)).cloned();
            set_timeline_clip_property(&mut timeline, id, path, value.clone())?;
            if let Some(at) = request["at"].as_f64().filter(|value| value.is_finite()) {
                update_keyframe_property_with_previous(&mut timeline, id, path, value, at, previous_value);
            }
            commit_history_change(backend, before)?;
            let speed_edit = path.strip_prefix("props.").unwrap_or(path) == "transform.speed";
            if live && !speed_edit { Ok(json!({"changed": true})) }
            else { serde_json::to_value(timeline.clone()).map_err(|e| e.to_string()) }
        }
        "timeline_set_clip_properties" => {
            let live = request["live"].as_bool().unwrap_or(false);
            let before = begin_history_change(backend, &timeline, live)?;
            let id = request["id"].as_str().ok_or("Clip id is required")?;
            let at = request["at"].as_f64().filter(|value| value.is_finite());
            let updates = request["properties"].as_array().ok_or("Property updates are required")?;
            let selected_index = timeline.clips.iter().position(|clip| clip.id == id)
                .ok_or_else(|| format!("Clip {id} was not found"))?;
            let group_id = timeline.clips[selected_index].extra.get("groupId")
                .and_then(Value::as_str).map(str::to_owned);
            // Transform scrubs only touch the selected clip. Clone sibling clips
            // only when this batch actually contains a group-shared color/effect
            // property, keeping per-frame inspector edits proportional to one clip.
            let update_group = group_id.is_some() && updates.iter().any(|update|
                update["path"].as_str().is_some_and(is_group_shared_property));
            let indices: Vec<_> = if update_group {
                let group = group_id.as_deref().unwrap();
                timeline.clips.iter().enumerate()
                    .filter_map(|(index, clip)| (clip.extra.get("groupId").and_then(Value::as_str) == Some(group)).then_some(index))
                    .collect()
            } else { vec![selected_index] };
            let mut working: Vec<_> = indices.iter().map(|&index| (index, timeline.clips[index].clone())).collect();
            for update in updates {
                let path = update["path"].as_str().ok_or("Property path is required")?;
                let value = update["value"].clone();
                let shared = is_group_shared_property(path) && group_id.is_some();
                for (index, clip) in &mut working {
                    if *index == selected_index || shared {
                        let previous_value = if *index == selected_index {
                            clip.extra.get("props").and_then(|props| json_value_at_path(props, path)).cloned()
                        } else { None };
                        set_clip_property(clip, path, value.clone())?;
                        if *index == selected_index {
                            if let Some(at) = at {
                                update_keyframe_property_on_clip_with_previous(clip, path, value.clone(), at, previous_value);
                            }
                        }
                    }
                }
            }
            for (index, clip) in working { timeline.clips[index] = clip; }
            commit_history_change(backend, before)?;
            if live { Ok(json!({"changed": true})) }
            else { serde_json::to_value(timeline.clone()).map_err(|e| e.to_string()) }
        }
        _ => Err(format!("Unsupported command: {command}")),
    };
    if result.is_ok() && command != "timeline_get" && command != "timeline_inspector_at" {
        TIMELINE_REVISION.fetch_add(1, Ordering::AcqRel);
    }
    result
}

fn save_history(backend: &Backend, before: Timeline) -> Result<(), String> {
    let mut undo = backend.undo.lock().map_err(|_| "Undo history lock failed")?;
    undo.push(before);
    if undo.len() > 64 { undo.remove(0); }
    backend.redo.lock().map_err(|_| "Redo history lock failed")?.clear();
    Ok(())
}

fn begin_history_change(backend: &Backend, timeline: &Timeline, live: bool) -> Result<Option<Timeline>, String> {
    let mut pending = backend.property_edit.lock().map_err(|_| "Property edit lock failed")?;
    if live {
        // Clone once at gesture start; do not clone the whole timeline on each
        // subsequent mouse-move frame.
        if pending.is_none() { *pending = Some(timeline.clone()); }
        Ok(None)
    } else {
        Ok(Some(pending.take().unwrap_or_else(|| timeline.clone())))
    }
}

fn commit_history_change(backend: &Backend, before: Option<Timeline>) -> Result<(), String> {
    if let Some(before) = before { save_history(backend, before)?; }
    Ok(())
}

fn keyframe_value_name(path: &str) -> Option<&'static str> {
    match path.strip_prefix("props.").unwrap_or(path) {
        "transform.position.x" => Some("x"),
        "transform.position.y" => Some("y"),
        "transform.scale.w" => Some("scaleW"),
        "transform.scale.h" => Some("scaleH"),
        "transform.rotation" => Some("rotation"),
        "transform.opacity" => Some("opacity"),
        _ => None,
    }
}

const MAX_KEYFRAME_PROPERTIES: usize = 64;

fn keyframe_property_path(path: &str, value: &Value) -> Option<String> {
    let path = path.strip_prefix("props.").unwrap_or(path);
    if path.is_empty() || path.len() >= 128 || path.split('.').any(|part| part.is_empty()) ||
        !(path.starts_with("transform.") || path.starts_with("colors.") ||
          path.starts_with("effects.") || path.starts_with("text.")) ||
        keyframe_value_name(path).is_some() ||
        path == "transform.speed" || path.ends_with(".linked") ||
        path == "colors.hsl.selected" || path == "effects.blur.mode" ||
        matches!(path, "text.isTitle" | "text.isSubtitle" | "text.sourceClipId" |
            "text.content" | "text.fontName" | "text.fontPath") {
        return None;
    }
    if matches!(path, "text.x" | "text.y" | "text.boxW" | "text.boxH" | "text.color") {
        return None;
    }
    if value.as_f64().is_some_and(f64::is_finite) || value.is_boolean() {
        Some(path.to_owned())
    } else {
        None
    }
}

fn collect_changed_keyframeable_properties(old: &Value, new: &Value, prefix: &str, out: &mut Vec<(String, Value)>) {
    let Some(object) = new.as_object() else { return; };
    for (name, child) in object {
        if out.len() >= MAX_KEYFRAME_PROPERTIES { break; }
        let path = if prefix.is_empty() { name.clone() } else { format!("{prefix}.{name}") };
        if keyframe_property_path(&path, child).is_some() {
            if old.get(name) != Some(child) {
                let value = child.as_bool().map(|enabled| json!(if enabled { 1.0 } else { 0.0 }))
                    .or_else(|| child.as_f64().filter(|number| number.is_finite()).map(|number| json!(number)));
                if let Some(value) = value { out.push((path, value)); }
            }
        } else if child.is_object() {
            collect_changed_keyframeable_properties(old.get(name).unwrap_or(&Value::Null), child, &path, out);
        }
    }
}

/* ---- Speed ramp -------------------------------------------------------
   props.transform.speedRamp = [{"t": 0..1, "s": speed multiplier}, ...]
   `t` is the normalised position along the clip on the timeline. Between two
   points the speed eases with a smoothstep in log-speed space; the Stella
   frontend draws exactly the same curve. Source time is the integral of it. */
fn speed_ramp_points(props: &Value) -> Option<Vec<(f64, f64)>> {
    let array = props.pointer("/transform/speedRamp")?.as_array()?;
    let mut points: Vec<(f64, f64)> = array.iter().filter_map(|point| {
        let t = point["t"].as_f64()?;
        let s = point["s"].as_f64()?;
        (t.is_finite() && s.is_finite()).then(|| (t.clamp(0.0, 1.0), s.clamp(0.1, 10.0)))
    }).collect();
    if points.len() < 2 { return None; }
    points.sort_by(|a, b| a.0.total_cmp(&b.0));
    Some(points)
}

fn speed_ramp_rate(points: &[(f64, f64)], u: f64) -> f64 {
    let u = u.clamp(0.0, 1.0);
    if u <= points[0].0 { return points[0].1; }
    for pair in points.windows(2) {
        let (t0, s0) = pair[0];
        let (t1, s1) = pair[1];
        if u <= t1 {
            let f = ((u - t0) / (t1 - t0).max(1e-9)).clamp(0.0, 1.0);
            let eased = f * f * (3.0 - 2.0 * f);
            return (s0.ln() + (s1.ln() - s0.ln()) * eased).exp();
        }
    }
    points[points.len() - 1].1
}

/* Integral of the rate from 0 to u (u normalised): source seconds per timeline second, summed. */
fn speed_ramp_integral(points: &[(f64, f64)], u: f64) -> f64 {
    let u = u.clamp(0.0, 1.0);
    let mut bounds = vec![0.0];
    bounds.extend(points.iter().map(|p| p.0));
    bounds.push(1.0);
    let mut total = 0.0;
    for pair in bounds.windows(2) {
        let a = pair[0];
        if a >= u { break; }
        let b = pair[1].min(u);
        if b <= a { continue; }
        const STEPS: usize = 24;
        let h = (b - a) / STEPS as f64;
        let mut sum = speed_ramp_rate(points, a) + speed_ramp_rate(points, b);
        for i in 1..STEPS {
            let weight = if i % 2 == 1 { 4.0 } else { 2.0 };
            sum += weight * speed_ramp_rate(points, a + h * i as f64);
        }
        total += sum * h / 3.0;
    }
    total
}

/* Average playback speed of a clip: the ramp's mean, or the constant speed. */
fn clip_mean_speed(props: &Value) -> f64 {
    match speed_ramp_points(props) {
        Some(points) => speed_ramp_integral(&points, 1.0).clamp(0.05, 10.0),
        None => props.pointer("/transform/speed").and_then(Value::as_f64)
            .filter(|v| v.is_finite() && *v > 0.0).unwrap_or(1.0).clamp(0.25, 10.0),
    }
}

fn keyframeable_properties_at(props: &Value, keyframes: &Value, at: f64, touched_paths: &[String]) -> Vec<(String, Value)> {
    let resolved = renderer::resolve_keyframed_props(props, keyframes, at);
    let mut properties = Vec::new();
    for path in touched_paths {
        if properties.len() >= MAX_KEYFRAME_PROPERTIES { break; }
        let Some(value) = json_value_at_path(&resolved, path) else { continue; };
        if keyframe_property_path(path, value).is_none() { continue; }
        let value = value.as_bool().map(|enabled| json!(if enabled { 1.0 } else { 0.0 }))
            .or_else(|| value.as_f64().filter(|number| number.is_finite()).map(|number| json!(number)));
        if let Some(value) = value { properties.push((path.clone(), value)); }
    }
    properties
}

fn set_keyframe_property_value(keyframe: &mut Value, path: &str, value: Value) {
    if !keyframe["properties"].is_array() { keyframe["properties"] = json!([]); }
    let Some(properties) = keyframe["properties"].as_array_mut() else { return; };
    if let Some(property) = properties.iter_mut().find(|property| property["path"].as_str() == Some(path)) {
        property["value"] = value;
    } else if properties.len() < MAX_KEYFRAME_PROPERTIES {
        properties.push(json!({"path": path, "value": value}));
    }
}

fn mark_keyframe_property_touched(clip: &mut Clip, path: &str, value: &Value) {
    let Some(property_path) = keyframe_property_path(path, value) else { return; };
    if keyframe_value_name(&property_path).is_some() { return; }
    let paths = clip.extra.entry("_keyframeEditedPaths".into()).or_insert_with(|| json!([]));
    if !paths.is_array() { *paths = json!([]); }
    let Some(paths) = paths.as_array_mut() else { return; };
    if paths.iter().filter_map(Value::as_str).any(|existing| existing == property_path) { return; }
    if paths.len() < MAX_KEYFRAME_PROPERTIES { paths.push(json!(property_path)); }
}

fn json_value_at_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let path = path.strip_prefix("props.").unwrap_or(path);
    let mut value = root;
    for part in path.split('.') { value = value.get(part)?; }
    Some(value)
}

fn update_keyframe_property_on_clip(clip: &mut Clip, path: &str, value: Value, at: f64) {
    update_keyframe_property_on_clip_with_previous(clip, path, value, at, None);
}

fn update_keyframe_property_on_clip_with_previous(
    clip: &mut Clip, path: &str, value: Value, at: f64, _previous_value: Option<Value>,
) {
    let field = keyframe_value_name(path);
    let property_path = path.strip_prefix("props.").unwrap_or(path);
    let numeric_value = value.as_f64().filter(|value| value.is_finite());
    let stored_value = numeric_value.map(|number| json!(number))
        .or_else(|| value.as_bool().map(|enabled| json!(if enabled { 1.0 } else { 0.0 })));
    if field.is_none() && (stored_value.is_none() || keyframe_property_path(property_path, &value).is_none()) { return; }
    if field.is_none() { mark_keyframe_property_touched(clip, property_path, &value); }
    /* Inspector edits update an explicitly placed keyframe at this time, but
       never create a keyframe or add a new inspector channel to another tab's key. */
    let at = at.clamp(clip.start, clip.end());
    let Some(list) = clip.extra.get_mut("keyframes").and_then(Value::as_array_mut) else { return; };
    let tab = if field.is_some() { "transform" } else {
        property_path.split('.').next().unwrap_or("")
    };
    if let Some(keyframe) = list.iter_mut().find(|keyframe|
        (keyframe["time"].as_f64().unwrap_or(f64::NEG_INFINITY) - at).abs() <= 0.00005 &&
        keyframe_has_inspector_tab(keyframe, tab)) {
        if let Some(field) = field {
            if !keyframe["values"].is_object() { keyframe["values"] = json!({}); }
            keyframe["values"][field] = value;
        } else {
            set_keyframe_property_value(keyframe, property_path, stored_value.unwrap());
        }
    }
}

fn keyframe_has_inspector_tab(keyframe: &Value, tab: &str) -> bool {
    if tab == "transform" && keyframe["values"].as_object().is_some_and(|values| !values.is_empty()) {
        return true;
    }
    let prefix = format!("{tab}.");
    keyframe["properties"].as_array().is_some_and(|properties| properties.iter().any(|property| {
        property["path"].as_str().is_some_and(|path|
            path.strip_prefix("props.").unwrap_or(path).starts_with(&prefix))
    }))
}

fn update_keyframe_property_with_previous(
    timeline: &mut Timeline, id: &str, path: &str, value: Value, at: f64, previous_value: Option<Value>,
) {
    if let Some(clip) = timeline.clips.iter_mut().find(|clip| clip.id == id) {
        update_keyframe_property_on_clip_with_previous(clip, path, value, at, previous_value);
    }
}

fn set_json_path(root: &mut Value, parts: &[&str], value: Value) {
    let Some((head, tail)) = parts.split_first() else { return; };
    if tail.is_empty() {
        root[head] = value;
        return;
    }
    if !root[head].is_object() { root[head] = json!({}); }
    set_json_path(&mut root[head], tail, value);
}

fn set_clip_property(clip: &mut Clip, path: &str, value: Value) -> Result<(), String> {
    // The C inspector sends paths rooted at the serialized clip ("props.*"),
    // but this function has already extracted clip.extra["props"]. Keeping
    // that prefix would write to props.props.* where neither preview nor export
    // looks for values. Accept both serialized and relative property paths.
    let path = path.strip_prefix("props.").unwrap_or(path);
    let parts: Vec<_> = path.split('.').filter(|part| !part.is_empty()).collect();
    if parts.is_empty() || parts.len() > 8 { return Err("Invalid property path".into()); }
    let mut props = clip.extra.remove("props").unwrap_or_else(|| json!({}));
    if !props.is_object() { props = json!({}); }
    // Changing playback speed changes how long the clip is on the timeline:
    // the same source span now takes span / speed seconds.
    let speed_edit = path == "transform.speed";
    let ramp_edit = path == "transform.speedRamp";
    let old_speed = clip_mean_speed(&props);
    let new_speed = value.as_f64().filter(|v| v.is_finite() && *v > 0.0).map(|v| v.clamp(0.25, 10.0));
    let value = match (speed_edit, new_speed) { (true, Some(v)) => json!(v), _ => value };
    set_json_path(&mut props, &parts, value);
    /* A plain speed edit replaces any speed ramp. */
    if speed_edit && new_speed.is_some() {
        if let Some(transform) = props.get_mut("transform").and_then(Value::as_object_mut) {
            transform.remove("speedRamp");
        }
    }
    let new_mean = if ramp_edit { Some(clip_mean_speed(&props)) } else { None };
    clip.extra.insert("props".into(), props);
    if let Some(new_mean) = new_mean {
        /* Same source span, new average speed: the clip gets shorter or longer. */
        let source_span = clip.duration * old_speed;
        clip.duration = (source_span / new_mean).max(0.05);
    }
    if speed_edit {
        if let Some(new_speed) = new_speed {
            let source_span = clip.duration * old_speed;
            clip.duration = (source_span / new_speed).max(0.05);
        }
    }
    Ok(())
}

fn is_group_shared_property(path: &str) -> bool {
    path.starts_with("props.effects.") || path.starts_with("props.colors.")
}

fn set_timeline_clip_property(timeline: &mut Timeline, id: &str, path: &str, value: Value) -> Result<(), String> {
    let selected = timeline.clips.iter().position(|clip| clip.id == id)
        .ok_or_else(|| format!("Clip {id} was not found"))?;
    let group_id = timeline.clips[selected].extra.get("groupId").and_then(Value::as_str).map(str::to_owned);
    let indices: Vec<_> = if is_group_shared_property(path) {
        group_id.as_deref().map(|group| timeline.clips.iter().enumerate()
            .filter_map(|(index, clip)| (clip.extra.get("groupId").and_then(Value::as_str) == Some(group)).then_some(index))
            .collect()).unwrap_or_else(|| vec![selected])
    } else { vec![selected] };
    let mut updated = Vec::with_capacity(indices.len());
    let mut indices = indices;
    if matches!(path.strip_prefix("props.").unwrap_or(path), "transform.speed" | "transform.speedRamp") {
        if let Some(linked) = timeline.clips[selected].linked_clip_id.clone() {
            if let Some(li) = timeline.clips.iter().position(|c| c.id == linked) {
                if !indices.contains(&li) { indices.push(li); }
            }
        }
    }
    for index in indices {
        let mut clip = timeline.clips[index].clone();
        set_clip_property(&mut clip, path, value.clone())?;
        updated.push((index, clip));
    }
    for (index, clip) in updated { timeline.clips[index] = clip; }
    Ok(())
}

fn c_string(value: String) -> *mut c_char {
    CString::new(value.replace('\0', "\\0"))
        .expect("NUL bytes replaced")
        .into_raw()
}

/// Synchronously dispatches inexpensive timeline commands. Returns owned JSON;
/// release it with `pluto_backend_free`.
#[no_mangle]
pub unsafe extern "C" fn pluto_backend_request(input: *const c_char) -> *mut c_char {
    let output = catch_unwind(AssertUnwindSafe(|| {
        if input.is_null() {
            return json!({"ok":false,"error":"Null request"}).to_string();
        }
        let text = CStr::from_ptr(input).to_string_lossy();
        match serde_json::from_str::<Value>(&text)
            .map_err(|e| e.to_string())
            .and_then(dispatch)
        {
            Ok(value) => json!({"ok":true,"result":value}).to_string(),
            Err(error) => json!({"ok":false,"error":error}).to_string(),
        }
    }))
    .unwrap_or_else(|_| "{\"ok\":false,\"error\":\"Backend panic\"}".into());
    c_string(output)
}

/// Queues an expensive task and returns its request id. Results arrive via poll.
#[no_mangle]
pub unsafe extern "C" fn pluto_backend_submit(input: *const c_char) -> u64 {
    catch_unwind(AssertUnwindSafe(|| {
        if input.is_null() {
            return 0;
        }
        let mut request: Value = match serde_json::from_str(&CStr::from_ptr(input).to_string_lossy()) {
            Ok(value) => value,
            Err(_) => return 0,
        };
        let backend = backend();
        let command = request["command"].as_str().unwrap_or_default().to_owned();
        if command == "cancel_model_download" {
            let download_id = request["downloadId"].as_u64().unwrap_or(0);
            if let Ok(active) = backend.model_cancellations.lock() {
                if let Some(cancel) = active.get(&download_id) {
                    cancel.store(true, Ordering::Release);
                }
            }
            return download_id;
        }
        if command == "cancel_export" {
            EXPORT_CANCEL.store(true, Ordering::Release);
            return 1;
        }
        if command == "cancel_transcription" {
            let task_id = request["transcriptionId"].as_u64().unwrap_or(0);
            if let Ok(active) = backend.model_cancellations.lock() {
                if let Some(cancel) = active.get(&task_id) {
                    cancel.store(true, Ordering::Release);
                }
            }
            return task_id;
        }
        if command == "download_model" {
            let tier = request["tier"].as_str().unwrap_or_default();
            if models::model_for_tier(tier).is_none() { return 0; }
            let id = backend.next_task.fetch_add(1, Ordering::Relaxed);
            let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
            if let Ok(mut active) = backend.model_cancellations.lock() {
                active.insert(id, Arc::clone(&cancel));
            } else { return 0; }
            if backend.model_task_tx.send((id, tier.to_owned(), cancel)).is_ok() {
                return id;
            }
            if let Ok(mut active) = backend.model_cancellations.lock() { active.remove(&id); }
            return 0;
        }
        if command == "transcribe_clip" {
            /* Always hand a well-formed command to the transcription worker. It owns
               model/file/audio validation and emits a detailed failure event. Rejecting
               these conditions here returned task id 0, hiding the actual cause in C. */
            let id = backend.next_task.fetch_add(1, Ordering::Relaxed);
            let cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
            if let Ok(mut active) = backend.model_cancellations.lock() {
                active.insert(id, Arc::clone(&cancel));
            } else { return 0; }
            if backend.transcription_task_tx.send((id, request, cancel)).is_ok() { return id; }
            if let Ok(mut active) = backend.model_cancellations.lock() { active.remove(&id); }
            return 0;
        }
        let is_preview = command == "preview_frame";
        if is_preview {
            let mut current = backend.preview_inflight.load(Ordering::Acquire);
            loop {
                if current >= MAX_PREVIEW_IN_FLIGHT { return 0; }
                match backend.preview_inflight.compare_exchange_weak(
                    current, current + 1, Ordering::AcqRel, Ordering::Acquire,
                ) {
                    Ok(_) => break,
                    Err(actual) => current = actual,
                }
            }
            let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
            request["submittedAtMs"] = json!(now_ms);
        }
        if is_preview && request["timeline"].is_null() {
            let snapshot_ready = match backend.timeline.lock() {
                Ok(timeline) => {
                    let slot = PREVIEW_SNAPSHOT.get_or_init(|| Mutex::new(None));
                    match slot.lock() {
                        Ok(mut slot) => {
                            // Timeline edits bump a revision in dispatch. Playback frame
                            // requests therefore use an O(1) version check instead of
                            // walking every clip and property with structural equality.
                            let revision = TIMELINE_REVISION.load(Ordering::Acquire);
                            if !slot.as_ref().is_some_and(|(cached_revision, _)| *cached_revision == revision) {
                                *slot = Some((revision, Arc::new(timeline.clone())));
                            }
                            true
                        }
                        Err(_) => false,
                    }
                }
                Err(_) => false,
            };
            if !snapshot_ready { backend.preview_inflight.fetch_sub(1, Ordering::AcqRel); return 0; }
            request["useSnapshot"] = json!(true);
        } else if matches!(command.as_str(), "preview_frame" | "export_project") && request["timeline"].is_null() {
            let timeline = match backend.timeline.lock() {
                Ok(timeline) => timeline.clone(),
                Err(_) => { if is_preview { backend.preview_inflight.fetch_sub(1, Ordering::AcqRel); } return 0; }
            };
            request["timeline"] = match serde_json::to_value(timeline) {
                Ok(value) => value,
                Err(_) => { if is_preview { backend.preview_inflight.fetch_sub(1, Ordering::AcqRel); } return 0; }
            };
        }
        let id = backend.next_task.fetch_add(1, Ordering::Relaxed);
        let preview_worker = if is_preview && !backend.preview_task_txs.is_empty() {
            let index = backend.preview_next_worker.fetch_add(1, Ordering::Relaxed) as usize
                % backend.preview_task_txs.len();
            Some(&backend.preview_task_txs[index])
        } else { None };
        let sender = if is_preview { preview_worker.unwrap() }
            else if command == "generate_proxy" { &backend.proxy_task_tx }
            else { &backend.task_tx };
        if sender.send((id, request)).is_ok() {
            id
        } else {
            if is_preview { backend.preview_inflight.fetch_sub(1, Ordering::AcqRel); }
            0
        }
    }))
    .unwrap_or(0)
}

/// Returns one completed background task as JSON, or null when the queue is empty.
#[no_mangle]
pub extern "C" fn pluto_backend_poll() -> *mut c_char {
    catch_unwind(AssertUnwindSafe(|| match backend().event_rx.lock() {
        Ok(rx) => match rx.try_recv() {
            Ok(value) => c_string(value),
            Err(TryRecvError::Empty | TryRecvError::Disconnected) => std::ptr::null_mut(),
        },
        Err(_) => std::ptr::null_mut(),
    }))
    .unwrap_or(std::ptr::null_mut())
}

/// Transfers ownership of a completed preview pixel buffer to the caller.
/// `owner` is an opaque handle that must be returned to
/// `pluto_backend_release_preview_pixels` after the synchronous texture upload.
/// The pixel pointer remains valid until that release call.
#[no_mangle]
pub unsafe extern "C" fn pluto_backend_take_preview_frame(
    request_id: u64,
    pixels: *mut *const u8,
    byte_len: *mut usize,
    width: *mut u32,
    height: *mut u32,
    at: *mut f64,
    owner: *mut *mut std::ffi::c_void,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if pixels.is_null() || byte_len.is_null() || width.is_null() || height.is_null() ||
            at.is_null() || owner.is_null() { return 0; }
        let Some(frames) = PREVIEW_FRAMES.get() else { return 0; };
        let Ok(mut frames) = frames.lock() else { return 0; };
        let Some(frame) = frames.remove(&request_id) else { return 0; };
        if frame.request_id != request_id || frame.pixels.is_empty() {
            recycle_preview_buffer(frame.pixels);
            return 0;
        }
        *width = frame.width;
        *height = frame.height;
        *at = frame.at;
        *byte_len = frame.pixels.len();
        let buffer = frame.pixels;
        *pixels = buffer.as_ptr();
        let boxed = Box::new(buffer);
        *owner = Box::into_raw(boxed) as *mut std::ffi::c_void;
        1
    })).unwrap_or(0)
}

/// Register Raylib's current WGL context before the first preview request.
/// The patched WGPU HAL uses it as the native WGL share context when creating
/// its hidden context, before WGPU allocates any GL resources.
#[no_mangle]
pub extern "C" fn pluto_backend_set_gl_share_context(
    context: *mut std::ffi::c_void,
    device_context: *mut std::ffi::c_void,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        renderer::set_host_gl_context(context as usize, device_context as usize) as i32
    })).unwrap_or(0)
}

/// Disable WGPU/OpenGL direct presentation when the host cannot see a returned
/// texture in its WGL share group. Subsequent preview requests use CPU readback.
#[no_mangle]
pub extern "C" fn pluto_backend_disable_gl_share() -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        GpuPreviewRenderer::disable_shared_gl();
        1
    })).unwrap_or(0)
}

/// Takes a shared OpenGL preview frame. No CPU pixels are returned: `texture_id`
/// is a WGPU-owned texture name in the host context's WGL share group. The host
/// probes `ready_fence` visibility before selecting a GPU wait or producer-finish fallback.
#[no_mangle]
pub unsafe extern "C" fn pluto_backend_take_gl_preview_frame(
    request_id: u64,
    texture_id: *mut u32,
    width: *mut u32,
    height: *mut u32,
    at: *mut f64,
    slot_token: *mut u64,
    ready_fence: *mut *mut std::ffi::c_void,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if texture_id.is_null() || width.is_null() || height.is_null() || at.is_null() ||
            slot_token.is_null() || ready_fence.is_null() { return 0; }
        let Some(frames) = PREVIEW_SHARED_GL_FRAMES.get() else { return 0; };
        let Ok(mut frames) = frames.lock() else { return 0; };
        let Some(entry) = frames.remove(&request_id) else { return 0; };
        if entry.request_id != request_id || entry.frame.texture_id == 0 || entry.frame.slot_token == 0 {
            let _ = GpuPreviewRenderer::discard_shared_gl_frame(entry.frame);
            return 0;
        }
        *texture_id = entry.frame.texture_id;
        *width = entry.frame.width;
        *height = entry.frame.height;
        *at = entry.at;
        *slot_token = entry.frame.slot_token;
        *ready_fence = entry.frame.ready_fence as *mut std::ffi::c_void;
        1
    })).unwrap_or(0)
}

/// Discard a shared GL frame which the UI decided was stale and never sampled.
#[no_mangle]
pub extern "C" fn pluto_backend_discard_gl_preview_frame(request_id: u64) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        let Some(frames) = PREVIEW_SHARED_GL_FRAMES.get() else { return 0; };
        let Ok(mut frames) = frames.lock() else { return 0; };
        let Some(entry) = frames.remove(&request_id) else { return 0; };
        GpuPreviewRenderer::discard_shared_gl_frame(entry.frame).unwrap_or(false) as i32
    })).unwrap_or(0)
}

/// Completes the WGPU producer context for drivers where its ready fence is
/// not visible through the Raylib WGL share group.
#[no_mangle]
pub extern "C" fn pluto_backend_finish_gl_preview_frame(slot_token: u64) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        #[cfg(windows)]
        { GpuPreviewRenderer::finish_shared_gl_frame(slot_token).unwrap_or(false) as i32 }
        #[cfg(not(windows))]
        { let _ = slot_token; 0 }
    })).unwrap_or(0)
}

/// Try to release a displayed texture with a host GLsync. The backend checks
/// that WGPU can see the object before queuing a server-side wait. Returns 0
/// when the caller must use the glFinish fallback instead.
#[no_mangle]
pub extern "C" fn pluto_backend_release_gl_preview_frame_fenced(
    slot_token: u64,
    ui_fence: *mut std::ffi::c_void,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        #[cfg(windows)]
        { GpuPreviewRenderer::try_release_shared_gl_frame_with_fence(slot_token, ui_fence as usize).unwrap_or(false) as i32 }
        #[cfg(not(windows))]
        { let _ = (slot_token, ui_fence); 0 }
    })).unwrap_or(0)
}

/// Release a displayed texture slot after Raylib calls glFinish following its
/// final draw. This is the driver-independent reverse-handoff fallback.
#[no_mangle]
pub extern "C" fn pluto_backend_release_gl_preview_frame(slot_token: u64) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        GpuPreviewRenderer::release_shared_gl_frame(slot_token).unwrap_or(false) as i32
    })).unwrap_or(0)
}

/// Releases a pixel buffer previously returned by `pluto_backend_take_preview_frame`.
#[no_mangle]
pub unsafe extern "C" fn pluto_backend_release_preview_pixels(owner: *mut std::ffi::c_void) {
    if owner.is_null() { return; }
    let buffer = Box::from_raw(owner as *mut Vec<u8>);
    recycle_preview_buffer(*buffer);
}

/// Copies the requested raw preview frame into caller-owned memory. Returns 1 on
/// success, -1 when the buffer is too small (required length is still written),
/// and 0 when this frame is no longer available. Retained for ABI compatibility.
#[no_mangle]
pub unsafe extern "C" fn pluto_backend_copy_preview_frame(
    request_id: u64,
    destination: *mut u8,
    capacity: usize,
    width: *mut u32,
    height: *mut u32,
    byte_len: *mut usize,
    at: *mut f64,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if width.is_null() || height.is_null() || byte_len.is_null() || at.is_null() { return 0; }
        let Some(frames) = PREVIEW_FRAMES.get() else { return 0; };
        let Ok(mut frames) = frames.lock() else { return 0; };
        let Some(frame) = frames.get(&request_id) else { return 0; };
        if frame.request_id != request_id || frame.pixels.is_empty() { return 0; }
        *width = frame.width;
        *height = frame.height;
        *byte_len = frame.pixels.len();
        *at = frame.at;
        if destination.is_null() || capacity < frame.pixels.len() { return -1; }
        std::ptr::copy_nonoverlapping(frame.pixels.as_ptr(), destination, frame.pixels.len());
        let completed = frames.remove(&request_id).expect("preview frame existed while locked");
        drop(frames);
        recycle_preview_buffer(completed.pixels);
        1
    })).unwrap_or(0)
}

#[no_mangle]
pub unsafe extern "C" fn pluto_backend_free(value: *mut c_char) {
    if !value.is_null() {
        drop(CString::from_raw(value));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_clip(id: &str) -> Clip {
        Clip {
            id: id.into(),
            track: TrackId::V1,
            start: 0.0,
            duration: 2.0,
            label: "Test clip".into(),
            linked_clip_id: None,
            extra: HashMap::new(),
        }
    }

    #[test]
    fn adjustment_layer_mask_is_carried_to_lower_video_clips_only_while_active() {
        let mut base = test_clip("base");
        base.track = TrackId::V1;
        base.start = 0.0;
        base.duration = 3.0;

        let mut adjustment = test_clip("adjustment");
        adjustment.track = TrackId::V2;
        adjustment.start = 0.5;
        adjustment.duration = 1.0;
        adjustment.extra.insert("props".into(), json!({
            "adjustmentLayer": {"enabled": true},
            "mask": {"enabled": true, "points": [[0.1, 0.2], [0.9, 0.2], [0.5, 0.9]]}
        }));

        let active = adjustment_mask_for_clip(&base, &[base.clone(), adjustment.clone()], 1.0);
        assert_eq!(active["enabled"].as_bool(), Some(true));
        assert_eq!(active["points"].as_array().map(|points| points.len()), Some(3));

        let inactive = adjustment_mask_for_clip(&base, &[base.clone(), adjustment.clone()], 2.0);
        assert!(inactive.is_null());

        let adjustment_masked_clip = adjustment_mask_for_clip(&adjustment, &[base, adjustment.clone()], 1.0);
        assert!(adjustment_masked_clip.is_null(), "an adjustment layer must not mask itself");
    }

    #[test]
    fn adjustment_layers_merge_effects_and_colors_only_while_active_above_clip() {
        let mut base = test_clip("base");
        base.extra.insert("props".into(), json!({
            "effects": {"grain": {"enabled": true, "amount": 12.0}},
            "colors": {"light": {"exposure": 5.0}}
        }));
        let mut adjustment = test_clip("adjustment");
        adjustment.track = TrackId::V2;
        adjustment.start = 0.5;
        adjustment.duration = 1.0;
        adjustment.extra.insert("props".into(), json!({
            "adjustmentLayer": {"enabled": true},
            "effects": {"crt": {"enabled": true, "amount": 70.0}},
            "colors": {"light": {"exposure": -12.0}}
        }));

        let active = effective_props_for_clip(&base, &[base.clone(), adjustment.clone()], 1.0);
        assert_eq!(active["effects"]["grain"]["enabled"], true);
        assert_eq!(active["effects"]["crt"]["enabled"], true);
        assert_eq!(active["colors"]["light"]["exposure"], -12.0);

        let inactive = effective_props_for_clip(&base, &[base.clone(), adjustment], 2.0);
        assert!(inactive["effects"]["crt"].is_null());
        assert_eq!(inactive["colors"]["light"]["exposure"], 5.0);
        assert!(base.extra["props"]["effects"]["crt"].is_null(), "saved base clip props must remain unchanged");
    }

    #[test]
    fn wgpu_preview_reports_errors_instead_of_using_ffmpeg_visual_fallback() {
        let error = note_wgpu_preview_failure(5, "unsupported test pixel format").unwrap_err();
        assert!(error.contains("FFmpeg visual fallback is disabled"));
        assert!(error.contains("unsupported test pixel format"));
    }

    #[test]
    fn wgpu_is_the_visual_renderer_for_video_and_still_image_clips() {
        let mut video = test_clip("wgpu-video");
        video.extra.insert("path".into(), json!("video.mp4"));
        let mut image = test_clip("wgpu-image");
        image.extra.insert("kind".into(), json!("image"));
        image.extra.insert("path".into(), json!("still.png"));
        assert!(is_wgpu_visual_clip(&video));
        assert!(is_wgpu_visual_clip(&image));

        let mut audio = test_clip("wgpu-audio");
        audio.track = TrackId::A1;
        assert!(!is_wgpu_visual_clip(&audio));
    }

    #[test]
    fn wgpu_export_passes_only_audio_sources_to_ffmpeg() {
        let mut video = test_clip("video");
        video.extra.insert("path".into(), json!("video.mp4"));
        let mut image = test_clip("image");
        image.extra.insert("kind".into(), json!("image"));
        image.extra.insert("path".into(), json!("still.png"));
        let mut audio = test_clip("audio");
        audio.track = TrackId::A1;
        audio.extra.insert("path".into(), json!("music.wav"));

        let timeline = Timeline { clips: vec![video, image, audio], ..Timeline::default() };
        let inputs = vec![
            RenderInput { path: "video.mp4".into(), image: false, seek: 0.0 },
            RenderInput { path: "still.png".into(), image: true, seek: 0.0 },
            RenderInput { path: "music.wav".into(), image: false, seek: 0.0 },
        ];
        let indices = HashMap::from([
            ("video".to_owned(), 0),
            ("image".to_owned(), 1),
            ("audio".to_owned(), 2),
        ]);
        let (audio_inputs, audio_indices) = export_audio_inputs(&timeline, &inputs, &indices);
        assert_eq!(audio_inputs.len(), 1);
        assert_eq!(audio_inputs[0].path, "music.wav");
        assert_eq!(audio_indices.get("audio"), Some(&0));
        assert!(!audio_indices.contains_key("video"));
        assert!(!audio_indices.contains_key("image"));
    }

    #[test]
    fn wgpu_audio_graph_accounts_for_raw_video_input_zero() {
        let mut clip = test_clip("audio-lane");
        clip.track = TrackId::A1;
        clip.extra.insert("path".into(), json!("music.wav"));
        let mut timeline = Timeline::default();
        timeline.clips.push(clip);
        let mut indices = HashMap::new();
        indices.insert("audio-lane".into(), 0);

        let mut second = test_clip("audio-lane-second");
        second.track = TrackId::A2;
        second.start = 1.0;
        second.extra.insert("path".into(), json!("music.wav"));
        timeline.clips.push(second);
        indices.insert("audio-lane-second".into(), 0);

        let (graph, has_audio) = export_audio_filter_graph(&timeline, &indices, 1);
        assert!(has_audio);
        assert!(graph.contains("[1:a]asplit=2"), "reused audio inputs need a split before independent clip filters: {graph}");
        assert!(graph.contains("[aout]"));
    }

    #[test]
    fn export_rejects_output_that_is_the_same_as_source_media() {
        let directory = std::env::temp_dir().join(format!("pluto-export-path-test-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let source = directory.join("source.mp4");
        std::fs::write(&source, b"source").unwrap();
        let inputs = vec![RenderInput { path: source.to_string_lossy().into_owned(), image: false, seek: 0.0 }];

        let same_path = source.to_string_lossy().into_owned();
        let error = ensure_export_does_not_overwrite_input(&same_path, &inputs).unwrap_err();
        assert!(error.contains("same file as source media"));

        let different_path = directory.join("export.mp4").to_string_lossy().into_owned();
        assert!(ensure_export_does_not_overwrite_input(&different_path, &inputs).is_ok());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn ffi_dispatch_returns_structured_error_for_unknown_command() {
        let error = dispatch(json!({"command":"unknown"})).unwrap_err();
        assert!(error.contains("Unsupported command"));
    }

    #[test]
    fn inspector_transform_paths_update_the_values_read_by_preview() {
        let mut clip = test_clip("transform-test");

        // These fully-qualified paths match those emitted by Frontend/right_panel.h.
        for (path, value) in [
            ("props.transform.position.x", json!(960.0)),
            ("props.transform.position.y", json!(540.0)),
            ("props.transform.scale.w", json!(150.0)),
            ("props.transform.scale.h", json!(80.0)),
            ("props.transform.rotation", json!(90.0)),
            ("props.transform.opacity", json!(25.0)),
            ("props.transform.crop.left", json!(120.0)),
            ("props.transform.distort.tl", json!(12.0)),
        ] {
            set_clip_property(&mut clip, path, value).unwrap();
        }

        let props = clip.extra.get("props").expect("clip props should exist");
        assert!(props.get("props").is_none(), "must not create props.props");
        assert_eq!(props["transform"]["crop"]["left"].as_f64(), Some(120.0));
        assert_eq!(props["transform"]["distort"]["tl"].as_f64(), Some(12.0));

        let uniforms = LayerUniforms::from_props(props, 0.0);
        assert!((uniforms.geo0[0] - 1.5).abs() < 0.0001, "scale X");
        assert!((uniforms.geo0[1] - 0.8).abs() < 0.0001, "scale Y");
        assert!((uniforms.geo0[2] - std::f32::consts::FRAC_PI_2).abs() < 0.0001, "rotation");
        assert!((uniforms.opacity() - 0.25).abs() < 0.0001, "opacity");
        assert!((uniforms.geo1[0] - 0.5).abs() < 0.0001, "position X");
        assert!((uniforms.geo1[1] - 0.5).abs() < 0.0001, "position Y");
        assert!((uniforms.crop[0] - (120.0 / 1920.0)).abs() < 0.0001, "crop left");
        assert!((uniforms.distort[0] - 12.0).abs() < 0.0001, "distort top-left");
    }

    #[test]
    fn inspector_color_and_effect_paths_are_written_at_renderer_root() {
        let mut clip = test_clip("color-effects-test");
        set_clip_property(&mut clip, "props.colors.light.exposure", json!(1.5)).unwrap();
        set_clip_property(&mut clip, "props.colors.hsl.0.hue", json!(42.0)).unwrap();
        set_clip_property(&mut clip, "props.effects.blur.enabled", json!(true)).unwrap();

        let props = &clip.extra["props"];
        assert!(props.get("props").is_none(), "must not create props.props");
        assert_eq!(props["colors"]["light"]["exposure"].as_f64(), Some(1.5));
        assert_eq!(props["colors"]["hsl"]["0"]["hue"].as_f64(), Some(42.0));
        assert_eq!(props["effects"]["blur"]["enabled"].as_bool(), Some(true));
    }

    #[test]
    fn hsl_hue_bands_keep_independent_values_when_selection_changes() {
        let mut clip = test_clip("hsl-independent-bands");

        // Yellow (band 3) and red (band 1) must remain independent. Changing
        // the selected band is UI state and must not overwrite either grade.
        set_clip_property(&mut clip, "props.colors.hsl.3.hue", json!(24.0)).unwrap();
        set_clip_property(&mut clip, "props.colors.hsl.3.saturation", json!(62.0)).unwrap();
        set_clip_property(&mut clip, "props.colors.hsl.3.lightness", json!(-18.0)).unwrap();
        set_clip_property(&mut clip, "props.colors.hsl.1.hue", json!(-12.0)).unwrap();
        set_clip_property(&mut clip, "props.colors.hsl.1.saturation", json!(35.0)).unwrap();
        set_clip_property(&mut clip, "props.colors.hsl.selected", json!(1)).unwrap();

        let props = &clip.extra["props"];
        assert_eq!(props["colors"]["hsl"]["3"]["hue"].as_f64(), Some(24.0));
        assert_eq!(props["colors"]["hsl"]["3"]["saturation"].as_f64(), Some(62.0));
        assert_eq!(props["colors"]["hsl"]["3"]["lightness"].as_f64(), Some(-18.0));
        assert_eq!(props["colors"]["hsl"]["1"]["hue"].as_f64(), Some(-12.0));
        assert_eq!(props["colors"]["hsl"]["1"]["saturation"].as_f64(), Some(35.0));
        assert_eq!(props["colors"]["hsl"]["selected"].as_i64(), Some(1));

        set_clip_property(&mut clip, "props.colors.hsl.selected", json!(3)).unwrap();
        let props = &clip.extra["props"];
        assert_eq!(props["colors"]["hsl"]["selected"].as_i64(), Some(3));
        assert_eq!(props["colors"]["hsl"]["3"]["saturation"].as_f64(), Some(62.0));
        assert_eq!(props["colors"]["hsl"]["1"]["saturation"].as_f64(), Some(35.0));
    }

    #[test]
    fn inspector_edits_at_a_keyframe_update_only_that_keyframe_channel() {
        let mut clip = test_clip("keyframe-edit-test");
        clip.extra.insert("keyframes".into(), json!([
            {"time": 0.0, "values": {"x": 10.0, "opacity": 100.0}},
            {"time": 1.0, "values": {"x": 20.0, "opacity": 75.0}},
            {"time": 2.0, "values": {"x": 30.0, "opacity": 50.0}}
        ]));

        update_keyframe_property_on_clip(&mut clip, "props.transform.position.x", json!(42.0), 1.0);
        update_keyframe_property_on_clip(&mut clip, "props.transform.opacity", json!(35.0), 1.0);
        update_keyframe_property_on_clip(&mut clip, "props.transform.scale.w", json!(150.0), 1.0);

        let frames = clip.extra["keyframes"].as_array().unwrap();
        assert_eq!(frames[0]["values"]["x"].as_f64(), Some(10.0));
        assert_eq!(frames[1]["values"]["x"].as_f64(), Some(42.0));
        assert_eq!(frames[1]["values"]["opacity"].as_f64(), Some(35.0));
        assert_eq!(frames[1]["values"]["scaleW"].as_f64(), Some(150.0));
        assert_eq!(frames[2]["values"]["x"].as_f64(), Some(30.0));
    }

    #[test]
    fn transition_pairing_ignores_interleaved_clips_on_other_video_lanes() {
        let mut first = test_clip("first-v1");
        first.start = 0.0;
        first.duration = 2.0;
        first.extra.insert("props".into(), json!({"transitionOut":{"type":"crossfade","duration":0.8}}));
        let mut overlay = test_clip("overlay-v2");
        overlay.track = TrackId::V2;
        overlay.start = 0.8;
        overlay.duration = 0.5;
        let mut second = test_clip("second-v1");
        second.start = 2.0;
        second.duration = 2.0;

        let mut ordered = vec![&first, &overlay, &second];
        ordered.sort_by(|a, b| a.track.sort_index().cmp(&b.track.sort_index()).then_with(|| a.start.total_cmp(&b.start)));
        let pairs = same_track_neighbor_indices(&ordered);
        assert_eq!(pairs.len(), 1);
        assert_eq!(ordered[pairs[0].0].id, "first-v1");
        assert_eq!(ordered[pairs[0].1].id, "second-v1");
        assert_eq!(transition_between(ordered[pairs[0].0], ordered[pairs[0].1]), Some(("crossfade".to_owned(), 0.8)));
    }

    #[test]
    fn transition_duration_is_capped_by_both_adjacent_clip_handles() {
        let mut left = test_clip("transition-left");
        left.start = 0.0;
        left.duration = 1.0;
        left.extra.insert("props".into(), json!({"transitionOut":{"type":"crossfade","duration":1.8}}));
        /* Legacy seek bookkeeping must not bypass the effective-duration cap. */
        left.extra.insert("previewSeekAdjusted".into(), json!(true));
        let mut right = test_clip("transition-right");
        right.start = 1.0;
        right.duration = 0.6;
        assert_eq!(transition_between(&left, &right), Some(("crossfade".to_owned(), 0.3)));
    }

    #[test]
    fn new_transition_types_are_preserved_from_clip_properties() {
        for kind in ["zoom", "spin", "blur", "checker", "dip", "crossfade", "push", "flash"] {
            let mut clip = test_clip(kind);
            clip.extra.insert("props".into(), json!({"transitionOut":{"type":kind,"duration":0.6}}));
            assert_eq!(transition_out(&clip).map(|value| value.0), Some(kind.to_owned()));
        }
    }

    #[test]
    fn legacy_fadeblack_alias_keeps_the_full_dip_to_black_behavior() {
        let mut clip = test_clip("legacy-dip");
        clip.extra.insert("props".into(), json!({"transitionOut":{"type":"fadeblack","duration":0.6}}));
        assert_eq!(transition_out(&clip).map(|value| value.0), Some("dip".to_owned()));
    }

    #[test]
    fn opaque_full_canvas_layer_safely_culls_lower_compositing_layers() {
        let frame = DecodedFrame {
            width: 1920,
            height: 1080,
            pts_seconds: 0.0,
            rgba: Arc::new(Vec::new()),
            opaque: true,
        };
        let mut uniforms = LayerUniforms::identity();
        assert!(layer_fully_covers_canvas(&frame, uniforms, 1280, 720));

        uniforms.geo0[0] = 0.75;
        assert!(!layer_fully_covers_canvas(&frame, uniforms, 1280, 720));
        uniforms = LayerUniforms::identity();
        uniforms.geo0[3] = 0.85;
        assert!(!layer_fully_covers_canvas(&frame, uniforms, 1280, 720));
        uniforms = LayerUniforms::identity();
        uniforms.transition[3] = 1.0;
        assert!(!layer_fully_covers_canvas(&frame, uniforms, 1280, 720));
        uniforms = LayerUniforms::identity();
        uniforms.crop[0] = 0.01;
        assert!(!layer_fully_covers_canvas(&frame, uniforms, 1280, 720));
        uniforms = LayerUniforms::identity();
        uniforms.fx2[1] = 2.0; // blend modes need the layers underneath
        assert!(!layer_fully_covers_canvas(&frame, uniforms, 1280, 720));
        uniforms = LayerUniforms::identity();
        uniforms.mask0[0] = 1.0;
        assert!(!layer_fully_covers_canvas(&frame, uniforms, 1280, 720));

        let transparent = DecodedFrame { opaque: false, ..frame };
        assert!(!layer_fully_covers_canvas(&transparent, LayerUniforms::identity(), 1280, 720));
    }

    #[test]
    fn uniform_cover_precheck_rejects_blend_and_partial_layers() {
        let mut uniforms = LayerUniforms::identity();
        assert!(uniforms_may_cover_canvas(&uniforms));
        uniforms.fx2[1] = 1.0;
        assert!(!uniforms_may_cover_canvas(&uniforms));
        uniforms = LayerUniforms::identity();
        uniforms.geo0[3] = 0.9;
        assert!(!uniforms_may_cover_canvas(&uniforms));
        uniforms = LayerUniforms::identity();
        uniforms.geo0[0] = 0.5;
        uniforms.geo0[1] = 0.5;
        assert!(!uniforms_may_cover_canvas(&uniforms));
    }

    #[test]
    fn highest_opaque_cover_is_the_first_layer_kept() {
        let opaque = DecodedFrame { width: 16, height: 9, pts_seconds: 0.0,
            rgba: Arc::new(Vec::new()), opaque: true };
        let decoded = vec![opaque.clone(), opaque.clone()];
        let uniforms = vec![LayerUniforms::identity(), LayerUniforms::identity()];
        assert_eq!(first_visible_layer(&decoded, &[0, 1], &uniforms, 1600, 900), 1);
    }

    #[test]
    fn transition_preroll_advances_source_without_a_frozen_incoming_frame() {
        assert!((transition_preroll_source_time(0.0, 0.8, 0.0) - 0.0).abs() < 1e-9);
        assert!((transition_preroll_source_time(0.0, 0.8, 0.4) - 0.4).abs() < 1e-9);
        assert!((transition_preroll_source_time(0.0, 0.8, 0.8) - 0.8).abs() < 1e-9);
        assert!((transition_postroll_source_offset(0.0, 0.8) - 0.8).abs() < 1e-9);
        assert!((transition_postroll_source_offset(0.0, 0.8) + 0.4 - 1.2).abs() < 1e-9);
    }

    #[test]
    fn transition_preroll_consumes_available_source_handle_without_cut_jump() {
        assert!((transition_preroll_source_time(1.5, 0.8, 0.0) - 0.7).abs() < 1e-9);
        assert!((transition_preroll_source_time(1.5, 0.8, 0.8) - 1.5).abs() < 1e-9);
        assert!((transition_postroll_source_offset(1.5, 0.8) - 1.5).abs() < 1e-9);
    }

    #[test]
    fn subtitle_compositing_is_above_every_video_lane() {
        let mut video = test_clip("v6-video");
        video.track = TrackId::V6;
        let mut subtitle = test_clip("caption");
        subtitle.track = TrackId::V6;
        subtitle.extra.insert("props".into(), json!({"text": {"isSubtitle": true}}));
        let mut ordered = vec![&subtitle, &video];
        ordered.sort_by(composite_clip_order);
        assert_eq!(ordered[0].id, "v6-video");
        assert_eq!(ordered[1].id, "caption");
    }

    #[test]
    fn relative_property_paths_remain_supported() {
        let mut clip = test_clip("relative-path-test");
        set_clip_property(&mut clip, "audio.fadeInDuration", json!(1.25)).unwrap();
        assert_eq!(
            clip.extra["props"]["audio"]["fadeInDuration"].as_f64(),
            Some(1.25)
        );
    }

    #[test]
    fn parses_srt_cues_and_applies_timeline_offset() {
        let srt = "1\n00:00:00,500 --> 00:00:01,750\nHello\nworld\n\n2\n00:00:02,000 --> 00:00:03,000\nSecond cue\n";
        let cues = parse_srt_cues(srt, 5.0, 12.0);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0]["start"].as_f64(), Some(12.5));
        assert_eq!(cues[0]["end"].as_f64(), Some(13.75));
        assert_eq!(cues[0]["text"].as_str(), Some("Hello\nworld"));
    }

    #[test]
    fn srt_parser_accepts_whitespace_only_blank_lines_and_optional_cue_ids() {
        let srt = "speaker-a\n00:00:00,250 --> 00:00:01,500\nFirst line\nsecond line\n   \n00:00:01,600 --> 00:00:02,000\nNext\n";
        let cues = parse_srt_cues(srt, 3.0, 10.0);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0]["start"].as_f64(), Some(10.25));
        assert_eq!(cues[0]["text"].as_str(), Some("First line\nsecond line"));
        assert_eq!(cues[1]["text"].as_str(), Some("Next"));
    }

    #[test]
    fn srt_cues_outside_trimmed_duration_are_clamped() {
        let srt = "1\n00:00:04,000 --> 00:00:08,000\nTrimmed\n";
        let cues = parse_srt_cues(srt, 5.0, 3.0);
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0]["start"].as_f64(), Some(7.0));
        assert_eq!(cues[0]["end"].as_f64(), Some(8.0));
    }

}
