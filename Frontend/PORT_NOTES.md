# Stella -> Candela port

Preview and export now render through one wgpu compositor ported from Stella.

| Candela file | From Stella |
|---|---|
| `src/gpu/preview.wgsl` | `renderer/preview.wgsl` (unchanged) |
| `src/gpu/params.rs` | `renderer/params.rs` (keyframe easing is now looked up per property) |
| `src/gpu/renderer.rs` | `renderer/wgpu_renderer.rs`, readback path only (no WGL interop, no patched wgpu-hal) |
| `src/compose.rs` | layer stacking, transition overlap and source timing from `backend-ffi/src/lib.rs` |

Already identical in both projects: `timeline-core`, `decoder.rs`.

What changed in the app
- Preview: `media::pump` sends a timeline snapshot to the worker, which composites on the GPU and returns RGBA. The CPU grade loop is gone.
- Export: every frame is rendered by the same compositor and piped to ffmpeg as raw RGBA. ffmpeg only encodes and mixes audio. Gaps now render black instead of being skipped.
- Inspector values (position, scale, rotation, opacity, exposure, contrast, brightness, highlights, black point, shadows, temperature, saturation, vibrance) and keyframes are stored per clip and mapped to Stella's property schema.
- Keyframe easing presets map to cubic-bezier curves; Hold becomes a step.
- Transitions: select a clip, press `T` to cycle its outgoing transition (crossfade, wipe, iris, slide, dip, zoom, spin, blur, checker, push, flash), `Shift+T` to remove. The next clip must start where this one ends.

Not ported (yet): WGL zero-copy presentation, speed ramps, adjustment layers, masks, text, effects UI. The shader already supports effects, masks and blend modes; only the inspector wiring is missing.
