# Stella engine in the Candela frontend

Candela's egui interface on Stella's engine. Preview and export draw through one wgpu compositor, so what you see is what you export.

## Layout
| File | Job |
|---|---|
| `src/gpu/preview.wgsl`, `params.rs`, `renderer.rs` | Stella's compositor: shader, property-to-uniform mapping, wgpu renderer (zero-copy WGL path on Windows, readback elsewhere) |
| `src/compose.rs` | layer stacking, transitions, source timing, title layers |
| `src/inspect.rs` | **single source of truth** for every control: range, default, unit, the property it writes, and the tests that prove each one reaches the shader |
| `src/panels.rs`, `fxtab.rs`, `soundtab.rs`, `texttab.rs` | the inspector (Transform, Light/Color, wheels, HSL, curves, levels, Effects, Sound, Text) |
| `src/audio.rs` | Sound controls as one ffmpeg filter chain, shared by the live preview mix (cpal) and the export |
| `src/text.rs` | title rasteriser (fonts, wrap, outline, shadow, plate) |
| `src/auto.rs` | the Auto buttons: histogram / grey-world analysis of the frame under the playhead |
| `src/edit.rs`, `media.rs`, `main.rs` | timeline editing, library and worker jobs, the window |

## Behaviour worth knowing
- Every value box takes typed numbers (Enter confirms, Esc cancels), drags to scrub (Shift = fine), and a double-click on the label resets it. Pan also accepts `L 30`, `R 30`, `centre`.
- Effects: the 16 effects of Stella's catalogue. Click a tile to apply or remove it; applied effects appear as cards (bypass, collapse, remove, mode chips, every parameter). Tile pictures are rendered by the real shader.
- Lanes: eye hides a video lane (it is also left out of the export), speaker mutes an audio lane (also left out of the mix), lock blocks edits on a lane.
- Export renders 1080p at the preview fps setting (24/30/60) through the same compositor and pipes it to ffmpeg together with the mixed sound.
- Files can be given on the command line, dropped on the window, or imported with Ctrl+I.

## Tests (`cargo test`)
- `inspect`: every control reaches the uniforms or the title renderer; keys are unique; untouched look is neutral.
- `render_tests`: the real shader on a software GPU. Light, colour, HSL, wheels, levels, curves, transform, crop, distort, opacity, all 16 effects (and each of their parameters) and every transition are checked to change the picture in the direction their names say. Set `RENDER_OUT=<dir>` to dump the pictures.
- `audio`: volume, pan, fades, EQ, enhance and clip start measured on ffmpeg output.
- `edit`: a real export is decoded again and compared with the preview frame.
Tests that need ffmpeg or a GPU adapter skip themselves where there is none.

## Not verified here
- The Windows-only zero-copy WGL presentation (`shared_preview.rs`, `set_host_gl_context`) could not be compiled or run on the Linux build machine; it still needs the patched wgpu-hal from `Backend/scripts/prepare-wgpu-gl-share.ps1` as before.
- Sound output through a real audio device (the build machine has none). The mix itself is measured in tests.
- Not ported: speed ramps, adjustment layers, masks, LUTs, transcription UI.
