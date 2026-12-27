# Zero-Dependency Software 3D & Scientific Rendering Architecture in Safe Rust

> **Epistemic Status & Scope**
>
> This monograph provides a doctoral-level systems, algorithmic, numerical, and color-science treatment of **pure-Rust, zero-dependency, `#![forbid(unsafe_code)]` CPU rendering** for scientific radio-frequency (RF) metrology in SeeFi / RoomWave.
>
> - **Codebase Grounding:** Every algorithm, data structure, coordinate frame, and constant analyzed below corresponds directly to the shipped pure-Rust Edition 2024 crates [seefi-core](../../crates/seefi-core/src/lib.rs) (`0` external crates: [render.rs](../../crates/seefi-core/src/render.rs), [render3d.rs](../../crates/seefi-core/src/render3d.rs), [font.rs](../../crates/seefi-core/src/font.rs), [palette.rs](../../crates/seefi-core/src/palette.rs), [fresnel.rs](../../crates/seefi-core/src/fresnel.rs), [scene_terrain.rs](../../crates/seefi-core/src/scene_terrain.rs), [scene_rti.rs](../../crates/seefi-core/src/scene_rti.rs), [scene_localize.rs](../../crates/seefi-core/src/scene_localize.rs), [scene_fresnel.rs](../../crates/seefi-core/src/scene_fresnel.rs), [scene_holography.rs](../../crates/seefi-core/src/scene_holography.rs)) and [seefi-ui](../../crates/seefi-ui/src/main.rs) (`winit 0.30` + `softbuffer 0.4`). Note: Patterns A–D below (structured heightfield vertex caching, Gaussian LUT splatting, Reverse-Z `1/z` perspective depth, band-limited Fresnel fringes, and deferred-modulo Adler-32) were subsequently implemented across Waves 13–17.
> - **Analytical Bounds vs. Verified Measurements:** Memory-bandwidth Roofline limits, flop counts, cache-footprint derivations, aliasing spectra, and speedup projections are **first-principles analytical bounds**. Where empirical frame times or compressed PNG byte counts are cited, they are explicitly marked as verified measurements reproduced from [visual-verification.md](../visual-verification.md) and [spatial-3d-verification.md](../spatial-3d-verification.md).
> - **Architectural Continuity:** This monograph extends the perceptual color science of [Monograph 05](05-perceptual-visualization-and-rust-instrument.md), the instrument aesthetics of [Monograph 08](08-art-in-technology-and-instrument-design.md), and the minimal-dependency stack architecture of [Monograph 10](10-language-stack-and-minimal-dependency-architecture.md) into full 2D/3D scientific software rasterization, volumetric RF compositing, analytical SDF typography, spatial wavefield anti-aliasing, and lossless image coding.

---

## Executive Summary

Mainstream interactive visualization stacks assume that real-time 2D/3D rendering requires a GPU driver stack (Vulkan, Metal, Direct3D 12, OpenGL), a shader compiler pipeline (`SPIR-V`/`WGSL`/`naga`), a system font rasterizer (`FreeType`/`DirectWrite`/`CoreText`), and an external image-coding suite—dragging `250–500+` transitive crates and opaque vendor driver state into the measurement path. For a scientific RF metrology instrument whose primary contract is **epistemic honesty and bit-exact reproducibility**, that conventional stack is an architectural liability rather than an optimization.

This monograph proves from first principles why SeeFi's **`#![forbid(unsafe_code)]`, zero-dependency CPU rasterizer** dominates GPU-shader pipelines for scientific RF instrumentation across five theoretical and systems pillars:

1. **Deterministic Metrology & Roofline Headroom (Section 1):** Software rasterization guarantees bit-exact headless/desktop parity (`SHA-256` equality between CI PNG goldens and live `softbuffer` frames) while requiring only `8.67 MB/frame` (`0.52 GB/s` at `60 Hz`) for `1440 × 860` RGB24→XRGB32 blitting and `14.52 MB/frame` (`0.87 GB/s` at `60 Hz`) at `1920 × 1080`—less than `2%` of modern single-channel DRAM bandwidth.
2. **Exact Safe-Rust 3D Rasterization (Section 2):** Formal analysis of SeeFi's right-handed Z-up `OrbitCamera`, Pineda (1988) incremental half-space barycentric stepping (`2` additions per pixel), exact midpoint depth error $\Delta z_{\max} = \frac{(z_b - z_a)^2}{2(z_a + z_b)}$ (revealing a `0.973 m` linear-depth warp on unsubdivided `6 × 5 m` floor slabs and proving that reciprocal $1/z$ depth eliminates it at zero inner-loop cost), slope-scaled wireframe Z-bias bounds, and structured heightfield vertex-projection caching ($5.90\times$ projection elimination on `176 × 96` terrains).
3. **Shader-Free Volumetric RF Compositing (Section 3):** Derivation of the emission–absorption radiative transfer equation (Max, 1995), proof of exact commutativity in the optically thin limit, Westover (1990) 3D Gaussian Radon splatting with `OnceLock<[f32; 256]>` L1-resident LUTs, per-row circle-span clipping (`21.46%` exact pixel rejection), and a rigorous color-science proof showing why Oklab luminance monotonicity (`seefi-radio-light` / `seefi-mono`)—especially when paired with scalar-field accumulation before LUT resolve—prevents false iso-contours and channel-clip hue drift across overlapping RF attenuation clouds.
4. **Analytical SDF Typography & Vector Metrology Primitives (Section 4):** Squared-Euclidean capsule union proofs for Swiss/DIN strokes (`font.rs`), exact bounding-box `.sqrt()` rejection bounds (`75%–80%+` of pixels skip square-root evaluation), Quílez rounded-box SDF dual fill/hairline evaluation with interior fast-path skipping, and zero-dependency tabular numeral stability.
5. **Electromagnetic Spatial Anti-Aliasing & Lossless Scientific PNG Encoding (Section 5):** A Nyquist–Shannon spatial sampling proof for `2.437 GHz` ($\lambda/2 = 6.15\text{ cm}$) Fresnel floor interference grids showing how point sampling on an `88 × 74` grid creates `63–69 cm` backward-propagating moiré beats, transfer-function analysis of $2\times 1$, $2\times 2$, and exact closed-form Gaussian gradient-norm prefiltering (`-42.7 dB` moiré suppression at `1×` vertex cost), and an information-theoretic analysis of SeeFi's pure-Rust RFC 2083 adaptive `Sub`/`Up` + RFC 1951 fixed-Huffman LZ77 PNG encoder on stochastic RF waterfalls.

Section 6 synthesizes these analyses into a concrete, prioritized **`#![forbid(unsafe_code)]` optimization roadmap** for `seefi-core` and `seefi-ui` capable of accelerating 3D frame rates by `3×–6×` and cutting PNG encoding latency by `4×` without adding a single external dependency.

---

## 1. Why Zero-Dependency Safe-Rust CPU Rendering Wins for Scientific Metrology

### 1.1 The Metrology Determinism Problem on Modern GPUs

In consumer entertainment graphics, slight pixel differences between an NVIDIA Turing GPU on Windows, an AMD RDNA3 GPU on Linux Mesa/RADV, and an Apple M-series GPU on macOS Metal are invisible and acceptable. In a **scientific RF instrument** with automated CI visual regression gates ([visual-verification.md](../visual-verification.md), [spatial-3d-verification.md](../spatial-3d-verification.md)), non-determinism destroys the evidentiary chain linking raw spectrum/CSI data to published visual artifacts.

Hardware GPU pipelines violate bit-exact cross-OS determinism across at least six independent layers:

| Divergence Layer | Mechanism in GPU Pipelines (`wgpu` / Vulkan / Metal / D3D12) | Impact on Scientific Verification | Pure-Rust Safe CPU Behavior (`seefi-core`) |
|---|---|---|---|
| **1. Shader Contraction & Fast-Math** | Vendor shader compilers (DXC, Metal AIR, ACO, NVVM) fuse `a * b + c` into hardware FMA (`fmaf`) or reorder reciprocal approximations (`rcp`, `rsqrt`) differently across architectures and driver versions. | `1–4` LSB color shifts on interpolated gradients, lighting, and volumetric blends; breaks `SHA-256` golden equality. | Rust strictly prohibits implicit FP reassociation and implicit FMA contraction unless `.mul_add()` is explicitly called (RFC / LLVM `contract` off by default). |
| **2. Subpixel Rasterization Precision** | Vulkan/D3D12 require only `4–8` bits of subpixel vertex snap (`subPixelPrecisionBits`), with vendor-specific rounding on edge tie-breakers and line diamond-exit rules. | `1 px` shifts on `1 px` narrowband CW carrier tracks, crosshair reticles, and hatched gap borders. | Exact deterministic `f32` edge arithmetic in [render3d.rs](../../crates/seefi-core/src/render3d.rs) and [render.rs](../../crates/seefi-core/src/render.rs). |
| **3. Texture Filtering & MIP Hardware** | Fixed-point `u8`/`u16` bilinear interpolators vary in rounding bias across GPU generations; `sRGB` LUT sampling uses hardware-approximated transfer curves. | Subtle systematic photometric bias on weak `+3 dB` tracks near the visual JND floor. | Exact `f64` IEC 61966-2-1 + Ottosson Oklab LUT precomputation ([palette.rs](../../crates/seefi-core/src/palette.rs)). |
| **4. Anti-Aliasing Sample Patterns** | MSAA sample locations (`2x`/`4x`/`8x`), alpha-to-coverage dither matrices, and driver-forced FXAA/TAA differ across vendors and OS compositors. | Non-reproducible edge halos and blurred `1 px` graticules. | Analytical per-pixel SDF coverage ramps evaluated identically on every host. |
| **5. Headless CI & Virtual GPU Absence** | Standard CI runners (`ubuntu-latest`, `macos-latest`, `windows-latest`) lack physical GPUs; forcing `llvmpipe`/`SwiftShader`/`WARP` software Vulkan introduces *different* rasterizers between CI and user desktops. | CI validates a fallback driver rather than the production renderer. | **Exact same `seefi-core` functions** run in headless `cargo test`, `seefi verify`, and live `seefi-ui` desktop windows. |
| **6. Supply-Chain & Compilation Blast Radius** | `wgpu` + `naga` + `egui`/`iced` + `cosmic-text` + `png`/`flate2` routinely expand to `250–500+` transitive crates, `unsafe` FFI into OS graphics drivers, proc-macro build hosts, and `45–90 s` clean builds ([Monograph 10](10-language-stack-and-minimal-dependency-architecture.md)). | High audit cost, driver crash / TDR risk, frequent breaking API churn. | `seefi-core` and `seefi-cli` have **`0` external crates**; `seefi-ui` adds only `2` direct crates (`winit`, `softbuffer`) with workspace-wide `#![forbid(unsafe_code)]`. |

### 1.2 IEEE 754-2019 Precision & The Transcendental Determinism Boundary

A rigorous systems architect must distinguish between **true bit-exact determinism** and **almost-exact determinism** in pure Rust:

1. **Unconditionally Bit-Exact Operations (IEEE 754-2019 Correctly Rounded):**
   Basic binary32 (`f32`) and binary64 (`f64`) operations `+`, `-`, `*`, `/`, and `.sqrt()`, along with all integer operations, bit shifts, slice lookups, and `.clamp()` / `.min()` / `.max()` on finite inputs, are **guaranteed correctly rounded to 0.5 ULP** by IEEE 754-2019 across x86-64 (SSE2/AVX), AArch64 (NEON), and RISC-V. Every inner-loop pixel operation in SeeFi's triangle rasterizer (`raster_tri_z`), volumetric splat loop (`draw_volumetric_splat`), SDF capsule inner loop (`dist_sq_point_to_segment` + `.sqrt()`), 2D waterfall mapper, and PNG encoder uses *only* these unconditionally bit-exact primitives.

2. **The Subtle `libm` Transcendental Boundary:**
   IEEE 754-2019 recommends—but does not mandate—correct rounding for transcendental functions (`sin`, `cos`, `tan`, `exp`, `powf`, `hypot`). Rust's `f32::sin`, `f32::cos`, `f32::exp`, `f64::powf`, and `f32::hypot` delegate to the platform C math library (`glibc libm` on Linux, `libSystem` on macOS, `ucrtbase` on Windows). Between these libraries, `sin`/`cos`/`powf` can differ by `0.5–1.0 ULP` (Muller et al., 2018).
   - **Where SeeFi touches transcendentals:**
     - `OrbitCamera::basis` (`sin`, `cos`, `tan` — once per frame).
     - `PaletteLut::build` (`powf(1.0 / 2.4)` — once per process via `OnceLock`, quantized to `u8`).
     - `gaussian_splat_lut` (`exp` — once per process via `OnceLock`, 256 entries).
     - `fresnel.rs` (`cos`), `scene_fresnel.rs` / `scene_rti.rs` / `scene_localize.rs` (`sin`, `cos`, `powf`), and `render.rs` (`hypot` in `fill_rounded_rect_aa`, `draw_circle_ring_aa`, `fill_circle_aa`).
   - **Why cross-OS drift is already rare in SeeFi—and how to close the final 1-ULP gap:**
     Because LUTs (`PaletteLut`, `gaussian_splat_lut`) quantize outputs into `u8` or narrow `f32` table slots, a `1 ULP` ($\sim 1.2 \times 10^{-7}$) difference in `f32` only flips a pixel if an intermediate float falls within $10^{-7}$ of a `.5` rounding boundary. Nevertheless, **for mathematically airtight cross-OS `SHA-256` CI golden guarantees**:
     - Replace `dx.hypot(dy)` in `render.rs` (`fill_rounded_rect_aa`, `draw_circle_ring_aa`, `fill_circle_aa`) and `render3d.rs` (`draw_sphere_3d`) with `(dx * dx + dy * dy).sqrt()`. Pixel coordinates satisfy $|\Delta x|, |\Delta y| < 10^4$, so $\Delta x^2 + \Delta y^2 < 2 \times 10^8 \ll \text{f32::MAX} \approx 3.4 \times 10^{38}$: IEEE-754 overflow protection in `hypot` is unnecessary, `(dx * dx + dy * dy).sqrt()` is **both 4×–8× faster AND strictly IEEE 754 bit-exact across all OSes**!
     - If strict cross-OS golden hashes are ever required on animated 3D trigonometric scenes across Linux/macOS/Windows, a `40`-line pure-Rust minimax (Remez) polynomial for `sin`/`cos`/`exp` (Cody & Waite, 1980; Muller, 2016) achieves `< 0.6 ULP` accuracy with **100% OS-independent bit identity** and zero external crates.

### 1.3 Memory-Bandwidth Roofline Model for `1440×860` & `1920×1080` Blitting

To evaluate whether CPU software rendering is fundamentally compute-bound, memory-bandwidth-bound, or allocator-bound, we apply the **Roofline performance model** (Williams, Waterman, & Patterson, 2009). For any rendering kernel performing $W$ floating-point or pixel operations while transferring $Q$ bytes across a memory hierarchy level of sustainable bandwidth $B$ (GB/s) with peak core throughput $P_{\text{peak}}$ (GFLOP/s), the operational intensity is $I = W / Q$ (FLOP/byte) and attainable performance is bounded by:

