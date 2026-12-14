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

## Stella engine in the Candela frontend (second pass, untested build)
- `src/gpu/renderer.rs` is Stella's full compositor incl. the WGL shared-texture path; `src/shared_preview.rs` presents it zero-copy through eframe's GL context (readback fallback). Needs the patched wgpu-hal: CI runs `Backend/scripts/prepare-wgpu-gl-share.ps1`, which writes the root `.cargo/config.toml`.
- Preview: 240/480/720/1080p and 24/30/60 fps dropdowns.
- Colour wheels, Tint, HSL (9 bands) and the 8 effect tiles now write Stella's `props.colors.*` / `props.effects.*`. Not connected (no shader support): Curves, Levels, LUT, wheel luma, Sound, Text. "Glitch" = scanlines + sine waves.
- Timeline: V1-V6 / A1-A6 lanes, Stella snapping (N toggles), and move/trim/split/delete go through timeline-core (`move_clip`, `trim_clip`, `split_clip`, `delete_clip`). Clips use `sourceOffset` like Stella.
- Not ported: speed ramps, transcription, export panel, perf overlay, magnet UI.