$$P_{\text{att}}(I) = \min\bigl(P_{\text{peak}},\; B \cdot I\bigr), \qquad I^* = \frac{P_{\text{peak}}}{B}$$

where $I^*$ is the **ridge point** separating memory-bound kernels ($I < I^*$) from compute-bound kernels ($I > I^*$).

#### Exact Framebuffer Working-Set & Blit Traffic Accounting

SeeFi currently stores its software framebuffer as tightly packed row-major RGB24 (`FrameBuffer::rgb: Vec<u8>`, `3 B/px`), allocates a linear `f32` depth buffer in 3D modes (`Canvas3D::zbuf: Vec<f32>`, `4 B/px`), and swizzles RGB24 into `softbuffer`'s native `0x00RRGGBB` XRGB32 scanout buffer (`4 B/px`) via `FrameBuffer::write_xrgb_u32` ([render.rs](../../crates/seefi-core/src/render.rs#L483-L492)):

| Viewport Profile | Pixels ($W \times H$) | RGB24 (`3 B/px`) | Z-Buffer (`4 B/px`) | XRGB32 (`4 B/px`) | 3D + Blit Working Set | Blit Traffic (Streaming) | Blit Traffic (Write-Allocate RFO) | Blit BW @ `60 Hz` (Stream / RFO) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Compact `800 × 600` | `480,000` | `1.373 MiB` | `1.831 MiB` | `1.831 MiB` | **`5.035 MiB`** | `3.360 MB` | `5.280 MB` | `0.202 / 0.317 GB/s` |
| 3D Bench `1280 × 760` | `972,800` | `2.783 MiB` | `3.711 MiB` | `3.711 MiB` | **`10.205 MiB`** | `6.810 MB` | `10.701 MB` | `0.409 / 0.642 GB/s` |
| Hero `1440 × 860` | `1,238,400` | `3.543 MiB` | `4.724 MiB` | `4.724 MiB` | **`12.991 MiB`** | `8.669 MB` | `13.622 MB` | `0.520 / 0.817 GB/s` |
| Full HD `1920 × 1080` | `2,073,600` | `5.933 MiB` | `7.910 MiB` | `7.910 MiB` | **`21.753 MiB`** | `14.515 MB` | `22.810 MB` | `0.871 / 1.369 GB/s` |
| 4K HiDPI `3840 × 2160` | `8,294,400` | `23.730 MiB` | `31.641 MiB` | `31.641 MiB` | **`87.012 MiB`** | `58.061 MB` | `91.238 MB` | `3.484 / 5.474 GB/s` |

*Notes:* Sizes in binary mebibytes (`1 MiB = 1,048,576 B`); bandwidths in decimal `MB/s` and `GB/s` ($1\text{ GB} = 10^9\text{ B}$). On x86-64 without non-temporal streaming stores (`MOVNTDQ`), writing to a cold destination cache line triggers a **Read-For-Ownership (RFO)** fetch before the write-back, adding one extra `4 B/px` read to `softbuffer`'s XRGB32 target (`3 + 4 + 4 = 11 B/px` vs. `7 B/px` streaming).

#### Cache Hierarchy & Roofline Interpretation

Consider a representative modern single CPU core (e.g., Zen 4 / Raptor Lake / Apple M-series @ `4.0 GHz`):
- **L1D cache (`32–48 KiB`, `> 250 GB/s`):** Permanently holds `PaletteLut` (`768 B`), `gaussian_splat_lut` (`1,024 B`), current scanline caches (`cached_row_bytes` = `3.9 KiB` at `1440 px` width), and active triangle/splat loop constants.
- **L2 cache (`512 KiB–2 MiB`, `~100–200 GB/s`):** Holds the LZ77 `32,768`-entry hash table (`128 KiB`), active horizontal tile bands of the framebuffer, and terrain vertex projection arrays (`grid_pos` + `grid_proj` + `grid_col` for `176 × 96` = `16,896 × (12 + 16 + 3) ≈ 524 KiB`).
- **L3 / LLC (`16–32 MiB`, `~120–250 GB/s`):** Entire `1440 × 860` 3D working set (`12.99 MiB`) and 2D Full HD working set (`13.84 MiB`, no Z-buffer) fit **completely inside LLC**, avoiding DRAM round-trips during rasterization! Only `4K UHD` (`87.0 MiB`) spills decisively into DRAM (`B_DRAM ≈ 25–45 GB/s` single-core).
- **Ridge points:** For scalar FP32 (`P_scalar ≈ 16 GFLOP/s` dual-FMA) vs. `B_DRAM ≈ 30 GB/s`, $I^*_{\text{scalar}} \approx 0.53\text{ FLOP/B}$; for 256-bit AVX2 FP32 (`P_AVX2 ≈ 128 GFLOP/s`), $I^*_{\text{AVX2}} \approx 4.27\text{ FLOP/B}$.

Now inspect the Roofline position of SeeFi's actual kernels and compare against the verified `seefi-ui --bench` latency measurements from [visual-verification.md](../visual-verification.md) and [spatial-3d-verification.md](../spatial-3d-verification.md):

| Kernel / Scene | Measured `p50` / `p99` (Win x64, `--release`) | Theoretical Memory Floor (`30 GB/s` DRAM) | Primary Bottleneck Today |
|---|---:|---:|---|
| 2D Spectrum `1440 × 860` | `6.36 ms` / `9.21 ms` | `0.45 ms` (blit) + `0.38 ms` (waterfall) | Per-frame heap `Vec` allocation/page-faults + SDF `draw_line_aa` / `draw_text_aa` (`sqrt`/`hypot` + `f32` alpha blend) |
| 2D Spectrum `1920 × 1080` | `8.23 ms` / `11.17 ms` | `0.76 ms` (blit) + `0.64 ms` (waterfall) | Same as above; comfortably under `16.67 ms` (`60 Hz`) with `1.5×` margin |
| 3D Terrain `1280 × 760` | `42.6 ms` / `47.5 ms` | `0.95 ms` (init + blit) | `33,250` triangles + `4,200` `draw_line_3d` ridge segments + `1,000+` volumetric crest splats + per-frame `6.5 MiB` allocation |
| 3D RTI `1280 × 760` | `36.9 ms` / `40.0 ms` | `0.95 ms` (init + blit) | `5`-layer volumetric splatting (`~1,200–2,500` overlapping splats) + uncached floor quads + Cholesky solve |
| 3D Emitters `1280 × 760` | `17.6 ms` / `20.3 ms` | `0.95 ms` (init + blit) | Ellipsoid wireframe `draw_line_3d` (`3 × 3 × 36 = 324` segments) + MUSIC polar rose SDF lines + allocs |
| 3D Fresnel `1280 × 760` | `18.8 ms` / `22.0 ms` | `0.95 ms` (init + blit) | `88 × 74` translucent floor quads (`13,024` alpha-blended triangles) + ellipsoid wireframes + allocs |

#### Three Immediate Memory-Layout Insights Revealed by the Roofline Audit

1. **Hidden OS Page-Fault Tax on Per-Frame Buffer Allocation:**
   Both `render_instrument` ([render.rs](../../crates/seefi-core/src/render.rs#L572)) and `Canvas3D::new` ([render3d.rs](../../crates/seefi-core/src/render3d.rs#L260-L302)) allocate fresh multi-megabyte `Vec<u8>` and `Vec<f32>` buffers on *every* frame and drop them after blitting. Because `3.7–8.3 MiB` exceeds the `mmap` / `VirtualAlloc` threshold (`128–512 KiB`) on Linux and Windows allocators, each frame unmaps and remaps `~2,100–3,500` `4 KiB` virtual pages—forcing kernel page-table shootdowns and soft zero-fill page faults costing an analytical `1.5–4.0 ms/frame`. Reusing a persistent `FrameBuffer` and `zbuf` slice inside `InstrumentApp` eliminates 100% of steady-state page faults and `FrameBuffer::new`'s redundant `3.7 MiB` pre-fill of pixels immediately overwritten by the 3D vignette (`render3d.rs:286-299`).

2. **Packed RGB24 (`3 B/px`) vs. Aligned XRGB32 (`4 B/px`) Internal Layout:**
   Tightly packed RGB24 saves `25%` memory footprint (`3.54 MiB` vs. `4.72 MiB` at `1440 × 860`) and matches raw PNG scanlines, **but pays three severe CPU penalties**:
   - **Non-power-of-two addressing:** Every pixel access computes `idx = (y * w + x) * 3` (shift-add) and executes **three separate `u8` byte loads and three `u8` byte stores** (`rgb[o]`, `rgb[o+1]`, `rgb[o+2]`), triggering `3×` bounds checks (unless LLVM proves slice length) and preventing single-instruction `32`-bit stores.
   - **Broken SIMD alignment:** `3` bytes never divides `16`-byte (SSE/NEON) or `32`-byte (AVX2) vector registers cleanly; vectorizing `4` or `8` adjacent pixels requires expensive cross-lane shuffles (`PSHUFB` / `VPERMB`) or unaligned strided gathers.
   - **Mandatory full-frame swizzle pass:** `write_xrgb_u32` ([render.rs](../../crates/seefi-core/src/render.rs#L483-L492)) must read the entire `3.7–6.2 MiB` RGB24 buffer and write `4.95–8.29 MiB` XRGB32 every frame.
   Switching the internal rendering target to `Vec<u32>` (`0x00RRGGBB`, matching `softbuffer` directly) turns `set_px` into a single aligned `u32` store, turns desktop blitting into a zero-transform `dst.copy_from_slice(&fb.xrgb)` (halving swizzle instructions and enabling `REP MOVSB` / AVX2 `VMOVDQA`), and defers 4→3 byte packing exclusively to infrequent PNG exports!

3. **2D Waterfall Row-Memcpy Cache (Already Proven in `render.rs`):**
   Lines `1166–1223` of [render.rs](../../crates/seefi-core/src/render.rs#L1166-L1223) already exploit temporal coherence via `cached_sweep_ptr`: whenever multiple consecutive waterfall pixel rows map to the same `SweepRow`, the inner bin-reduction + Oklab LUT mapping runs **once** into `cached_row_bytes` (`~3.9 KiB`, L1-resident) and subsequent rows execute a raw `dst_slice.copy_from_slice(&cached_row_bytes)` (`memcpy`), reducing 2D waterfall compute by a factor of $H_{\text{wf}} / N_{\text{sweeps}}$ (`~2×–5×`).

---

## 2. Exact 3D Software Rasterization in Safe Rust

### 2.1 Right-Handed Z-Up Orbit Camera Basis & Perspective Projection

SeeFi uses a **right-handed Z-up physical world coordinate system** (`X` = width / frequency, `Y` = depth / time, `Z` = elevation / RF power) matching RF propagation and architectural floorplan conventions ([render3d.rs](../../crates/seefi-core/src/render3d.rs#L20-L203)).

Given an `OrbitCamera` parameterized by look-at target $\mathbf{t} \in \mathbb{R}^3$, orbit radius $d > 0$, azimuth angle $\psi$ (`yaw_deg`, with $\psi = 0^\circ$ placing the eye on the $-Y$ side looking toward $+Y$), elevation angle $\phi \in [-85^\circ, +88^\circ]$ (`pitch_deg`), and vertical field-of-view $\theta_y \in [15^\circ, 90^\circ]$ (`fov_y_deg`), the camera eye position is:

$$\mathbf{e} = \mathbf{t} + d \begin{bmatrix} \cos\phi\,\sin\psi \\ -\cos\phi\,\cos\psi \\ \sin\phi \end{bmatrix}$$

With world vertical axis $\hat{\mathbf{z}} = (0, 0, 1)^\top$, the orthonormal camera frame $(\hat{\mathbf{r}}, \hat{\mathbf{u}}, \hat{\mathbf{f}}) \in SO(3)$ is constructed as:

$$\hat{\mathbf{f}} = \frac{\mathbf{t} - \mathbf{e}}{\|\mathbf{t} - \mathbf{e}\|_2}, \qquad \hat{\mathbf{r}} = \frac{\hat{\mathbf{f}} \times \hat{\mathbf{z}}}{\|\hat{\mathbf{f}} \times \hat{\mathbf{z}}\|_2}, \qquad \hat{\mathbf{u}} = \hat{\mathbf{r}} \times \hat{\mathbf{f}}$$

**Gimbal-Lock Safety Proof:** The cross product $\hat{\mathbf{f}} \times \hat{\mathbf{z}}$ degenerates if and only if $\hat{\mathbf{f}} \parallel \hat{\mathbf{z}}$, i.e., $|\phi| = 90^\circ$. Because `OrbitCamera::basis` clamps $\phi \in [-85^\circ, 88^\circ]$, we have $\|\hat{\mathbf{f}} \times \hat{\mathbf{z}}\|_2 = \cos\phi \ge \cos(88^\circ) = 0.0349 \gg 10^{-7}$, guaranteeing a strictly well-conditioned right-handed orthonormal basis ($\det[\hat{\mathbf{r}}, \hat{\mathbf{u}}, \hat{\mathbf{f}}] = +1$, zero roll drift) across the entire interactive orbit range.

Any world-space point $\mathbf{p} \in \mathbb{R}^3$ transforms into camera space $(x_c, y_c, z_c)$ via three dot products (`to_cam`, `9` multiplies + `9` adds):

$$\begin{bmatrix} x_c \\ y_c \\ z_c \end{bmatrix} = \begin{bmatrix} \hat{\mathbf{r}}^\top \\ \hat{\mathbf{u}}^\top \\ \hat{\mathbf{f}}^\top \end{bmatrix} (\mathbf{p} - \mathbf{e})$$

For a viewport rectangle $(v_x, v_y, W_{\text{vp}}, H_{\text{vp}})$ with center $(c_x, c_y) = (v_x + \tfrac{1}{2}W_{\text{vp}},\, v_y + \tfrac{1}{2}H_{\text{vp}})$ and pinhole focal length in pixels

$$f_{\text{px}} = \frac{H_{\text{vp}}}{2 \tan(\theta_y / 2)}$$

the perspective screen projection for points strictly in front of the near guard plane $z_c > z_{\text{near}} = 0.15\text{ m}$ (`render3d.rs:219`) is:

$$s_x = c_x + f_{\text{px}} \frac{x_c}{z_c}, \qquad s_y = c_y - f_{\text{px}} \frac{y_c}{z_c}, \qquad z = z_c$$

where the minus sign on $s_y$ maps camera $+y_c$ (up) to top-down framebuffer scanlines ($y = 0$ at top). For SeeFi's canonical `1440 × 860` 3D viewport ($H_{\text{vp}} = 860 - 38 - 28 = 794\text{ px}$, $\theta_y = 37^\circ$), $f_{\text{px}} = 397 / \tan(18.5^\circ) = 1186.5\text{ px}$.

#### Near-Plane Frustum Clipping vs. Orbit-Bounded Vertex Rejection

Currently, `CameraBasis::project` returns `None` when $z_c \le 0.15\text{ m}$, causing `draw_tri_lit` and `draw_line_3d` to reject primitives with any vertex behind the near plane.
- **Why this is geometrically sound for SeeFi's orbit camera:** Interactive zoom clamps `distance` to $[4.5, 19.0]\text{ m}$ ([seefi-ui/src/main.rs](../../crates/seefi-ui/src/main.rs#L250)), while every scene sits inside a bounding sphere of radius $R_{\text{scene}} \le \sqrt{3.6^2 + 2.7^2 + 1.4^2} = 4.71\text{ m}$ (room scenes: $R_{\text{room}} = \sqrt{3.0^2 + 2.5^2 + 1.4^2} = 4.15\text{ m} < 4.5 - 0.15 = 4.35\text{ m}$). Hence room vertices never cross $z_c \le 0.15\text{ m}$.
- **When Sutherland–Hodgman Near-Plane Clipping becomes mandatory:** If future close-up inspection allows $d < R_{\text{scene}} + z_{\text{near}}$, rejecting an entire wall quad or terrain triangle whenever one corner goes behind the camera causes entire walls to pop out of existence. Exact camera-space near-plane clipping (Sutherland & Hodgman, 1974; Blinn & Newell, 1978) classifies the three camera-space vertices by signed distance $h_i = z_{c,i} - z_{\text{near}}$:
  - **0 vertices clipped** ($h_0, h_1, h_2 > 0$): emit original triangle (99.9% fast path).
  - **1 vertex clipped** (say $h_0 \le 0 < h_1, h_2$): compute exact intersection parameter $t_{0k} = \frac{z_{\text{near}} - z_{c,0}}{z_{c,k} - z_{c,0}} \in [0, 1]$ for $k \in \{1, 2\}$, linearly interpolate camera-space positions and vertex colors $\mathbf{v}_{0k} = (1 - t_{0k})\mathbf{v}_0 + t_{0k}\mathbf{v}_k$ (which is exact in 3D camera space before perspective division!), and emit two triangles $(\mathbf{v}_{01}, \mathbf{v}_1, \mathbf{v}_2)$ and $(\mathbf{v}_{01}, \mathbf{v}_2, \mathbf{v}_{02})$.
  - **2 vertices clipped** ($h_0, h_1 \le 0 < h_2$): emit one triangle $(\mathbf{v}_{02}, \mathbf{v}_{12}, \mathbf{v}_2)$.
  - **3 vertices clipped:** cull immediately.
  Left/right/top/bottom frustum clipping is *not* required in camera space because Pineda bounding-box clamping (`min_x.max(vp_x)..=max_x.min(vp_x + vp_w - 1)`) already clips rasterization strictly to the viewport with zero geometric splitting!

### 2.2 Pineda (1988) Half-Space Edge Functions & Incremental Affine Stepping

Rather than classic scanline edge-table rasterization (which suffers from branch-heavy active-edge sorting and poor SIMD regularity), `Canvas3D::raster_tri_z` ([render3d.rs](../../crates/seefi-core/src/render3d.rs#L487-L602)) implements **Pineda's (1988) parallel half-space edge-function algorithm**.

For a projected screen-space triangle $(\mathbf{s}_0, \mathbf{s}_1, \mathbf{s}_2)$ with $\mathbf{s}_i = (x_i, y_i) \in \mathbb{R}^2$, define the signed 2D edge function (`edge_fn`, `render3d.rs:1240`):

$$E_{ab}(\mathbf{p}) = (p_x - a_x)(b_y - a_y) - (p_y - a_y)(b_x - a_x) = \det \begin{bmatrix} p_x - a_x & b_x - a_x \\ p_y - a_y & b_y - a_y \end{bmatrix}$$

The double signed area of the triangle is $A = E_{01}(\mathbf{s}_2)$. Subpixel degenerate triangles with $|A| < 0.05\text{ px}^2$ are culled immediately (preventing reciprocal blowup $1/A \to \infty$ while avoiding accidental culling of steep, thin terrain ridges). Notice that SeeFi does **not** perform backface culling on $A < 0$, because normalized barycentric coordinates

$$w_0(\mathbf{p}) = \frac{E_{12}(\mathbf{p})}{A}, \qquad w_1(\mathbf{p}) = \frac{E_{20}(\mathbf{p})}{A}, \qquad w_2(\mathbf{p}) = 1 - w_0(\mathbf{p}) - w_1(\mathbf{p})$$

are **orientation-invariant** (negating $A$ and all $E_{ij}$ simultaneously preserves the sign of every $w_i$), which allows two-sided scientific surfaces (translucent drywall walls, open spectral terrain sheets) to render identically from every azimuth without duplicating front/back geometry.

#### Exact Incremental Affine Derivatives

Because $w_0(x, y)$ and $w_1(x, y)$ are affine linear functions of screen position $(x, y)$, their partial derivatives are strictly constant across the entire triangle bounding box:

$$\frac{\partial w_0}{\partial x} = \frac{y_2 - y_1}{A}, \qquad \frac{\partial w_0}{\partial y} = \frac{x_1 - x_2}{A}$$

$$\frac{\partial w_1}{\partial x} = \frac{y_0 - y_2}{A}, \qquad \frac{\partial w_1}{\partial y} = \frac{x_2 - x_0}{A}$$

Evaluating $(w_0, w_1)$ once at the top-left pixel center $\mathbf{p}_{00} = (x_{\min} + 0.5,\; y_{\min} + 0.5)$ reduces the per-pixel inside/outside test from `6` multiplications + `8` additions down to just **two floating-point additions and one subtraction**:

$$w_0^{(j+1)} = w_0^{(j)} + \frac{\partial w_0}{\partial x}, \qquad w_1^{(j+1)} = w_1^{(j)} + \frac{\partial w_1}{\partial x}, \qquad w_2 = 1 - w_0 - w_1$$

With the per-pixel cost of the bounding-box sweep down to `3` FP ops, the inner loop has complexity $\mathcal{O}(A_{\text{bbox}})$ where $A_{\text{bbox}} = (x_{\max} - x_{\min} + 1)(y_{\max} - y_{\min} + 1)$.

#### Subtle Floating-Point & Tie-Breaking Audit: `w >= -1e-4` vs. Exact Top-Left Fill Rules

Inspecting `render3d.rs:546` and `render3d.rs:576` reveals a classic software-rasterizer trade-off:

```rust
if w0 >= -1e-4 && w1 >= -1e-4 && w2 >= -1e-4 { ... }
```

- **Why `-1e-4` was chosen:** Incremental `f32` accumulation across `W` pixels accumulates up to $\sim W \cdot \varepsilon_{\text{mach}}$ rounding drift; strict `w >= 0.0` can leave `1 px` pinhole cracks between adjacent triangles sharing an edge.
- **Hidden defect on translucent meshes (`alpha < 1`, `write_z = false`):** In `scene_fresnel.rs` (`88 × 74` translucent floor quads, `draw_quad_alpha_gouraud`), adjacent triangles sharing an edge *both* pass `w >= -1e-4` on shared edge pixels. Because `write_z = false`, the pixel is alpha-blended **twice** ($\alpha_{\text{eff}} = 1 - (1 - \alpha)^2 \approx 2\alpha - \alpha^2$), creating faint diagonal seams across every quad!
- **Exact Solution (Watertight Fixed-Point Top-Left Fill Rule, Pineda 1988 / Giesen 2011):**
  Snap projected vertex coordinates to `28.4` signed fixed-point integers ($X_i = \lfloor 16 s_{i,x} + 0.5 \rfloor \in \mathbb{Z}$, exact for viewports up to `±134,217,728 px`). Every edge function $E_{ab}(\mathbf{p})$ becomes an **exact `i64` integer** with **zero rounding drift** across arbitrary scanline lengths! Normalize winding so $A > 0$ (swapping $\mathbf{s}_1 \leftrightarrow \mathbf{s}_2$ when $A < 0$ for two-sided rendering), and apply the exact top-left fill bias:

  $$\text{bias}(a \to b) = \begin{cases} 0 & \text{if } (b_y > a_y) \;\lor\; (b_y = a_y \land b_x < a_x) \quad \text{(top or left edge)} \\ -1 & \text{otherwise} \quad \text{(bottom or right edge)} \end{cases}$$

  A pixel is covered if and only if $(E_{12} + \text{bias}_{12}) \ge 0 \;\land\; (E_{20} + \text{bias}_{20}) \ge 0 \;\land\; (E_{01} + \text{bias}_{01}) \ge 0$. **Theorem (Watertight Partitioning):** Every shared edge $(a, b)$ of two adjacent triangles is a top/left edge in *exactly one* triangle and a bottom/right edge in the other; therefore every pixel lying strictly on the shared edge is rasterized **exactly once**—simultaneously guaranteeing zero cracks on opaque meshes AND zero double-blending seams on translucent meshes!

### 2.3 Perspective-Correct ($1/z$) vs. Screen-Space Linear ($z$) Depth Interpolation

A central mathematical theorem of projective rasterization (Heckbert & Moreton, 1991; Blinn, 1992) states that **camera-space linear depth $z_c$ is NOT an affine function of screen coordinates $(s_x, s_y)$**; rather, **reciprocal depth $q = 1 / z_c$ IS strictly affine in $(s_x, s_y)$**.

#### Exact Proof via Projective Plane Equations

Any non-degenerate 3D triangle lies on a plane in camera space:

$$\alpha x_c + \beta y_c + \gamma z_c = \delta \qquad (\delta \neq 0 \text{ when the plane does not pass through the eye})$$

Divide both sides by $\delta z_c$ and substitute the pinhole projection relations $\frac{x_c}{z_c} = \frac{s_x - c_x}{f_{\text{px}}}$ and $\frac{y_c}{z_c} = -\frac{s_y - c_y}{f_{\text{px}}}$:

$$\frac{1}{z_c(s_x, s_y)} = \frac{\alpha}{\delta f_{\text{px}}}(s_x - c_x) - \frac{\beta}{\delta f_{\text{px}}}(s_y - c_y) + \frac{\gamma}{\delta}$$

Because the right-hand side is strictly affine in $(s_x, s_y)$, the screen-space barycentric interpolation of reciprocal depths is **mathematically exact** across triangles of arbitrary size:

$$\frac{1}{z_{\text{persp}}(\mathbf{p})} = w_0 \frac{1}{z_0} + w_1 \frac{1}{z_1} + w_2 \frac{1}{z_2}$$

and any linear surface attribute $a$ (color, height, field value) satisfies the rational perspective-correct law:

$$a_{\text{persp}}(\mathbf{p}) = \frac{w_0 (a_0 / z_0) + w_1 (a_1 / z_1) + w_2 (a_2 / z_2)}{w_0 (1 / z_0) + w_1 (1 / z_1) + w_2 (1 / z_2)}$$

#### Quantifying the Exact Linear-Depth Warp in Current `render3d.rs`

Currently, `raster_tri_z` ([render3d.rs](../../crates/seefi-core/src/render3d.rs#L547)) interpolates linear depth directly:

$$z_{\text{lin}}(\mathbf{p}) = z_0 + w_1 (z_1 - z_0) + w_2 (z_2 - z_0)$$

Along an edge spanning camera depths $[z_a, z_b]$ ($z_b > z_a > 0$), evaluate the error at the screen-space midpoint ($w_a = w_b = \tfrac{1}{2}$). Linear interpolation yields the arithmetic mean $z_{\text{lin}} = \frac{z_a + z_b}{2}$, whereas perspective-correct interpolation yields the harmonic mean $z_{\text{persp}} = \frac{2 z_a z_b}{z_a + z_b}$. By the AM–HM inequality, $z_{\text{lin}}$ systematically **overestimates** depth (pushing triangle interiors farther from the eye) by:

$$\Delta z_{\text{mid}} = z_{\text{lin}} - z_{\text{persp}} = \frac{z_a + z_b}{2} - \frac{2 z_a z_b}{z_a + z_b} = \frac{(z_b - z_a)^2}{2(z_a + z_b)} > 0$$

Evaluating this exact bound across SeeFi's actual scene primitives exposes a striking quantitative dichotomy:

| SeeFi Primitive | Typical Vertex Depth Span $[z_a, z_b]$ | Depth Ratio $z_b / z_a$ | Exact Midpoint Depth Error $\Delta z_{\text{mid}}$ | Visual / Metrology Consequence |
|---|---:|---:|---:|---|
| Terrain quad (`176 × 96`, flat noise floor) | `[11.37, 11.44] m` | `1.006` | **`0.11 mm`** | Completely imperceptible; linear depth is benign on fine meshes. |
| Terrain quad (`176 × 96`, steep `2.0 m` carrier cliff) | `[10.95, 11.86] m` | `1.083` | **`18.2 mm`** | Comparable to `z_bias = 0.025 m`; forces larger bias on ridge hairlines. |
| Fresnel floor quad (`88 × 74` grid) | `[10.45, 10.55] m` | `1.010` | **`0.24 mm`** | Negligible across individual floor quads. |
| **Room floor slab (`draw_room_shell`, `6 × 5 m`, 2 triangles)** | **`[7.60, 14.10] m`** | **`1.855`** | **`0.973 m` (`97.3 cm`!)** | Floor interior Z-buffer sits nearly **1 meter behind** true geometric floor! Lines or wall bases tested against the slab see mismatched depth curvature. |

**Zero-Cost Architectural Upgrade (`1/z` Reverse-Precision Z-Buffer):**
Replacing `z` with $q = 1 / z$ inside `Canvas3D::zbuf` (initializing `zbuf` to `0.0_f32`, precomputing `q0 = 1.0 / s0.2`, `dq1 = 1.0 / s1.2 - q0`, `dq2 = 1.0 / s2.2 - q0` once per triangle, and flipping the depth test to `q > self.zbuf[pix_idx]`):
1. Costs **zero extra operations** in the per-pixel inner loop (`q = q0 + w1 * dq1 + w2 * dq2`, identical `2` FMAs as linear `z`!).
2. Reduces the `0.973 m` room-floor depth warp to **exact `0.0 m`** (pure `f32` rounding $\sim 10^{-6}\text{ m}$)!
3. Achieves the celebrated **Reverse-Z IEEE-754 precision distribution** (Upchurch & Desbrun, 2012; Reed, 2015): because IEEE-754 `f32` exponent spacing grows denser as $q \to 0$, relative depth precision $\frac{\Delta z}{z} = \frac{\Delta q}{q} \le 2^{-24} \approx 6 \times 10^{-8}$ becomes **nearly uniform across all distances**, rather than degrading quadratically with $z^2$.
4. Makes `draw_line_3d` exact against every triangle when `draw_line_3d` likewise interpolates $q(t) = q_a + (q_b - q_a) t$ linearly in screen space!

### 2.4 Z-Buffer Bias Mathematics for Coplanar Wireframes Without Z-Fighting

SeeFi overlays crisp analytical wireframes onto polygonal surfaces across all four 3D modes: `1 m` room floor grids (`draw_room_shell`, `z_bias = 0.015`), gap-canyon diagonal hatching (`scene_terrain.rs`, `z_bias = 0.020`), iso-time spectral ridge hairlines (`z_bias = 0.025`), and Fresnel ellipses (`z_bias = 0.020`).

Why does a strictly coplanar line (`z_bias = 0`) Z-fight with its supporting triangle even under exact $1/z$ interpolation? Because `draw_line_3d` ([render3d.rs](../../crates/seefi-core/src/render3d.rs#L605-L646)) rasterizes a **4-pixel bilinear anti-aliasing footprint** `(ix, iy)`, `(ix+1, iy)`, `(ix, iy+1)`, `(ix+1, iy+1)` around each subpixel sample `(fx, fy)`, comparing the single depth value $z(\text{fx}, \text{fy})$ at the line center against the surface's depth evaluated at neighboring pixel centers up to $(\Delta s_x, \Delta s_y) \in [-1, +1]^2$ away!

By first-order Taylor expansion of surface depth $z(s_x, s_y)$, the depth difference between the line sample center and the farthest corner of its $2\times 2$ bilinear footprint is bounded by the classic polygon-offset law (Woo et al., 1999):

$$\Delta z_{\text{bias}} \ge c_{\text{ulp}} \cdot \text{ulp}(z) + m \cdot \left(\left|\frac{\partial z}{\partial s_x}\right| + \left|\frac{\partial z}{\partial s_y}\right|\right)$$

where $m \approx 1.0\text{ px}$ for a $2\times 2$ bilinear footprint (or $m \approx 0.5\text{ px}$ for pixel-center-snapped lines).

#### Exact Grazing-Angle Floor Slope Derivation

For a horizontal plane $Z = 0$ viewed from elevation $\phi$ and height $e_z > 0$ along the vertical screen centerline ($x_c = 0$), the plane equation $z_c \hat{f}_z + y_c \hat{u}_z = -e_z$ with $\hat{f}_z = -\sin\phi$ and $\hat{u}_z = \cos\phi$ gives:

$$\frac{1}{z(s_y)} = \frac{\sin\phi + \frac{s_y - c_y}{f_{\text{px}}}\cos\phi}{e_z} \implies \left|\frac{\partial z}{\partial s_y}\right| = z^2 \frac{\cos\phi}{e_z\, f_{\text{px}}}$$

- At SeeFi's default Fresnel pose ($\phi = 26^\circ$, $e_z = 5.623\text{ m}$, $f_{\text{px}} = 1186.5\text{ px}$):
  - At room center ($z = 10.5\text{ m}$): $|\partial z / \partial s_y| = 0.0148\text{ m/px}$ — matching SeeFi's empirical `z_bias = 0.015` almost to three significant figures!
  - At the far room corner ($z = 14.1\text{ m}$): $|\partial z / \partial s_y| = 0.0268\text{ m/px}$.
  - At minimum interactive orbit elevation ($\phi = 8^\circ$, `seefi-ui` clamp, $e_z \approx 2.48\text{ m}$): $|\partial z / \partial s_y|$ climbs to **`0.066 m/px`**, where a fixed constant `z_bias = 0.015` can begin clipping far floor gridlines unless offset geometrically (`Z = 0.002 m`) or scaled with depth!
- **Optimal Scale-Invariant Bias in $1/z$ Space:**
  Under a reciprocal-depth Z-buffer ($q = 1/z$), multiplying depth by a relative factor $(1 - \epsilon_{\text{rel}})$ corresponds to biasing $q_{\text{line}} = q \cdot (1 + \epsilon_{\text{rel}})$ with $\epsilon_{\text{rel}} \approx 0.002\text{–}0.003$. Notice that $\Delta z \approx \epsilon_{\text{rel}} z$, which automatically grows proportionally with viewing distance $z$ (preventing distant grazing Z-fighting) while shrinking tightly near foreground peaks (preventing distant wireframes from bleeding *through* thin foreground spectral ridges!).

### 2.5 Vertex-Projection Caching Across Structured Heightfield Meshes

Structured scientific grids—the `176 × 96` spectral topography in [scene_terrain.rs](../../crates/seefi-core/src/scene_terrain.rs#L264-L407) and the `88 × 74` Fresnel standing-wave floor in [scene_fresnel.rs](../../crates/seefi-core/src/scene_fresnel.rs#L95-L157)—are regular 2D simplicial complexes where every interior quad splits along one diagonal into two triangles.

#### Exact Topological Valence & Projection Savings Proof

Consider a structured grid of $(N_x - 1) \times (N_y - 1)$ quads ($N_x N_y$ vertices, $2(N_x - 1)(N_y - 1)$ triangles). Every interior vertex $(i_x, i_y)$ is incident to **4 quads** and **6 triangles** (`2` triangles in each of the two quads whose diagonal touches $(i_x, i_y)$, and `1` triangle in each of the other two quads).

| Transformation Strategy | Camera Projections Executed | `176 × 96` Terrain (`33,250` tris) | `88 × 74` Fresnel (`13,024` tris) | Asymptotic Savings vs. Naïve |
|---|---:|---:|---:|---:|
| **Naïve per-triangle (`draw_tri_lit`)** | $6(N_x - 1)(N_y - 1)$ | `99,750` | `39,072` | `1.00×` (baseline) |
| **Per-quad (`draw_quad_lit`)** | $4(N_x - 1)(N_y - 1)$ | `66,500` | `26,048` | `1.50×` |
| **Vertex-projection cache (`grid_proj`)** | $N_x N_y$ | **`16,896`** | **`6,675`** | **`5.90×` / `5.85×` ($\to 6\times$)** |

Each `CameraBasis::project` call executes `14` floating-point instructions including a high-latency FP division (`focal_px / depth`, `11–14` cycles throughput-limited on modern x86-64). Pre-projecting the vertex lattice once into flat row-major SoA slices (`grid_pos`, `grid_proj`, `grid_col`) eliminates **`82,854` camera projections and `82,854` Oklab LUT lookups** per frame on the terrain mesh—and eliminates **`32,397` expensive `evaluate_field` electromagnetic evaluations** (`64,794` `sqrt`s + `32,397` `cos` calls!) per frame on the Fresnel floor!

**Concrete Cache-Locality & Remaining Redundancy Opportunity in SeeFi:**
1. In `scene_terrain.rs:443-462`, the iso-time frequency ridge hairlines (drawn every `4` rows across `175` columns = `4,200` segments = `8,400` endpoint projections) re-project `Vec3::new(x_of(ix), y, v * max_z + 0.008)` from scratch instead of reading `grid_proj[iy * nx + ix]` directly (applying only a tiny vertical screen/Z bias). Reusing `grid_proj` saves `8,400` projections immediately.
2. In `scene_terrain.rs:346`, `draw_tri_projected_lit` computes a flat face normal via `cross` + `normalize` (one `sqrt` + `div` per triangle = `33,250` normalizations per frame). Precomputing smooth **central-difference vertex normals** on the $N_x \times N_y$ grid cuts normalizations by `2×` (`16,896` vs. `33,250`) while replacing faceted triangle-flat shading with smooth continuous Phong/Gouraud shading across curved spectral mesas!
3. **Safe-Rust SIMD Auto-Vectorization for `raster_tri_z`:** Under `#![forbid(unsafe_code)]`, LLVM reliably auto-vectorizes fixed-width horizontal blocks of `4` or `8` pixels (`const LANES: usize = 4`) when `w0`, `w1`, `w2`, and `z` are stepped across a fixed `[f32; 4]` array (`w0_vec[k] = w0 + (k as f32) * dw0_dx`), computing `4` pixel masks simultaneously and branching into pixel writes only when any lane passes both coverage and depth tests—matching classic 4-wide/8-wide tile-based Larrabee/Abrash software rasterizers in 100% safe Rust.

---

## 3. Volumetric Scientific Field Rendering Without Shaders

RF attenuation perturbations in through-wall Radio Tomographic Imaging ([scene_rti.rs](../../crates/seefi-core/src/scene_rti.rs)), emitter confidence clouds ([scene_localize.rs](../../crates/seefi-core/src/scene_localize.rs)), and propagating wave-crest packets ([scene_fresnel.rs](../../crates/seefi-core/src/scene_fresnel.rs)) are **continuous scalar probability/energy fields**, not hard polygonal solids. Rendering them as opaque meshes or hard binary iso-surfaces invents false sharp boundaries (such as human silhouettes) that violate SeeFi's epistemic boundaries ([Monograph 01](01-rf-channel-physics-and-inverse-limits.md), [Monograph 08](08-art-in-technology-and-instrument-design.md)).

### 3.1 The Emission–Absorption Radiative Transfer Equation

Following Levoy (1988) and Max (1995), the physical transport of radiance $I_\lambda(s)$ along a viewing ray $\mathbf{x}(s) = \mathbf{e} + s\hat{\mathbf{d}}$ parameterized by distance $s \in [0, D]$ through a participating medium with local volumetric emission $\varepsilon_\lambda(\mathbf{x}) \ge 0$ and extinction (absorption) coefficient $\kappa_\lambda(\mathbf{x}) \ge 0$ obeys the linear first-order differential equation:

$$\frac{\mathrm{d}I_\lambda(s)}{\mathrm{d}s} = \varepsilon_\lambda(\mathbf{x}(s)) - \kappa_\lambda(\mathbf{x}(s))\,I_\lambda(s)$$

Solving via integrating factor $\exp\!\left(-\int_0^s \kappa_\lambda(s')\,\mathrm{d}s'\right)$ yields the **Direct Volume Rendering (DVR) optical integral** (Max, 1995, Eq. 5):

$$I_\lambda(0) = I_{\text{bg},\lambda} \exp\!\left(-\int_0^D \kappa_\lambda(s')\,\mathrm{d}s'\right) + \int_0^D \varepsilon_\lambda(\mathbf{x}(s)) \exp\!\left(-\int_0^s \kappa_\lambda(s')\,\mathrm{d}s'\right)\mathrm{d}s$$

where $T(0, s) = \exp\!\left(-\int_0^s \kappa_\lambda(s')\,\mathrm{d}s'\right)$ is the optical transmittance from the eye to depth $s$.

#### Proof of Exact Order-Independence in the Pure-Emission Limit

General emission–absorption compositing (`Porter–Duff over`, $C_{\text{out}} = C_{\text{src}} + (1 - \alpha_{\text{src}}) C_{\text{dst}}$) is **non-commutative**: rendering $M$ overlapping volume elements requires exact $\mathcal{O}(M \log M)$ per-frame view-dependent depth sorting, and intersecting clouds still produce popping artifacts when the user orbits the camera.

Now take the **optically thin pure-emission limit** ($\kappa_\lambda(\mathbf{x}) \equiv 0$, $T(0, s) \equiv 1$):

$$I_\lambda(0) = I_{\text{bg},\lambda} + \int_0^D \varepsilon_\lambda(\mathbf{x}(s))\,\mathrm{d}s$$

Decomposing the continuous emission field as a finite superposition of localized 3D basis kernels $\varepsilon_\lambda(\mathbf{x}) = \sum_{k=1}^{M} w_{k,\lambda}\, \psi_k(\mathbf{x})$ gives, by linearity of integration:

$$I_\lambda(0) = I_{\text{bg},\lambda} + \sum_{k=1}^{M} w_{k,\lambda} \int_0^D \psi_k(\mathbf{e} + s\hat{\mathbf{d}})\,\mathrm{d}s$$

Because real addition is strictly **commutative and associative**, pure-emission volumetric compositing is **exact Order-Independent Transparency (OIT)**—requiring zero per-frame depth sorting, zero temporal popping during 360° interactive orbiting, and natural physical transparency so multiple through-wall RF scatterers, interior drywall partitions, and perimeter ESP32 mesh links remain simultaneously legible!

### 3.2 Westover (1990) Gaussian Volumetric Splatting & Radon Footprint Theorem

Rather than ray-marching every pixel through a 3D voxel grid (which costs $\mathcal{O}(W H N_{\text{steps}})$ trilinear samples—tens of millions of random memory accesses per frame), SeeFi implements **object-order Gaussian splatting** (Westover, 1990; Zwicker et al., 2001).

#### Closed-Form 3D→2D Gaussian Radon Projection

Let each volumetric RF basis element be an isotropic 3D Gaussian centered at $\mathbf{r}_k$ with spatial standard deviation $\sigma_k$:

$$\psi_k(\mathbf{x}) = \exp\!\left(-\frac{\|\mathbf{x} - \mathbf{r}_k\|_2^2}{2\sigma_k^2}\right)$$

Decompose the displacement from $\mathbf{r}_k$ to any point on the viewing ray into a transverse impact parameter $\rho \ge 0$ perpendicular to $\hat{\mathbf{d}}$ and a longitudinal coordinate $t$ along $\hat{\mathbf{d}}$, so $\|\mathbf{x}(s) - \mathbf{r}_k\|_2^2 = \rho^2 + t^2$. The line integral along the ray evaluates analytically to:

$$\int_{-\infty}^{\infty} \psi_k(\mathbf{e} + s\hat{\mathbf{d}})\,\mathrm{d}s = \exp\!\left(-\frac{\rho^2}{2\sigma_k^2}\right) \int_{-\infty}^{\infty} \exp\!\left(-\frac{t^2}{2\sigma_k^2}\right)\mathrm{d}t = \sqrt{2\pi}\,\sigma_k \exp\!\left(-\frac{\rho^2}{2\sigma_k^2}\right)$$

Thus, the exact optical projection of a 3D isotropic Gaussian is a **2D isotropic Gaussian footprint** in the image plane! Under perspective projection at camera depth $z_k$, the projected screen-space support radius scales inversely with depth (`CameraBasis::screen_radius`, `render3d.rs:229`):

$$r_{\text{px}} = \operatorname{clamp}\!\left(\frac{r_w\, f_{\text{px}}}{\max(z_k, 0.2)},\; 1.5,\; 84.0\right)$$

**Perspective Eccentricity Bound:** Strictly speaking, the perspective projection of a sphere of world radius $r_w$ centered at angle $\alpha$ off the optical axis is an ellipse with aspect ratio $\sec\alpha \cdot \bigl(1 - (r_w / z_k)^2\bigr)^{-1/2}$ (Zwicker et al., 2001, EWA splatting). In SeeFi's room scenes (`fov_y = 37°`, $r_w \le 0.40\text{ m}$, $z_k \approx 10.6\text{ m}$), $(r_w / z_k)^2 \le 1.4 \times 10^{-3}$ (`< 0.15%` radial foreshortening error), making circular screen-space footprints physically indistinguishable from full Jacobian EWA ellipses while running `5×` faster.

### 3.3 L1-Resident `OnceLock` Kernel LUT, Circle-Span Clipping & Depth Occlusion

SeeFi's `draw_volumetric_splat` ([render3d.rs](../../crates/seefi-core/src/render3d.rs#L657-L719)) combines four low-level systems optimizations inside `60` lines of safe Rust:

1. **Squared-Radius-Indexed `OnceLock<[f32; 256]>` Gaussian LUT (`render3d.rs:1226-1237`):**
   Define normalized squared radius $u = r^2 / r_{\max}^2 \in [0, 1]$. The kernel

   $$K(u) = \exp\!\left(-\frac{u}{2 \sigma_u^2}\right), \qquad \sigma_u = 0.42 \implies \frac{1}{2\sigma_u^2} = 2.83447$$

   is precomputed once per process into a `256`-entry `[f32; 256]` array (`1,024 B` = exactly `16` cache lines, permanently pinned in L1D). Because indexing uses $u \propto r^2 = \Delta x^2 + \Delta y^2$ directly, the inner pixel loop eliminates **both** `.sqrt()` (`~10–14` cycles) **and** `.exp()` (`~15–25` cycles), replacing them with a single multiply-and-cast: `lut_idx = ((r2 * inv_r2_max_255) as usize).min(255)`. The maximum quantization error across `256` uniform bins in $u$ is:

   $$|\Delta K|_{\max} \le \frac{1}{2 \cdot 255} \max_{u \in [0, 1]} |K'(u)| = \frac{2.83447}{510} = 0.00556$$

   corresponding to `< 0.6` LSB in 8-bit sRGB at typical splat intensities (`<= 0.45`).

   *Refinement — Eliminating the Boundary Step Discontinuity:* At the truncation radius $u = 1$, $K(1) = e^{-2.83447} = 0.05875$ (`5.88%` residual amplitude), which can create faint circular rings where `15+` RTI splats overlap. Replacing the table initialization with the **shifted zero-boundary Gaussian**:

   $$K_{\text{smooth}}(u) = \frac{\exp(-u / (2\sigma_u^2)) - \exp(-1 / (2\sigma_u^2))}{1 - \exp(-1 / (2\sigma_u^2))}$$

   guarantees exact $C^0$ vanishing $K_{\text{smooth}}(1) = 0$ at **zero runtime cost**!

2. **Exact Per-Row Circle-Span Clipping (`render3d.rs:689-703`):**
   Rather than iterating over the bounding square $[-r_{\max}, +r_{\max}]^2$ of area $4 r_{\max}^2$, SeeFi computes the exact chord half-width once per scanline:

   $$x_{\text{half}}(\Delta y) = \sqrt{r_{\max}^2 - \Delta y^2}, \qquad x \in \bigl[\lfloor s_x - x_{\text{half}}\rfloor,\; \lceil s_x + x_{\text{half}}\rceil\bigr]$$

   This executes only $2 r_{\max}$ square roots per splat (instead of $\pi r_{\max}^2$) and restricts inner-loop iterations and Z-buffer reads to the exact inscribed circle of area $\pi r_{\max}^2$, rejecting an exact fraction:

   $$1 - \frac{\pi r_{\max}^2}{4 r_{\max}^2} = 1 - \frac{\pi}{4} = 21.46\%$$

   of bounding-box pixels before ever touching memory! Inside each scanline, `dx` advances incrementally (`dx += 1.0`), avoiding integer-to-float conversions on every pixel.

3. **Hybrid Opaque–Volumetric Depth Occlusion (`z_test = depth - 0.12 < zbuf[pix_idx]`):**
   Volumetric splats **read** the Z-buffer populated by opaque geometry (room floor slab, plinth, solid antenna beacons) without **writing** to it. This preserves exact OIT commutativity among overlapping splats while preventing RF clouds behind opaque structures from bleeding forward.
   *Refinement — Soft Depth-Intersection Feathering:* When a splat of world radius $r_w = 0.33\text{ m}$ sits near an opaque floor ($z_{\text{center}} \approx z_{\text{floor}}$), a binary depth threshold `depth - 0.12 < zbuf` clips the bottom half of the splat sharply along a hard curve. Weighting each pixel by the **soft-particle depth-fade factor** (Lorach, 2007):

   $$\eta_{\text{soft}}(x, y) = \operatorname{clamp}\!\left(\frac{z_{\text{buf}}(x, y) - (z_{\text{center}} - r_w)}{2 r_w},\; 0,\; 1\right)$$

   analytically approximates the truncated Gaussian integral $\int_{z_{\text{center}}-r_w}^{z_{\text{buf}}} \psi_k\,\mathrm{d}z$, completely erasing hard floor-intersection seams in `3` FP ops and `0` extra buffers!

### 3.4 Oklab Perceptual Luminance Monotonicity & False Iso-Contour Prevention

Why is SeeFi's verified Oklab sequential ramp (`seefi-radio-light`, [Monograph 05](05-perceptual-visualization-and-rust-instrument.md) §1.3) and its CIE-$Y$-matched twin (`seefi-mono`) critical when compositing overlapping 3D volumetric RF probability/attenuation clouds?

1. **Why Non-Monotonic Ramps Fabricate Ghost Scatterers:**
   In `scene_rti.rs`, each reconstructed voxel $(i_x, i_y)$ spawns `5` vertically stacked Gaussian splats (`z_layers` at $Z \in \{0.32, 0.68, 1.05, 1.42, 1.74\}\text{ m}$) whose screen footprints overlap across both neighboring grid cells and adjacent vertical slices. Under a non-monotonic rainbow palette (`jet`), moderate-attenuation peripheral voxels map to high-luminance cyan/yellow-green ($Y \approx 0.70\text{–}0.85$), while peak-attenuation cores map to darker red ($Y \approx 0.21$). When peripheral cyan/green splats sum additively, their combined luminance spikes past the peak core—creating a **hollow ring or false secondary iso-contour** around every scatterer!
   Under `seefi-radio-light` (`L_Ok` strictly increasing from `0.145` to `0.945`, CIE $Y$ strictly increasing at every $1/255$ step with $\min \Delta Y = 1.95 \times 10^{-4} > 0$, Oklab velocity $\|\mathrm{d}\mathbf{c}_{\text{Ok}}/\mathrm{d}v\| = 0.8688$ with `CV = 0.00%`), higher physical attenuation $\hat{x}(\mathbf{r})$ always maps to strictly higher physical luminance $Y$—in trichromatic vision, under 100% Machado (2009) protanopia/deuteranopia/tritanopia, and in `seefi-mono`.

2. **Critical PhD Audit — Gamma-sRGB `saturating_add` vs. Scalar-Field Accumulation:**
   Look closely at lines `711–713` of [render3d.rs](../../crates/seefi-core/src/render3d.rs#L711-L713):
   ```rust
   self.fb.rgb[o] = self.fb.rgb[o].saturating_add((cr * g) as u8);
   ```
   Compositing pre-colormapped gamma-encoded sRGB bytes directly introduces **two subtle nonlinear distortions**:
   - **Gamma super-additivity:** For sRGB transfer exponent $\gamma \approx 2.2$, summing encoded bytes $s_1 + s_2$ produces physical display radiance $(s_1 + s_2)^\gamma > s_1^\gamma + s_2^\gamma$ (for two equal $s = 0.25$ tails, $(0.50)^{2.2} = 0.218$ vs. true physical sum $2 \times 0.25^{2.2} = 0.095$—a **$2.29\times$ perceptual over-brightening** of dim overlap halos!).
   - **Per-channel saturation hue twist:** When many overlapping RTI layers saturate one RGB channel at `255` before the others (e.g., teal `#2F6770` hits `B = 255` while `R = 108`), `saturating_add` clamps blue while red and green keep rising, shifting hue off the verified Oklab Bézier curve and breaking exact `seefi-radio-light` $\leftrightarrow$ `seefi-mono` CIE-$Y$ photometric identity!

   **Exact Scientific Fix (Deferred Scalar Accumulation Pass):**
   Allocate a reusable per-pixel scalar density buffer `vol_accum: Vec<f32>` (or tiled `64 × 64` chunk buffer fitting in `16 KiB` L1D!). During the splat pass, accumulate pure scalar physical density:

   $$S(x, y) \leftarrow S(x, y) + w_k\, K_{\text{smooth}}\!\left(\frac{r^2}{r_{\max}^2}\right)\,\eta_{\text{soft}}(x, y)$$

   Then, in one single vectorized resolve pass, map the compressed scalar density $v = 1 - \exp(-\tau S(x, y)) \in [0, 1]$ (exact Beer–Lambert optical depth!) through `PaletteLut::sample(v)` and blend over the opaque framebuffer with opacity $\alpha = v$:
   - Guarantees every volumetric pixel lies **strictly on the verified Oklab arc-length curve** (zero hue twist, zero channel clipping!).
   - Guarantees **exact photometric CIE-$Y$ identity** between `seefi-radio-light` and `seefi-mono` at every overlapping cloud pixel!
   - Cuts inner-loop splat memory traffic by `3×` (accumulating `1` scalar `f32` instead of reading/saturating/writing `3` sRGB bytes per splat!).

---

## 4. Procedural Signed-Distance-Field (SDF) Typography & Vector Metrology Primitives

Scientific instruments live or die by typographic clarity: frequency ticks (`2437.0 MHz`), negative dB readouts (`-48.36 dBFS (uncal)`), gap pills, and 3D leader callouts must remain razor-sharp from compact `800 × 600` windows up to HiDPI displays, without external `.ttf` font files, OS hinting discrepancies, or `unsafe` FFI to `FreeType`/`DirectWrite`/`CoreText`.

### 4.1 Exact Squared-Euclidean Capsule SDF for DIN/Swiss Vector Strokes

SeeFi's [font.rs](../../crates/seefi-core/src/font.rs) defines every ASCII metrology glyph (`0-9`, `A-Z`, `a-z`, and instrumentation punctuation including `·`, `/`, `±`-style ASCII) as a tiny static slice `&'static [(f32, f32, f32, f32)]` of normalized strokes inside $[0, 1]^2$, inspired by **DIN 1451** engineering typography (uniform stroke width, open counters, slashed `'0'` to prevent `'0'`/`'O'` confusion, strictly tabular monospace advance $\Delta x_{\text{adv}} = \max(0.64 H_{\text{px}},\, 5.0)$ so live digital readouts never jitter horizontally).

For any line segment $\overline{AB}$ with vector $\mathbf{d} = \mathbf{b} - \mathbf{a}$ and query pixel center $\mathbf{p} = (p_x + 0.5, p_y + 0.5)$, the closest point $\mathbf{q}^* \in \overline{AB}$ solves the 1D convex quadratic minimization $\min_{t \in [0, 1]} \|\mathbf{p} - (\mathbf{a} + t\mathbf{d})\|_2^2$:

$$t^*(\mathbf{p}) = \operatorname{clamp}\!\left(\frac{(\mathbf{p} - \mathbf{a}) \cdot \mathbf{d}}{\|\mathbf{d}\|_2^2},\; 0,\; 1\right), \qquad d_{\overline{AB}}^2(\mathbf{p}) = \bigl\|\mathbf{p} - (\mathbf{a} + t^*(\mathbf{p})\,\mathbf{d})\bigr\|_2^2$$

A stroke of thickness $w$ is the Minkowski sum of $\overline{AB}$ with a disc of radius $r = \max(w/2,\, 0.45)$ (a **2D capsule**), whose exact signed distance function is $\phi_{\overline{AB}}(\mathbf{p}) = \sqrt{d_{\overline{AB}}^2(\mathbf{p})} - r$.

#### Exact Join-Artifact-Free Union Theorem

A glyph $\mathcal{G} = \bigcup_{k=1}^{K} \overline{A_k B_k}$ is the geometric union of $K$ capsules. By the fundamental identity of Euclidean distance fields, the exact SDF of a finite union is the pointwise minimum:

$$\phi_{\mathcal{G}}(\mathbf{p}) = \min_{k \in \{1, \dots, K\}} \left(\sqrt{d_{k}^2(\mathbf{p})} - r\right) = \sqrt{\min_{k \in \{1, \dots, K\}} d_{k}^2(\mathbf{p})} - r$$

where moving $\sqrt{\cdot}$ outside $\min$ is strictly exact by monotonicity of $\sqrt{\cdot}$ on $[0, \infty)$. This yields two decisive wins over naive line-by-line rasterization:
1. **Zero join double-darkening:** At vertices where two or three strokes meet (e.g., the apex of `'A'`, crossbar of `'H'`, center of `'8'`), naive sequential alpha-blending composites semi-transparent caps twice ($1 - (1 - \alpha)^2$), creating unsightly dark knots. Evaluating the exact minimum distance across all $K$ segments first (`font.rs:66-86`) composites every pixel **exactly once** with mathematically clean round mitered joins!
2. **At most one `.sqrt()` per pixel** regardless of whether a glyph has $K = 2$ strokes (`'L'`, `'V'`) or $K = 16$ strokes (`'@'`).

### 4.2 Analytical Anti-Aliasing Coverage Ramps

Given signed distance $\phi(\mathbf{p}) = d(\mathbf{p}) - r$ (negative inside the stroke, positive outside), exact pixel coverage equals the convolution of the binary shape indicator $\mathbf{1}_{\phi \le 0}$ with a 2D pixel reconstruction filter $h$. For locally straight boundaries with curvature $\kappa \ll 1\text{ px}^{-1}$, the 2D convolution reduces to the 1D cumulative edge spread function $F(\phi)$:

| Coverage Ramp | Formula ($t = \operatorname{clamp}\!\left(\frac{\delta_{\text{aa}} - \phi}{2\delta_{\text{aa}}},\, 0,\, 1\right)$) | Continuity | Filter Bandwidth & Metrology Trade-off |
|---|---|---|---|
| **Linear Ramp (SeeFi `font.rs:81`, `render.rs:309`)** | $\text{cov} = t$ with $\delta_{\text{aa}} = 0.65\text{ px}$ (`0.70` for 1D traces) | $C^0$ | Matches a `1.30 px` box-width tent edge; eliminates subpixel stroke-weight beating on `1.0–1.5 px` strokes at `1` mul + `1` clamp. |
| **Cubic Hermite (`smoothstep`)** | $\text{cov} = t^2(3 - 2t)$ | $C^1$ | Closely approximates a Gaussian edge spread ($\sigma \approx 0.45\text{ px}$); removes slight slope kinks at $\phi = \pm \delta_{\text{aa}}$ (`+2` FMAs). |
| **Gaussian Error Function** | $\text{cov} = \tfrac{1}{2}\operatorname{erfc}\!\left(\frac{\phi}{\sqrt{2}\sigma}\right)$ | $C^\infty$ | Exact isotropic Gaussian prefilter; requires `erfc` approximation, minimal visual delta over `smoothstep` at `8`-bit sRGB. |

Notice why SeeFi uses $\delta_{\text{aa}} = 0.65\text{ px}$ ($2\delta_{\text{aa}} = 1.30\text{ px}$) instead of the box-filter value $\delta_{\text{aa}} = 0.50\text{ px}$: for thin diagonal strokes of radius $r = 0.5\text{–}0.6\text{ px}$, a narrow `1.0 px` ramp aliases against the pixel grid as stroke phase shifts fractionally, producing visible "beading" (roving brightness lumps along shallow diagonals). Expanding the transition ramp to `1.30 px` acts as a mild low-pass reconstruction filter that stabilizes perceived stroke weight across all angles and fractional positions.

### 4.3 Rounded-Box SDF & Ring Reticle Primitives

SeeFi's anodized instrument pills, glass-dark callout cards, and 1D target reticles use exact analytical 2D SDFs ([render.rs](../../crates/seefi-core/src/render.rs#L222-L371)):

1. **Exact Quílez (2014) Rounded-Box SDF (`fill_rounded_rect_aa`, `render.rs:222-278`):**
   For a box of dimensions $(W, H)$, corner radius $r \le \min(W, H)/2$, center $\mathbf{c}$, and inner half-extents $\mathbf{h} = (W/2 - r,\, H/2 - r)$, define the quadrant-folded offset $\mathbf{q} = |\mathbf{p} - \mathbf{c}| - \mathbf{h}$. The exact Euclidean signed distance is:

   $$\phi_{\text{rbox}}(\mathbf{p}) = \bigl\|\max(\mathbf{q}, \mathbf{0})\bigr\|_2 + \min\bigl(\max(q_x, q_y),\, 0\bigr) - r$$

   - Exterior corner regions ($q_x > 0 \land q_y > 0$): first term gives exact radial distance to the corner arc center; second term is `0`.
   - Exterior straight sides ($q_x > 0 \oplus q_y > 0$): first term gives exact orthogonal distance to the side; second term is `0`.
   - Interior ($q_x \le 0 \land q_y \le 0$): first term is `0`; second term gives exact negative distance to the nearest edge.
   - **Lipschitz-1 Property:** $\|\nabla \phi_{\text{rbox}}(\mathbf{p})\|_2 = 1$ almost everywhere, allowing **simultaneous interior fill AND crisp 1-pixel hairline border** from a single SDF evaluation (`render.rs:266-275`):

   $$\text{cov}_{\text{fill}} = \operatorname{clamp}(0.5 - \phi_{\text{rbox}},\, 0,\, 1), \qquad \text{cov}_{\text{border}} = \operatorname{clamp}\bigl(1.0 - |\phi_{\text{rbox}} + 0.5|,\, 0,\, 1\bigr)$$

   - **Interior Fast-Path Early Exit (`render.rs:252`):** Whenever $q_x < -1.5$ and $q_y < -1.5$, $\phi_{\text{rbox}} < -1.5 - r \le -1.5$, which guarantees $\text{cov}_{\text{fill}} = 1.0$ and $\text{cov}_{\text{border}} = 0.0$. SeeFi immediately executes `blend_px` and skips the `hypot()` call. On a `186 × 155` RTI minimap card (`r = 6.0`), the fast interior rectangle spans `171 × 140 = 23,940 px` out of `28,830 px`—bypassing `hypot()` on **`83.0%` of all pixels**!

2. **Ring Reticle SDF (`draw_circle_ring_aa`, `render.rs:321-349`):**
   An annular reticle of center $\mathbf{c}$, radius $R$, and stroke half-width $h$ has exact SDF:

   $$\phi_{\text{ring}}(\mathbf{p}) = \bigl|\|\mathbf{p} - \mathbf{c}\|_2 - R\bigr| - h$$

   *Optimization Note:* Currently `draw_circle_ring_aa` calls `dx.hypot(dy)` for every pixel in the bounding square $(2R + 2h + 4)^2$. Adding the exact squared-radius annulus guard

   $$r_{\text{in}}^2 < \Delta x^2 + \Delta y^2 < r_{\text{out}}^2, \qquad r_{\text{in}} = \max(0,\, R - h - \delta_{\text{aa}}),\quad r_{\text{out}} = R + h + \delta_{\text{aa}}$$

   and replacing `.hypot()` with `.sqrt()` skips square-root evaluation on $1 - \frac{\pi(r_{\text{out}}^2 - r_{\text{in}}^2)}{4(r_{\text{out}} + 1)^2}$ of pixels—for a `40 px` radius polar MUSIC rose ring (`scene_localize.rs:290`, $h = 0.5, \delta_{\text{aa}} = 0.65$), that skips **`91.4%` of all square roots**!

### 4.4 Bounding-Box Early-Rejection Math & Typography Optimization

In `draw_text_aa` ([font.rs](../../crates/seefi-core/src/font.rs#L32-L92)), each glyph initializes `min_d_sq = max_d_sq` where $d_{\max} = r + \delta_{\text{aa}}$, loops over all $K$ stroke segments using *squared* distances only, and executes `.sqrt()` **if and only if** `min_d_sq < max_d_sq`.

#### Exact `.sqrt()` Skip-Rate Proof

Consider a canonical `10.0 px` metrology label (`height_px = 10.0`, `glyph_w = 5.0`, `stroke_px = 1.25` $\implies r = 0.625$, $\delta_{\text{aa}} = 0.65$, $d_{\max} = 1.275\text{ px}$, `pad = ceil(d_max + 1.0) = 3 px`):
- Rasterized bounding box area:
  $$A_{\text{bbox}} = (W_{\text{glyph}} + 2\cdot\text{pad})(H_{\text{px}} + 2\cdot\text{pad}) = (5 + 6)(10 + 6) = 176\text{ px}^2$$
- Total stroke skeleton length $L$ across SeeFi's DIN glyph set averages $\bar{L} \approx 1.75 H_{\text{px}} = 17.5\text{ px}$ (ranging from $1.0 H_{\text{px}}$ for `'I'`/`'1'`/`'-'` up to $2.7 H_{\text{px}}$ for `'8'`/`'0'`).
- By Steiner's formula for the area of a parallel body (capsule union with overlap discount $\gamma_{\text{join}} \approx 0.80\text{–}0.88$ at segment vertices), the covered pixel area within distance $d_{\max}$ is bounded by:
  $$A_{\text{cap}} \le \gamma_{\text{join}}\bigl(2 \bar{L}\, d_{\max} + \pi d_{\max}^2\bigr) \approx 0.84 \times (44.63 + 5.11) = 41.8\text{ px}^2$$
- Therefore, the exact fraction of bounding-box pixels that **skip `.sqrt()` and alpha blending** is:
  $$1 - \frac{A_{\text{cap}}}{A_{\text{bbox}}} = 1 - \frac{41.8}{176} = \mathbf{76.2\%}$$
  (rising to `> 86%` on sparse glyphs like `'1'`, `'7'`, `'.'`, `'-'` and `> 81%` at larger `14–18 px` header sizes where $A_{\text{cap}} \propto H$ while $A_{\text{bbox}} \propto H^2$!).

#### Hoisting Per-Segment Division & Per-Glyph Coverage Caching

Auditing `font.rs:62-79` reveals an easy `4×–6×` speedup with zero visual change: currently `dist_sq_point_to_segment` recomputes pixel-scaled endpoints `cx + ax * glyph_w`, segment deltas `(dx, dy)`, `len_sq`, and a **floating-point division `/ len_sq`** inside the innermost `(py, px, seg)` triple loop! For a single `'8'` (`15` segments × `176` pixels), that executes **`2,640` redundant FP divisions per character**.

Precomputing a tiny stack array `[PreSeg; 16]` once per glyph—storing `(ax, ay, dx, dy, inv_len_sq, seg_x0, seg_x1, seg_y0, seg_y1)`—eliminates **100% of inner-loop divisions** and allows per-segment AABB early rejection (`if pfx < s.x0 || pfx > s.x1 || pfy < s.y0 || pfy > s.y1 { continue; }`) before even evaluating the dot product!

---

## 5. Spatial Anti-Aliasing of High-Frequency EM Wavefields & Lossless Scientific PNG Encoding

### 5.1 Nyquist–Shannon Spatial Sampling Proof for `2.437 GHz` Standing-Wave Grids

In Mode 5 ([fresnel.rs](../../crates/seefi-core/src/fresnel.rs), [scene_fresnel.rs](../../crates/seefi-core/src/scene_fresnel.rs)), SeeFi projects the exact bistatic coherent Fresnel standing-wave interference field of a Wi-Fi Channel 6 link ($f_c = 2.437\text{ GHz}$) across the `6.0 × 5.0 m` laboratory room floor.

From [fresnel.rs](../../crates/seefi-core/src/fresnel.rs#L177-L195), at any horizontal slice point $\mathbf{r} = (x, y, z_{\text{tx}})$ with distances $d_1 = \|\mathbf{r} - \mathbf{r}_{\text{TX}}\|_2$, $d_2 = \|\mathbf{r} - \mathbf{r}_{\text{RX}}\|_2$, unit vectors $\hat{\mathbf{u}}_1 = (\mathbf{r} - \mathbf{r}_{\text{TX}})/d_1$ and $\hat{\mathbf{u}}_2 = (\mathbf{r} - \mathbf{r}_{\text{RX}})/d_2$, and free-space wavelength $\lambda = c / f_c = 299\,792\,458 / 2.437 \times 10^9 = 0.123017\text{ m}$ (`12.30 cm`), the interference fringe phase is:

$$\Phi(\mathbf{r}, t) = \frac{2\pi}{\lambda}\bigl(d_1(\mathbf{r}) + d_2(\mathbf{r}) - d_{\text{LOS}}\bigr) - \phi_0(t)$$

with fringe intensity $F(\mathbf{r}, t) = \frac{1}{2}\bigl(1 + \cos\Phi(\mathbf{r}, t)\bigr)$.

#### Exact Local Spatial Wavevector & Bistatic Angle Identity

Taking the spatial gradient $\nabla \Phi$ yields the exact instantaneous spatial wavevector $\mathbf{k}_{\text{loc}}(\mathbf{r})$:

$$\mathbf{k}_{\text{loc}}(\mathbf{r}) = \nabla \Phi(\mathbf{r}) = \frac{2\pi}{\lambda}\bigl(\hat{\mathbf{u}}_1(\mathbf{r}) + \hat{\mathbf{u}}_2(\mathbf{r})\bigr)$$

Let $\beta(\mathbf{r}) = \arccos(\hat{\mathbf{u}}_1 \cdot \hat{\mathbf{u}}_2) \in [0, \pi]$ denote the **bistatic angle** subtended by TX and RX at point $\mathbf{r}$. Since $\|\hat{\mathbf{u}}_1 + \hat{\mathbf{u}}_2\|_2 = \sqrt{2 + 2\cos\beta} = 2\cos(\beta / 2)$, the local spatial frequency magnitude is exact:

$$f_{\text{loc}}(\mathbf{r}) = \frac{\|\mathbf{k}_{\text{loc}}(\mathbf{r})\|_2}{2\pi} = \frac{2}{\lambda}\cos\!\left(\frac{\beta(\mathbf{r})}{2}\right) \in \left[0,\; \frac{2}{\lambda}\right]$$

This single equation explains both the **physics** of Wi-Fi CSI sensing ([Monograph 01](01-rf-channel-physics-and-inverse-limits.md), [Monograph 07](07-electromagnetism-scattering-and-noise-physics.md)) AND the **aliasing catastrophe** of rendering it:
1. **Fresnel Baseline Blind Zone ($\beta = \pi$):** Strictly on the TX–RX line segment, $\hat{\mathbf{u}}_1 = -\hat{\mathbf{u}}_2 \implies \cos(\beta/2) = 0 \implies f_{\text{loc}} = 0$ (zero radial phase gradient, verified in `fresnel.rs:247-252`).
2. **Outer Asymptotic Standing-Wave Compression ($\beta \to 0$):** Far off-axis or collinear beyond the antennas, $\hat{\mathbf{u}}_1 \approx \hat{\mathbf{u}}_2 \implies \cos(\beta/2) \to 1$, compressing adjacent constructive fringes to half-wavelength spacing:

$$\Lambda_{\min} = \frac{\lambda}{2} = 6.151\text{ cm}, \qquad f_{\max} = \frac{2}{\lambda} = 16.258\text{ cycles/m}$$

#### Quantitative Moiré Proof on SeeFi's `88 × 74` Floor Grid

By the 2D **Nyquist–Shannon sampling theorem**, alias-free point sampling of a band-limited field with maximum spatial frequency $f_{\max} = 2/\lambda$ on a rectangular lattice $(\Delta x, \Delta y)$ strictly requires:

$$\Delta x < \frac{1}{2 f_{\max}} = \frac{\lambda}{4} = 3.075\text{ cm}, \qquad \Delta y < \frac{\lambda}{4} = 3.075\text{ cm}$$

which on a `6.0 × 5.0 m` room demands at least $196 \times 163 = 31{,}948$ quads (`63,896` triangles). On SeeFi's real-time `88 × 74` floor grid ([scene_fresnel.rs](../../crates/seefi-core/src/scene_fresnel.rs#L95-L100)):

$$\Delta x = \frac{6.0}{88} = 6.818\text{ cm} \;\; (f_{s,x} = 14.667\text{ m}^{-1}), \qquad \Delta y = \frac{5.0}{74} = 6.757\text{ cm} \;\; (f_{s,y} = 14.800\text{ m}^{-1})$$

Both grid spacings exceed **not only** the Nyquist limit $\lambda/4 = 3.08\text{ cm}$ (`2.22×` violation), **they exceed $\Lambda_{\min} = \lambda/2 = 6.15\text{ cm}$ itself** ($f_{\max} > f_{s,x}, f_{s,y}$)! Under naïve point sampling, the sampled cosine folds around the lattice reciprocal vectors $(f_{s,x}, f_{s,y})$:

- **Outer $X$-regions ($\mathbf{k}_{\text{loc}} \approx \pm 2\pi f_{\max}\hat{\mathbf{x}}$):** Aliased spatial frequency $f_{\text{alias},x} = |f_{\max} - f_{s,x}| = 1.591\text{ m}^{-1}$, fabricating giant phantom moiré waves of wavelength **$\Lambda_{\text{moiré},x} = 62.9\text{ cm}$**—more than $10\times$ wider than the true physical half-wavelength!
- **Outer $Y$-regions ($\mathbf{k}_{\text{loc}} \approx \pm 2\pi f_{\max}\hat{\mathbf{y}}$):** Aliased spatial frequency $f_{\text{alias},y} = |f_{\max} - f_{s,y}| = 1.458\text{ m}^{-1}$, fabricating **$\Lambda_{\text{moiré},y} = 68.6\text{ cm}$** phantom bands!
- **Wagon-Wheel Phase Reversal During Animation:** For intermediate regions where $\frac{1}{2}f_s < f_{\text{loc}} < f_s$, the aliased wave evolves as $\cos\bigl(2\pi(f_{\text{loc}} - f_s)x - \phi_0(t)\bigr) = \cos\bigl(2\pi(f_s - f_{\text{loc}})x + \phi_0(t)\bigr)$, causing animated electromagnetic wave crests to visibly **march backward toward the transmitter** in violation of causality!

### 5.2 Prefiltering Transfer Functions & Gouraud Vertex Reconstruction

To suppress aliasing before sampling onto the `88 × 74` vertex lattice, we compare three prefilters followed by piecewise-linear Gouraud barycentric reconstruction across each quad's triangles:

| Prefilter Scheme | Spatial Tap Formula at Vertex $(x, y)$ | Exact 2D Frequency Transfer Function $H(f_x, f_y)$ | Attenuation at $(f_{\max}, 0)$ | Attenuation at $(0, f_{\max})$ | `evaluate_field` Calls / Vertex |
|---|---|---|---:|---:|---:|
| **None (Point Sample)** | $F(x, y)$ | $1$ | `0.0 dB` (full moiré) | `0.0 dB` (full moiré) | `1` |
| **`2×1` Horizontal Box (current `scene_fresnel.rs:115-118`)** | $\tfrac{1}{2}\bigl[F(x - \tfrac{\Delta x}{4}, y) + F(x + \tfrac{\Delta x}{4}, y)\bigr]$ | $\cos\!\left(\frac{\pi f_x \Delta x}{2}\right)$ | **`-15.4 dB`** (`|H| = 0.170`) | **`0.0 dB`** (unfiltered along $Y$!) | `2` |
| **`2×2` Separable Box Supersampling** | $\tfrac{1}{4}\sum_{\pm,\pm} F(x \pm \tfrac{\Delta x}{4}, y \pm \tfrac{\Delta y}{4})$ | $\cos\!\left(\frac{\pi f_x \Delta x}{2}\right)\cos\!\left(\frac{\pi f_y \Delta y}{2}\right)$ | **`-15.4 dB`** (`|H| = 0.170`) | **`-16.2 dB`** (`|H| = 0.154`) | `4` |
| **Analytical Cell-Box $\operatorname{sinc}$** | Closed-form local plane-wave cell average | $\operatorname{sinc}(f_x \Delta x)\,\operatorname{sinc}(f_y \Delta y)$ | **`-20.4 dB`** (`|H| = 0.096`) | **`-21.3 dB`** (`|H| = 0.086`) | **`1`** |
| **Analytical Isotropic Gaussian Low-Pass ($\sigma = 0.45\Delta$)** | $\tfrac{1}{2}\bigl[1 + e^{-2\pi^2 \sigma^2 f_{\text{loc}}^2}\cos\Phi\bigr]$ | $\exp\!\left(-2\pi^2 \sigma^2 (f_x^2 + f_y^2)\right)$ | **`-42.7 dB`** (`H = 0.0073`) | **`-42.7 dB`** (`H = 0.0073`) | **`1`** |

#### Two Crucial Engineering Findings from This Table

1. **Code Audit Discovery (`scene_fresnel.rs:115-118`):** The shipped prefilter in `scene_fresnel.rs` evaluates two horizontal offsets `(x - dx * 0.25, y)` and `(x + dx * 0.25, y)` (`2 × 1` box), which places an exact spectral zero at $f_x = f_{s,x}$ and strongly attenuates horizontal aliasing (`-15.4 dB`), **but provides `0 dB` attenuation for vertical wavevectors** ($f_x = 0, f_y = f_{\max}$, directly above and below the TX–RX midpoint along $\pm Y$). Upgrading to full `2 × 2` box taps `(x ± dx/4, y ± dy/4)` closes the $Y$-axis moiré gap (`-16.2 dB` along $Y$, `-18.8 dB` on diagonals) at `2×` vertex evaluation cost.
2. **Closed-Form Analytical Gaussian Prefiltering at `1×` Cost (Zero Phase Reversal!):**
   Observe that `FresnelLinkModel::evaluate_field` ([fresnel.rs](../../crates/seefi-core/src/fresnel.rs#L193)) **already computes** `grad_norm` $= \frac{1}{2}\|\hat{\mathbf{u}}_1 + \hat{\mathbf{u}}_2\|_2 = \cos(\beta / 2)$! Thus the exact local spatial frequency $f_{\text{loc}} = \frac{2}{\lambda}\,\text{grad\_norm}$ is already sitting in a register. Convolving a locally planar cosine wave with a normalized 2D isotropic Gaussian filter $g_\sigma(\mathbf{r}) = \frac{1}{2\pi\sigma^2} e^{-\|\mathbf{r}\|^2/(2\sigma^2)}$ yields the exact closed-form damped fringe:

   $$\bar{F}(\mathbf{r}, t) = \frac{1}{2}\Bigl(1 + \exp\!\bigl(-2\pi^2 \sigma^2 f_{\text{loc}}(\mathbf{r})^2\bigr)\cos\Phi(\mathbf{r}, t)\Bigr)$$

   With $\sigma = 0.45 \max(\Delta x, \Delta y) = 3.07\text{ cm}$:
   - On the **1st Fresnel zone** midpoint ($b_1 = 0.39\text{ m}$, $d = 4.87\text{ m}$), $\cos(\beta/2) = 0.158 \implies f_{\text{loc}} = 2.57\text{ m}^{-1} \implies e^{-2\pi^2 \sigma^2 f_{\text{loc}}^2} = \mathbf{0.884}$ (**88.4% crisp contrast preserved** on physically resolved inner Fresnel zones!).
   - In the **outer sub-Nyquist region** ($f_{\text{loc}} = 16.26\text{ m}^{-1}$), attenuation reaches **`-42.7 dB`** (`0.73%` residual) with **strictly positive transfer gain** (unlike $\cos$ and $\operatorname{sinc}$ sidelobes, which flip sign and invert dark/bright fringe polarity!)—all in **one** `evaluate_field` call per vertex instead of `4`!

Finally, rasterizing the prefiltered vertex values onto screen pixels via Gouraud barycentric interpolation (`draw_quad_alpha_gouraud`) applies a piecewise-linear Bartlett reconstruction filter whose frequency response along grid axes is $H_{\text{rec}}(f_x, f_y) \approx \operatorname{sinc}^2(f_x \Delta x)\operatorname{sinc}^2(f_y \Delta y)$, suppressing grid-mesh staircasing and smoothly reconstructing the band-limited confocal ellipses without per-pixel trigonometric shaders.

### 5.3 Lossless Scientific PNG Encoding: RFC 2083 Adaptive Filtering & RFC 1951 LZ77

Lossy codecs (JPEG, WebP-lossy, AVIF-lossy) are disqualified for scientific RF metrology: $8 \times 8$ block DCT quantization injects Gibbs ringing around `1 px` narrowband CW tracks, blurs `45°` gap hatches, alters verified Oklab colors, and breaks deterministic `SHA-256` receipt auditing. SeeFi therefore implements a **complete, zero-dependency, standards-compliant RFC 2083 PNG + RFC 1950 zlib + RFC 1951 DEFLATE encoder** in `260` lines of `#![forbid(unsafe_code)]` Rust ([render.rs](../../crates/seefi-core/src/render.rs#L2053-L2313)).

#### Adaptive `Sub` / `Up` Scanline Prediction & Laplace Entropy Proof

For each RGB24 scanline $y \in \{0, \dots, H-1\}$ of length $B = 3W$ bytes, RFC 2083 prepends a `1`-byte filter selector transforming raw byte $x_{y, i}$ into a modular residual $d_{y, i} \in \mathbb{Z}/256\mathbb{Z}$:

- **Filter 1 (`Sub`):** $d^{\text{sub}}_{y, i} = (x_{y, i} - x_{y, i-3}) \bmod 256$ (horizontal same-channel decorrelation; optimal for anodized header/footer bars, horizontal graticules, smooth noise baselines, and shaded plinths).
- **Filter 2 (`Up`):** $d^{\text{up}}_{y, i} = (x_{y, i} - x_{y-1, i}) \bmod 256$ (vertical same-channel decorrelation; **massively effective on time-faithful RF waterfalls**, where one sweep row spans $k = \lfloor \Delta t_{\text{sweep}} / \Delta t_{\text{px}} \rfloor$ vertical scanlines—collapsing $k-1$ out of every $k$ scanlines into **all `0x00` bytes**—and where steady CW carriers form vertically correlated columns!).

To choose between `Sub` and `Up` per scanline without running full DEFLATE twice, `encode_png_rgb24` (`render.rs:2082-2083`) minimizes the **Minimum Sum of Absolute Differences (MSAD)** over the signed residue ring $\mathbb{Z}/256\mathbb{Z} \cong [-128, 127]$:

$$S_{\text{filt}}(y) = \sum_{i=0}^{3W-1} \min\bigl(d_{y, i},\; (256 - d_{y, i}) \bmod 256\bigr) = \sum_{i=0}^{3W-1} |r_{y, i}|, \qquad r_{y, i} \in [-128, 127]$$

**Information-Theoretic Justification:** Empirical scanline prediction residuals closely follow a zero-mean symmetric **Laplace distribution** $p(r) = \frac{1}{2b} e^{-|r|/b}$, whose maximum-likelihood scale parameter is $\hat{b} = \frac{1}{3W} \sum |r_i| = S_{\text{filt}} / (3W)$ and whose Shannon differential entropy $h(R) = \log_2(2 e b)$ increases strictly monotonically with $S_{\text{filt}}$. Minimizing MSAD is therefore the exact linear-time Maximum-Likelihood surrogate for minimizing first-order residual entropy!

#### Stochastic RF Noise Variance-Doubling Trap & Why Filter 0 (`None`) Helps

Here is a non-obvious signal-processing subtlety specific to **stochastic RF waterfall imagery**: on a scanline where a *new* sweep begins (no vertical repetition from row $y-1$) and the horizontal spectrum is dominated by uncorrelated thermal Rayleigh/Gaussian noise bins ($X_i \stackrel{\text{i.i.d.}}{\sim} (\mu, \sigma^2)$):

$$\operatorname{Var}(X_i - X_{i-3}) = \operatorname{Var}(X_i) + \operatorname{Var}(X_{i-3}) = 2\sigma^2 \implies h(D^{\text{sub}}) - h(X) = \frac{1}{2}\log_2(2) = \mathbf{+0.50\text{ bits/byte}}$$

That is, **both `Sub` and `Up` strictly INCREASE entropy by `+0.50 bits/byte`** on genuinely independent thermal noise transitions! Adding RFC 2083 **Filter 0 (`None`)** to the per-row heuristic (or selecting `None` whenever `min(sub_score, up_score)` exceeds raw byte variance / dispersion) eliminates variance-doubling on unrepeated noisy waterfall rows while keeping `Up`'s `0x00`-collapse on repeated rows!

#### RFC 1951 Fixed-Huffman Asymmetry & LZ77 Complexity Analysis

SeeFi emits a single `BFINAL = 1`, `BTYPE = 01` (**Fixed Huffman**) DEFLATE block (`encode_zlib_fixed_huffman`, `render.rs:2171-2284`) using a `15`-bit (`32,768`-slot, `128 KiB`, L2-resident) direct-mapped 3-byte hash table (`h = ((a << 10) ^ (b << 5) ^ c) & 0x7FFF`), `MAX_DIST = 32,768`, and `MAX_MATCH = 258`:

1. **Strict $\mathcal{O}(N)$ Worst-Case Complexity:** Because each hash bucket stores a single most-recent position (`head[h] = i as u32`) with no linked hash chain, every byte is inspected at most twice (once during match extension, once during hash insertion)—guaranteeing strictly linear, jitter-free encoding latency even on adversarial periodic inputs.
2. **Explosive Compression on `Up`-Filtered Waterfall & Chrome Runs:** On a repeated waterfall scanline collapsed by `Up` to `0x00` bytes, the LZ77 matcher emits back-references at `dist = 1`, `len = 258`:
   - Length symbol `285` (`8` fixed-Huffman bits, `0` extra bits) + Distance symbol `0` (`5` bits, `0` extra bits) = **`13` bits for `258` bytes** = **`0.0504 bits/byte`** (**`158.8×` compression ratio**)!
3. **The Fixed-Huffman Signed-Residual Asymmetry:** Inspect RFC 1951 §3.2.6 fixed literal code lengths (`BitWriter::write_fixed_litlen`, `render.rs:2152-2160`):
   - Symbols `0..=143` (small **positive** residuals `0, +1, +2, +3, ...`): **`8` bits/byte**.
   - Symbols `144..=255` (small **negative** residuals `-1 = 255, -2 = 254, -3 = 253, ...`): **`9` bits/byte**!
   On symmetric zero-mean stochastic RF noise residuals where half the unmatched literals are negative, fixed Huffman pays an average **`8.5` bits/literal** (`+6.25%` expansion on pure unmatched noise) compared to **Dynamic Huffman (`BTYPE = 10`)**, which assigns short `3–5` bit codes symmetrically to both `{0, 1, 2, 3}` and `{255, 254, 253}`—reducing stochastic waterfall PNG file sizes by an estimated `18%–30%` while remaining 100% pure Rust and deterministic.

#### Empirical Compression Ratios Achieved by SeeFi's Zero-Dep Encoder

Verified on the deterministic Gate G1 artifacts in [visual-verification.md](../visual-verification.md):

| Artifact | Resolution | Raw RGB24 Size | SeeFi Pure-Rust PNG Size | Compression Ratio | Bits / Pixel | Dominant Compression Mechanism |
|---|---:|---:|---:|---:|---:|---|
| [hero.png](../assets/hero.png) | `1440 × 860` | `3,715,200 B` | `926 KB` | **`4.01×`** | `1.99 bpp` | `Up` collapse on repeated sweeps + `Sub` on chrome |
| [paused-hop-gap.png](../assets/paused-hop-gap.png) | `1440 × 860` | `3,715,200 B` | `734 KB` | **`5.06×`** | `1.58 bpp` | Longer time-scale sweep repeat + regular `45°` gap hatch |
| [zoomed-hop-help.png](../assets/zoomed-hop-help.png) | `1440 × 860` | `3,715,200 B` | `292 KB` | **`12.73×`** | `1.89 bpp` | Translucent modal flat fills + wider frequency bin spans |
| [high-contrast-mono.png](../assets/high-contrast-mono.png) | `800 × 600` | `1,440,000 B` | `347 KB` | **`4.15×`** | `1.93 bpp` | Identical R=G=B triplets (`dist = 1` / `Sub = 0`) |

#### Exact Checksum Throughput Bottlenecks (`adler32` & `crc32`)

Finally, profiling `encode_png_rgb24` exposes two textbook safe-Rust CPU traps in `render.rs:2286-2313`:
- **`adler32` (`render.rs:2290-2293`):** Performs **two 32-bit modulo divisions (`% 65_521`) on every single byte** (`7.43 million` integer divisions for a `1440 × 860` frame!). Using Adler's classic deferred-modulo chunking of `NMAX = 5552` bytes (proved tight by $65520 \cdot 5553 + 255 \cdot \frac{5552 \cdot 5553}{2} = 4{,}294{,}467{,}600 < 2^{32} - 1 < 4{,}295{,}949{,}135$) cuts modulo operations by **`5,552×`** with bit-exact output!
- **`write_png_chunk` CRC-32 (`render.rs:2301-2311`):** Executes an **8-iteration bit-by-bit branchy loop** per byte (`~7.4 million` iterations on `hero.png`). A `const` `256`-entry `[u32; 256]` lookup table (`1 KiB`, L1-resident, generated at compile time via `const fn`) reduces CRC-32 to **one table lookup + one XOR + one shift per byte** (`~8×–12×` speedup, 100% `#![forbid(unsafe_code)]`, bit-exact IEEE 802.3 polynomial `0xEDB8_8320`).

---

## 6. Concrete `#![forbid(unsafe_code)]` Optimization Roadmap for SeeFi

Synthesizing all five theoretical analyses into concrete, zero-dependency, safe-Rust engineering upgrades ordered by **impact-to-complexity ratio**:

| Priority | Target Module | Exact Safe-Rust Upgrade | Eliminated Bottleneck | Expected Impact (Analytical) |
|---:|---|---|---|---|
| **P0** | [render3d.rs](../../crates/seefi-core/src/render3d.rs) | **Switch `zbuf` to affine reciprocal depth $q = 1/z$** (init `0.0`, test `q > zbuf[i]`, relative bias $q_{\text{line}} = q(1 + \epsilon)$) | Eliminates `0.973 m` floor-slab depth warp + grazing Z-fighting across `8°–82°` pitch | **Exact projective geometry** at `0` extra inner-loop cycles |
| **P0** | [render.rs](../../crates/seefi-core/src/render.rs), [render3d.rs](../../crates/seefi-core/src/render3d.rs), [seefi-ui](../../crates/seefi-ui/src/main.rs) | **Persistent reusable `FrameBuffer` / `Canvas3D` scratch buffers** + skip redundant `FrameBuffer::new` fill under 3D viewport | Eliminates `~2,100–3,500` OS 4 KiB page faults + `3.4 MiB` dead write per frame | **`-2.0 to -4.5 ms/frame`** across all 2D & 3D modes |
| **P1** | [render.rs](../../crates/seefi-core/src/render.rs), [render3d.rs](../../crates/seefi-core/src/render3d.rs) | **Native `Vec<u32>` (`0x00RRGGBB`) internal framebuffer** (pack RGB24 only inside `to_png_bytes`) | Eliminates `3×` byte load/store splits, `i * 3` math, and `write_xrgb_u32` swizzle | **`1.4×–1.8×`** faster pixel writes + direct `memcpy` blit |
| **P1** | [scene_fresnel.rs](../../crates/seefi-core/src/scene_fresnel.rs), [fresnel.rs](../../crates/seefi-core/src/fresnel.rs) | **Analytical isotropic Gaussian prefilter** $e^{-2\pi^2\sigma^2 f_{\text{loc}}^2}$ using existing `grad_norm` (or full `2×2` box taps) | Eliminates $Y$-axis moiré (`-42.7 dB` isotropic) + cuts `evaluate_field` calls by `2×` | **`-3.5 ms/frame`** on Mode 5 + zero wagon-wheel reversal |
| **P1** | [font.rs](../../crates/seefi-core/src/font.rs), [render.rs](../../crates/seefi-core/src/render.rs) | **Hoist scaled glyph segments + `inv_len_sq` + AABB** outside `(py, px)` loop; replace `.hypot()` with `(dx*dx+dy*dy).sqrt()` + squared-radius ring guard | Eliminates `100%` of inner-loop FP divisions in text + `~80–91%` of `hypot` calls | **`4×–6×`** faster text/reticle rendering + strict cross-OS bit exactness |
| **P2** | [render3d.rs](../../crates/seefi-core/src/render3d.rs) | **Deferred scalar `vol_accum: Vec<f32>` splat pass + zero-boundary Gaussian LUT $K_{\text{smooth}}$ + soft depth fade** | Eliminates gamma-sRGB over-brightening, channel-clip hue twist, halo seams, and `3×` splat write traffic | **Exact Oklab/Mono photometric identity** + `~2×` faster RTI clouds |
| **P2** | [render3d.rs](../../crates/seefi-core/src/render3d.rs) | **Watertight `28.4` fixed-point top-left Pineda rasterizer** with 4-wide `[f32; 4]` auto-vectorized inner span | Eliminates translucent diagonal double-blend seams + leverages SSE2/AVX2/NEON in safe Rust | **`2.5×–4×`** faster `raster_tri_z` (bringing 3D Terrain & RTI well under `16.6 ms` @ `60 Hz`!) |
| **P3** | [render.rs](../../crates/seefi-core/src/render.rs) | **`const` 256-entry CRC-32 LUT + `NMAX = 5552` deferred-modulo Adler-32** + Filter 0 (`None`) + optional RFC 1951 Dynamic Huffman (`BTYPE=10`) | Eliminates `7.4M` divisions & bit loops per PNG; removes `+0.5 bit/B` negative-residual asymmetry | **`4×–6×`** faster PNG encoding + **`18%–30%`** smaller lossless stills |

With `P0` through `P2` implemented entirely inside zero-dependency safe Rust, all **five** interactive instrument views—2D Spectrum + Waterfall and all four 3D electromagnetic/tomographic scenes—sustain locked **`60 Hz` (`< 16.6 ms` `p99`)** on a single CPU core with **zero GPU shaders, zero `unsafe` blocks, zero external math/graphics/font/PNG crates, and bit-exact CI-to-desktop metrology parity**.

### 6.1 Reference `#![forbid(unsafe_code)]` Kernel Patterns for `seefi-core`

The four compact, allocation-free safe-Rust patterns below directly operationalize the highest-impact upgrades from Sections 2–5 without introducing a single crate or `unsafe` block.

#### Pattern A — Exact Reciprocal-Depth (`1/z`) 4-Wide Auto-Vectorized Pineda Span

```rust
/// 4-wide safe-Rust Pineda span stepping using exact affine reciprocal depth `q = 1 / z`.
/// `zbuf` is initialized to `0.0_f32`; depth test passes iff `q > zbuf[i]`.
#[inline]
fn raster_span_4wide_inv_z(
    px_start: usize,
    px_end: usize,
    row_z: &mut [f32],
    row_xrgb: &mut [u32],
    mut w0: f32,
    mut w1: f32,
    dw0_dx: f32,
    dw1_dx: f32,
    q0: f32,
    dq1: f32,
    dq2: f32,
    c: (f32, f32, f32, f32, f32, f32, f32, f32, f32), // (r0,g0,b0, dr1,dg1,db1, dr2,dg2,db2)
) {
    let mut px = px_start;
    let step4_w0 = 4.0 * dw0_dx;
    let step4_w1 = 4.0 * dw1_dx;

    while px + 4 <= px_end {
        let w0v = [w0, w0 + dw0_dx, w0 + 2.0 * dw0_dx, w0 + 3.0 * dw0_dx];
        let w1v = [w1, w1 + dw1_dx, w1 + 2.0 * dw1_dx, w1 + 3.0 * dw1_dx];
        let mut inside = [false; 4];
        let mut any = false;
        for k in 0..4 {
            let w2 = 1.0 - w0v[k] - w1v[k];
            let ok = w0v[k] >= 0.0 && w1v[k] >= 0.0 && w2 >= 0.0;
            inside[k] = ok;
            any |= ok;
        }
        if any {
            let z_slice = &mut row_z[px..px + 4];
            let p_slice = &mut row_xrgb[px..px + 4];
            for k in 0..4 {
                if inside[k] {
                    let w2 = 1.0 - w0v[k] - w1v[k];
                    let q = q0 + w1v[k] * dq1 + w2 * dq2;
                    if q > z_slice[k] {
                        z_slice[k] = q;
                        let r = (c.0 + w1v[k] * c.3 + w2 * c.6 + 0.5).clamp(0.0, 255.0) as u32;
                        let g = (c.1 + w1v[k] * c.4 + w2 * c.7 + 0.5).clamp(0.0, 255.0) as u32;
                        let b = (c.2 + w1v[k] * c.5 + w2 * c.8 + 0.5).clamp(0.0, 255.0) as u32;
                        p_slice[k] = (r << 16) | (g << 8) | b;
                    }
                }
            }
        }
        w0 += step4_w0;
        w1 += step4_w1;
        px += 4;
    }
    // Scalar tail for remaining 0..3 pixels omitted for brevity.
    let _ = (px, px_end, row_z, row_xrgb, w0, w1, q0, dq1, dq2, c);
}
```

#### Pattern B — Zero-Division Pre-Scaled Stack Segment SDF (`font.rs`)

```rust
#[derive(Clone, Copy)]
struct PreSeg {
    ax: f32,
    ay: f32,
    dx: f32,
    dy: f32,
    inv_len_sq: f32,
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
}

#[inline]
fn dist_sq_preseg(px: f32, py: f32, s: &PreSeg) -> f32 {
    let rx = px - s.ax;
    let ry = py - s.ay;
    let t = ((rx * s.dx + ry * s.dy) * s.inv_len_sq).clamp(0.0, 1.0);
    let ex = rx - t * s.dx;
    let ey = ry - t * s.dy;
    ex * ex + ey * ey
}
// Every glyph in `font.rs` has <= 16 segments (`'@'` = 16), so `[PreSeg; 16]` lives on the stack
// with zero heap allocation, zero inner-loop FP divisions, and per-segment AABB early skip.
```

#### Pattern C — Zero-Boundary `K_smooth` LUT + Closed-Form Isotropic Wavefield Prefilter

```rust
/// Shifted Gaussian LUT with exact C0 zero boundary `K_smooth(1.0) = 0.0` (1 KiB, L1-resident).
fn build_smooth_gaussian_lut(sigma_u: f32) -> [f32; 256] {
    let inv_2s2 = 1.0 / (2.0 * sigma_u * sigma_u);
    let edge = (-inv_2s2).exp();
    let norm = 1.0 / (1.0 - edge);
    let mut lut = [0.0_f32; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        let u = (i as f32) / 255.0;
        *slot = (((-u * inv_2s2).exp() - edge) * norm).max(0.0);
    }
    lut
}

/// Closed-form isotropic Gaussian band-limiter for 2.437 GHz Fresnel floor grids (1x eval cost).
#[inline]
fn bandlimited_fringe(phase_rad: f32, grad_norm: f32, wavelength_m: f32, grid_step_m: f32) -> f32 {
    let f_loc = (2.0 / wavelength_m) * grad_norm; // cycles/m in [0, 2/lambda]
    let sigma = 0.45 * grid_step_m;
    let damping = (-2.0 * core::f32::consts::PI * core::f32::consts::PI * sigma * sigma * f_loc * f_loc).exp();
    0.5 * (1.0 + damping * phase_rad.cos())
}
```

#### Pattern D — Deferred-Modulo Adler-32 (`NMAX = 5552`) & Compile-Time `const` CRC-32 (`render.rs`)

```rust
const CRC32_TABLE: [u32; 256] = {
    let mut tbl = [0u32; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut c = i as u32;
        let mut bit = 0;
        while bit < 8 {
            c = if (c & 1) != 0 { (c >> 1) ^ 0xedb8_8320 } else { c >> 1 };
            bit += 1;
        }
        tbl[i] = c;
        i += 1;
    }
    tbl
};

/// Bit-exact RFC 1950 Adler-32 with tightest u32 overflow-free chunking (`NMAX = 5552`).
fn adler32_fast(data: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    const NMAX: usize = 5_552;
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for chunk in data.chunks(NMAX) {
        for &b in chunk {
            s1 += u32::from(b);
            s2 += s1;
        }
        s1 %= MOD;
        s2 %= MOD;
    }
    (s2 << 16) | s1
}
```

---

## 7. References

1. **Blinn, J. F., & Newell, M. E. (1978).** Clipping using homogeneous coordinates. *ACM SIGGRAPH Computer Graphics*, 12(3), 245–251.
2. **Blinn, J. F. (1992).** Hyperbolic interpolation. *IEEE Computer Graphics and Applications*, 12(4), 89–94.
3. **Cody, W. J., & Waite, W. (1980).** *Software Manual for the Elementary Functions*. Prentice-Hall.
4. **Deutsch, P. (1996a).** *ZLIB Compressed Data Format Specification version 3.3* (RFC 1950). IETF.
5. **Deutsch, P. (1996b).** *DEFLATE Compressed Data Format Specification version 1.3* (RFC 1951). IETF.
6. **Boutell, T., et al. (1997).** *PNG (Portable Network Graphics) Specification Version 1.0* (RFC 2083). IETF / W3C.
7. **Giesen, F. (2011).** *A Trip Through the Graphics Pipeline 2011* (Part 6: Triangle rasterization in practice & fixed-point top-left fill rules). Technical monograph series.
8. **Heckbert, P. S., & Moreton, H. P. (1991).** Interpolation for polygon texture mapping and shading. In *State of the Art in Computer Graphics* (pp. 101–111). Springer.
9. **IEEE Computer Society (2019).** *IEEE Standard for Floating-Point Arithmetic* (IEEE Std 754-2019).
10. **Levoy, M. (1988).** Display of surfaces from volume data. *IEEE Computer Graphics and Applications*, 8(3), 29–37.
11. **Lorach, T. (2007).** Soft particles. *NVIDIA Direct3D 10 SDK Whitepaper*.
12. **Machado, G. M., Oliveira, M. M., & Fernandes, L. A. F. (2009).** A physiologically-based model for simulation of color vision deficiency. *IEEE Transactions on Visualization and Computer Graphics*, 15(6), 1291–1298.
13. **Max, N. (1995).** Optical models for direct volume rendering. *IEEE Transactions on Visualization and Computer Graphics*, 1(2), 99–108.
14. **Muller, J.-M. (2016).** *Elementary Functions: Algorithms and Implementation* (3rd ed.). Birkhäuser.
15. **Muller, J.-M., Brunie, N., de Dinechin, F., Jeannerod, C.-P., Joldes, M., Lefèvre, V., Melquiond, G., Revol, N., & Torres, S. (2018).** *Handbook of Floating-Point Arithmetic* (2nd ed.). Birkhäuser.
16. **Ottosson, B. (2020).** A perceptual color space for image processing (Oklab). Technical publication.
17. **Pineda, J. (1988).** A parallel algorithm for polygon rasterization. *ACM SIGGRAPH Computer Graphics*, 22(4), 17–20.
18. **Quílez, I. (2014).** *2D Distance Functions* (exact rounded-box, segment, and annular SDF derivations). Technical reference.
19. **Reed, N. (2015).** Depth precision visualized (reverse-Z IEEE-754 floating-point depth buffers). *NVIDIA Developer Technical Blog*.
20. **Shannon, C. E. (1949).** Communication in the presence of noise. *Proceedings of the IRE*, 37(1), 10–21.
21. **Sutherland, I. E., & Hodgman, G. W. (1974).** Reentrant polygon clipping. *Communications of the ACM*, 17(1), 32–42.
22. **Upchurch, P., & Desbrun, M. (2012).** Tightening the precision of perspective rendering. *Journal of Graphics Tools*, 16(1), 40–56.
23. **Westover, L. (1990).** Footprint evaluation for volume rendering. *ACM SIGGRAPH Computer Graphics*, 24(4), 367–376.
24. **Williams, S., Waterman, A., & Patterson, D. (2009).** Roofline: An insightful visual performance model for multicore architectures. *Communications of the ACM*, 52(4), 65–76.
25. **Wilson, J., & Patwari, N. (2010).** Radio tomographic imaging with wireless networks. *IEEE Transactions on Mobile Computing*, 9(5), 621–632.
26. **Woo, M., Neider, J., Davis, T., & Shreiner, D. (1999).** *OpenGL Programming Guide* (3rd ed., polygon offset & depth-bias formulation). Addison-Wesley.
27. **Zwicker, M., Pfister, H., van Baar, J., & Gross, M. (2001).** EWA volume splatting. *IEEE Visualization (VIS 2001)*, 29–36.
