# fitsview — Phased Build Plan

This is the execution plan `fitsview` was built from, kept as the record of how
and why. It is self-contained: a developer can pick it up and continue phase by
phase without other context. Each phase ends with a checklist of acceptance
criteria, and what the phase actually produced, including what went wrong, is
written up beneath it.

For what the application does and how to build it, see
[README.md](README.md).

---

## 0. Product Summary

**Status:** Phases 0 to 16 complete. Phases 0 to 9 delivered the application as
originally specified; 10 to 15 improved its speed and added what turns a viewer
into a culling tool, ending with the star measurements astrophotographers
actually judge frames by.

Two gaps remain that need a human rather than more code: the application has
never been tried against real capture files, and the manual checklist has never
been run on Linux or Windows. See section 10.

| Phase | State |
|-------|-------|
| 0 — Bootstrap | Done |
| 1 — FITS reader | Done |
| 2 — Minimal viewer | Done |
| 3 — Folder browsing | Done |
| 4 — Delete, rename, flag | Done |
| 5 — Stretch | Done |
| 6 — Dark calibration | Done |
| 7 — Flat calibration | Done |
| 8 — Packaging | Done |
| 9 — Debayering | Done |
| 10 — Measure the display path | Done |
| 11 — True full-resolution zoom | Done |
| 12 — Faster colour, fewer copies | Done |
| 13 — Frame quality measures | Done |
| 14 — Readouts | Done |
| 15 — Star detection | Done |
| 16 — Faster star detection | Done |
| 17 — Stacking | In progress |

Keep this table current. Phase 0 is project bootstrap; phases 1 through 9
deliver the requirements below, and phases 10 onwards improve on them.

| # | Requirement | Phase |
|---|-------------|-------|
| a | Open FITS files quickly. Performance is the top priority. | 1, 2 |
| b | Open a folder of FITS files; ignore non-FITS files. | 3 |
| c1 | Delete files with a toggle button **and** a keyboard shortcut. | 4 |
| c2 | Rename files quickly. | 4 |
| d | Flag images to "keep". Flagged files need extra confirmation before deletion. | 4 |
| e | Button to apply a standard astro stretch to all viewed images; can be turned off. | 5 |
| f | Dark-frame calibration applied to all files in the folder. | 6 |
| g | Flat-frame calibration applied to all files in the folder. | 7 |
| h | Show one-shot colour frames in colour. | 9 |

---

## 1. Rules for the Builder (read before writing any code)

These rules apply to **every** phase. They override anything else in this document.

### 1.1 No `unsafe`

- Put `#![forbid(unsafe_code)]` at the top of `lib.rs` and `main.rs` in **both** crates. The compiler will then refuse any `unsafe` block.
- Do **not** use `memmap2`, raw pointer casts, `transmute`, `from_raw_parts`, or `bytemuck::cast_slice` in our code. Use the safe patterns in section 5.3 instead. They are fast enough.
- Dependencies may contain their own audited `unsafe` (e.g. `wgpu`, `rayon`). That is acceptable. Prefer a crate that declares `#![forbid(unsafe_code)]` when two crates do the same job.
- The `forbid` attribute is the real guarantee; a CI step also greps the source for the word `unsafe`. `cargo geiger` gives a dependency-tree view and is nice to have, but it is unmaintained and may fail to build. Do not block a phase on it.
- If you believe a task is **impossible or unreasonably slow** without `unsafe`, **stop and ask the maintainer** (see 1.2). Include: what you tried, a benchmark number for the safe version, and the expected gain. Do not write the `unsafe` code before asking.

### 1.2 Always ask before …

Stop and ask the maintainer (do not guess, do not proceed) before any of the following:

| Situation | What to say when asking |
|-----------|-------------------------|
| Using `unsafe` anywhere | Why, safe alternative tried, measured numbers. |
| Adding a crate that is not in the library table (section 3) | Crate name, version, what it replaces, its `unsafe` status, download count. |
| Changing the GUI framework, FITS reader strategy, or repo layout | What and why. |
| Hard-deleting, overwriting, or moving any of the user's image files outside the documented behaviour (trash-only deletes, `_cal.fits` exports) | Exactly which files. |
| Changing the sidecar `.fitsview.json` format after Phase 4 ships | Old and new schema, migration. |
| Skipping or weakening a test, or marking a test `#[ignore]` | Which test and why. |
| Deviating from a phase's acceptance criteria | Which criterion and why. |

Format the question as a short list: **what you want to do, why, the alternatives, your recommendation.** Then wait.

### 1.3 Always write tests

- **Every** new public function in `fits-core` gets at least one unit test in the same file (`#[cfg(test)] mod tests`).
- **Every** action in `actions.rs` (delete, rename, flag, sidecar read/write) gets an integration test using a `tempfile::TempDir`.
- Every phase's acceptance checklist is turned into tests where a test is possible. If a criterion can only be verified by hand (e.g. "dialog appears"), write a manual test note in `docs/manual-tests.md` and tick it off.
- Bug fixes come with a regression test that fails before the fix and passes after.
- Keep the GUI thin. All state transitions live in plain structs (`app::Model`, `folder::Folder`, `loader::Cache`) that can be tested **without** creating a window. Rendering code only reads that state and forwards input events to it.
- Tests must be deterministic and must not depend on files outside the repo. Generate FITS data with the synthetic generator in `fits-core/src/testutil.rs` (see 5.4).
- `cargo test --workspace` must be green on Linux, macOS, and Windows before a phase is considered done.
- Use `cargo clippy --workspace --all-targets -- -D warnings` and `cargo fmt --check` as part of "tests pass".

### 1.4 Be thorough

- Read the whole phase before starting it. Read the FITS primer (section 4) before Phase 1.
- Handle every error path with a typed error; never `unwrap()`/`expect()` on data that came from a file, a dialog, or the user.
- Log timing for load, convert, stretch, texture upload with `log::debug!` so performance regressions are visible.
- When a phase is done, write a short summary: what was built, what tests exist, measured timings, and open questions.
- One commit (or one pull request) per phase, with the phase number in the subject, e.g. `Phase 2: minimal viewer with zoom and pan`. Commit messages describe the change and nothing else: no tool, generator, or authorship footers.

---

## 2. Architecture

### 2.1 Layer diagram

```mermaid
flowchart TB
    subgraph UI["UI layer: egui, no business logic"]
        TB[toolbar.rs]
        FL[filelist.rs]
        VW[viewer.rs]
        DG[dialogs.rs<br/>rename / confirm / help / calibration]
    end

    subgraph MODEL["Application model: pure state, unit tested"]
        APP[app.rs<br/>Model: selection, view state,<br/>toggles, toasts]
        FO[folder.rs<br/>Folder, FileEntry, scan, natural sort]
        AC[actions.rs<br/>delete / rename / flag / sidecar]
        LD[loader.rs<br/>worker thread, LRU cache, prefetch]
        TX[texture.rs<br/>f32 → ColorImage → TextureHandle]
    end

    subgraph CORE["fits-core library: no GUI dependencies, no unsafe"]
        HD[header.rs]
        RD[reader.rs<br/>read_fits / write_fits]
        IM[image.rs<br/>FitsImage, pixel conversion]
        ST[stretch.rs<br/>MTF auto-stretch, LUT]
        CB[calib.rs<br/>master median, dark subtract, flat divide]
        TU[testutil.rs<br/>synthetic FITS generator]
    end

    subgraph OS["Operating system"]
        FS[(File system)]
        TR[(Trash / Recycle bin)]
        GPU[(GPU via wgpu)]
        DLG[(Native dialogs)]
    end

    TB & FL & VW & DG --> APP
    APP --> FO & AC & LD & TX
    LD --> RD
    LD --> CB
    TX --> ST
    RD --> HD & IM
    CB --> IM
    RD --> FS
    AC --> FS & TR
    TX --> GPU
    TB --> DLG
```

### 2.2 Display pipeline (what happens per image)

```mermaid
flowchart LR
    F[FITS file on disk] -->|std::fs::read| B[Vec&lt;u8&gt;]
    B -->|header.rs| H[FitsHeader + data offset]
    B -->|image.rs<br/>rayon, from_be_bytes| I[FitsImage f32<br/>+ min/max]
    I -->|calib.rs<br/>optional, Phase 6/7| C[Calibrated FitsImage]
    C -->|stretch.rs<br/>optional, 64K LUT| L[u8 mapping]
    L -->|texture.rs<br/>+ downsample if &gt; 4096px| CI[egui ColorImage]
    CI -->|ctx.load_texture| T[TextureHandle]
    T --> V[viewer.rs draws quad<br/>with zoom / pan]
```

Caches sit at three points, all bounded LRU keyed by path:
`raw FitsImage` (after I), `calibrated FitsImage` (after C, only when calibration is on), and `TextureHandle` (after T, keyed by path + stretch/calibration settings hash).

### 2.3 Threads and channels

```mermaid
sequenceDiagram
    participant UI as UI thread
    participant LW as Loader worker
    participant EW as Export worker

    UI->>LW: Request with path and generation
    Note over LW: read file, parse header, convert pixels on the rayon pool
    LW-->>UI: Response with the decoded image or an error
    Note over UI: poll with try_recv each frame, then request a repaint
    UI->>LW: Prefetch the next and previous files
    UI->>EW: Export job with files, masters, output folder and a cancel flag
    EW-->>UI: Progress, then finished or failed
```

Rules:
- The UI thread never performs file I/O or pixel math larger than a single texture upload.
- Exactly one loader worker. Requests carry a `generation` counter; responses with a stale generation are dropped.
- `rayon`'s global pool is used inside the workers for pixel loops. The UI thread does not call into `rayon`.
- All shared images are `Arc<FitsImage>` (immutable after load). No `Mutex` around pixel data.

### 2.4 Text diagram (for tools that cannot render Mermaid)

```
┌───────────────────────────────────────────────────────────────────┐
│  fitsview (binary)                                                │
│                                                                   │
│  ┌──────────┐ ┌──────────┐ ┌──────────┐ ┌──────────┐             │
│  │ toolbar  │ │ filelist │ │  viewer  │ │ dialogs  │  UI (egui)   │
│  └────┬─────┘ └────┬─────┘ └────┬─────┘ └────┬─────┘             │
│       └────────────┴─────┬──────┴────────────┘                   │
│                          ▼                                        │
│  ┌──────────────────────────────────────────────────────────┐    │
│  │ app.rs  Model (selection, toggles, view state, toasts)   │    │
│  └───┬───────────────┬───────────────┬───────────────┬──────┘    │
│      ▼               ▼               ▼               ▼           │
│  folder.rs       actions.rs      loader.rs       texture.rs      │
│  scan, sort,     delete→trash    worker thread   f32→RGBA        │
│  sidecar         rename, flag    LRU cache       downsample      │
│                                  prefetch        LUT stretch     │
└──────┬───────────────┬───────────────┬───────────────┬──────────┘
       │               │               │               │
       ▼               ▼               ▼               ▼
┌───────────────────────────────────────────────────────────────────┐
│  fits-core (library, no GUI, forbid(unsafe_code))                 │
│  header.rs  reader.rs  image.rs  stretch.rs  calib.rs  testutil   │
└──────┬────────────────────────────────────────────────────────────┘
       ▼
  File system / Trash / GPU (wgpu) / native dialogs (rfd)
```

---

## 3. Suggested Libraries

Do not add crates outside this table without asking (rule 1.2).

**On versions:** these are the versions actually in use as of Phase 2. `egui`
and `eframe` move fast and their `0.x` releases contain breaking changes, so keep
the pair on the same version as each other, and expect to adjust code when
upgrading. `Cargo.lock` is committed.

Cargo's resolver honours the workspace `rust-version`, so a too-low value makes
it silently pick old releases rather than reporting a conflict. Raise
`rust-version` to match, do not work around it.

### 3.1 Runtime dependencies

| Crate | Version | Used in | Purpose | `unsafe` notes | Alternative considered |
|-------|---------|---------|---------|----------------|------------------------|
| `eframe` | 0.35 | fitsview | Window, event loop, persistence (`Storage`), wgpu/glow backend. | Contains unsafe internally (GPU/OS bindings). Unavoidable for any GUI. | `iced` (less mature image viewer story), `tauri` (needs webview + JS), `slint` (licence). |
| `egui` | 0.35 | fitsview | Immediate-mode widgets, `ColorImage`, `TextureHandle`. | Same as above. | — |
| `rayon` | 1.10 | both | Data-parallel pixel loops, parallel reduce for min/max. | Audited unsafe internally; API is safe. | `std::thread::scope` (more code, same result). |
| `rfd` | 0.17 | fitsview | Native open-file / open-folder / message dialogs on all three OSes. | Wraps OS APIs. | `native-dialog` (fewer features). |
| `trash` | 5 | fitsview | Move files to OS trash / recycle bin; restore where supported. | Wraps OS APIs. | `std::fs::remove_file` — rejected: permanent deletion. |
| `serde` + `serde_json` | 1 | fitsview | Read/write `.fitsview.json` sidecar (flags, calibration paths) and `.fitsview-measurements.json` (Phase 18; `float_roundtrip` on, so figures read back exactly). | `forbid(unsafe_code)` in serde_json. | Hand-rolled JSON — rejected. |
| `sysinfo` | 0.39 | fitsview | How much memory the machine has and has free, to decide whether a colour stack fits all at once (Phase 23). Only the `system` feature. It sets the minimum Rust at 1.95. | The platform calls are `unsafe`, kept inside the crate; fitsview's own code stays `forbid(unsafe_code)`. | Reading `/proc/meminfo` and running `sysctl` — covers two systems of three, and Windows has no safe way in the standard library. |
| `natord` | 1.0 | fitsview | Natural sort (`light_2` before `light_10`). Tiny, no deps. | Pure safe Rust. | Hand-written comparator (fine too). |
| `thiserror` | 2 | fits-core | Typed error enums. | Proc-macro, safe. | — |
| `anyhow` | 1 | fitsview | Error propagation in the app. | Safe. | — |
| `log` + `env_logger` | 0.4 / 0.11 | both | Logging with timing info. | Safe. | `tracing` (heavier than needed). |

**Not used, on purpose:**
- `memmap2` — requires `unsafe`. `std::fs::read` into a `Vec<u8>` is used instead; see 5.3 for why this is fast enough.
- `fitsio` — links C `cfitsio`; painful on Windows; unsafe FFI.
- `fitrs` / `fits-rs` — unmaintained, slower, incomplete BITPIX support.
- `bytemuck` — its casts are safe at the API level but are exactly the pattern we want to avoid reasoning about; `from_be_bytes` on chunks is clearer and equally fast.
- `tokio` / async — a single worker thread plus `std::sync::mpsc` is simpler and sufficient.
- `lru` crate — a 30-line `VecDeque`-based LRU in `loader.rs` avoids a dependency and is easier to test.
- `egui-notify` for toasts — a hand-rolled toast list (text + expiry `Instant`) is ~40 lines. May be added later with permission.

### 3.2 Development dependencies

| Crate | Version | Used in | Purpose |
|-------|---------|---------|---------|
| `tempfile` | 3 | both | Temporary directories for file-operation tests. |
| `criterion` | 0.5 | fits-core | Benchmarks for `read_fits`, `convert_pixels`, `compute_stretch`, `build_master_median`. |
| `proptest` | 1 | fits-core | Property tests: header parser never panics on arbitrary 2880-byte blocks; pixel round-trip write→read is identity. |
| `approx` | 0.5 | fits-core | `assert_relative_eq!` for float comparisons in stretch/calibration tests. |

### 3.3 Tooling (not dependencies)

| Tool | Purpose |
|------|---------|
| `cargo clippy`, `cargo fmt` | Required clean before each phase closes. |
| `cargo geiger` | Reports `unsafe` usage in our crates and dependencies. Run per phase. |
| `cargo llvm-cov` | Optional coverage report; aim for > 85 % in `fits-core`. |
| `cargo flamegraph` | Profile before optimising. |
| `cargo-bundle` (macOS), `winres` (Windows) | Phase 8 packaging. Optional. |

### 3.6 Continuous integration

The workflow runs on every push. Four jobs: `checks` (format, lints, the unsafe
guard), `test` (tests and a release build), `docs` (mermaid diagrams), and
`msrv` (the declared minimum Rust version really builds).

**Which platforms run when.** Written while the repository was private, when
Actions minutes billed at 2x for Windows and 10x for macOS, which made those two
roughly 80% of the cost of every push. The repository is public now, and public
repositories are not billed for them. The full matrix therefore runs **only on `main`**. Branches and
pull requests get Linux, which catches nearly everything. To run the full matrix
on a branch:

```bash
gh workflow run CI --ref my-branch
```

Making the repository public would make all of it free and this restriction
unnecessary.

**Check locally before pushing.** A failed run still costs minutes, so run what
CI runs first. The same command appears under Building and Running in
[README.md](README.md):

```bash
./scripts/check.sh
```

**Keep the toolchain current.** `rust-toolchain.toml` names `stable`, and CI
installs whatever stable is newest. If the local toolchain is older, new lints
fail in CI on code that was clean locally, which is exactly what happened
between Rust 1.94 and 1.98. Run `rustup update` before starting work, and
`rustup check` to see whether you are behind.

**Checking a cross-platform build without pushing.** The Windows build broke
once in a way no Linux or macOS job could catch. `cargo check` can compile for
another target without a linker for it:

```bash
rustup target add x86_64-pc-windows-msvc
cargo check --target x86_64-pc-windows-msvc --workspace --all-features
```

**The Windows failure, recorded because the cause is not obvious.** `eframe`
pulls in `wgpu`, whose Direct3D backend shares types with `gpu-allocator`.
`gpu-allocator` declares its dependency on the `windows` crate as a *range*,
`>=0.53, <=0.62`. While the workspace declared a minimum Rust of 1.78, Cargo's
version-aware resolver picked `windows` 0.56 from that range, while `wgpu-hal`
used 0.62. Two incompatible copies of the same Direct3D types meant the
application would not compile on Windows at all. Raising the minimum to 1.92 for
`egui` 0.35 allowed 0.62 to be chosen, but the lock file kept the old choice
until unrelated dependency changes in Phase 4 forced a re-resolve. A fresh
resolve now selects 0.62 for both, so the fix is stable rather than luck; the
committed `Cargo.lock` records it. A second copy of `windows` 0.56 remains in
the graph for the `trash` crate, which is harmless because it shares no types
with the graphics stack.

### 3.4 Summary of fixed decisions

| Concern | Choice | Why |
|---------|--------|-----|
| Language | Rust, stable toolchain, edition 2021, minimum 1.95 | Minimum set by `sysinfo` 0.39 (Phase 23); `egui` 0.35 needs 1.92. |
| `unsafe` | Forbidden in our crates (`#![forbid(unsafe_code)]`) | Rule 1.1. |
| GUI framework | [`egui`](https://crates.io/crates/egui) via [`eframe`](https://crates.io/crates/eframe) | Pure Rust, immediate-mode, one codebase for Linux/macOS/Windows, GPU-backed via `wgpu`, very fast to iterate on. |
| FITS parsing | **Custom minimal reader** (see Phase 1) | Existing crates (`fitsio` needs a C library `cfitsio`; `fitrs` is unmaintained). A hand-written reader for the image subset of FITS is ~300 lines, has no C dependency, no `unsafe`, and is the fastest option. |
| Image data type | `f32` per pixel, single or 3-channel | Covers BITPIX 8/16/32/-32/-64 after conversion; fast SIMD-friendly math. |
| Parallelism | [`rayon`](https://crates.io/crates/rayon) | Parallel pixel conversion, stretch, and calibration. |
| Concurrency | `std::thread` + `std::sync::mpsc` (no async runtime) | Keep it simple. A worker thread loads files; the UI thread never blocks. |
| File I/O | `std::fs::read` into `Vec<u8>` | Safe, one allocation, fast enough (see 5.3). `memmap2` rejected because it needs `unsafe`. |
| Byte order | `from_be_bytes` on fixed-size chunks | FITS data is always big-endian. No extra crate. |
| Native dialogs | [`rfd`](https://crates.io/crates/rfd) | Cross-platform open-file / open-folder dialogs. |
| Trash (soft delete) | [`trash`](https://crates.io/crates/trash) | Deleting moves files to OS trash/recycle bin. Safer than `fs::remove_file`. |
| Logging | `log` + `env_logger` | Standard. |
| Errors | `anyhow` (app) + `thiserror` (library) | Standard. |
| Tests | `cargo test`, with small synthetic FITS files generated in code | No binary fixtures in repo. |

**Do not add** other GUI frameworks, `tokio`, C-dependency crates, or anything using `unsafe` in our code (ask first, rule 1.2).

### 3.5 Repository Layout

```
fitsview/
├── Cargo.toml              # workspace
├── README.md               # what it does, and how to build it
├── phasedbuild.md          # this file
├── crates/
│   ├── fits-core/          # library: FITS parsing, stretch, calibration. NO GUI CODE.
│   │   ├── Cargo.toml
│   │   └── src/
│   │       ├── lib.rs      # #![forbid(unsafe_code)], re-exports
│   │       ├── error.rs    # FitsError
│   │       ├── header.rs   # FITS header parsing
│   │       ├── image.rs    # FitsImage, Geometry, pixel conversion, statistics
│   │       ├── reader.rs   # read_fits, is_fits_path (write_fits in Phase 6)
│   │       ├── stretch.rs  # midtone transfer auto-stretch and lookup tables
│   │       ├── calib.rs    # master frames, dark subtraction, flat division
│   │       ├── debayer.rs  # one-shot colour reconstruction
│   │       └── testutil.rs # synthetic FITS generator (feature "test-util")
│   │   ├── tests/
│   │   │   └── properties.rs   # proptest: parser must never panic
│   │   ├── benches/
│   │   │   └── read.rs         # criterion: decode throughput
│   │   └── examples/
│   │       └── make-sample.rs  # writes sample files for manual testing
│   └── fitsview/           # library + thin binary: the GUI app
│       ├── Cargo.toml
│       ├── src/
│       │   ├── lib.rs      # #![forbid(unsafe_code)], module re-exports
│       │   ├── main.rs     # argument parsing, logging, window setup only
│       │   ├── app.rs      # Model, Action, Loaded: state and its rules
│       │   ├── view.rs     # ViewState: zoom and pan arithmetic
│       │   ├── texture.rs  # f32 image -> egui texture, flip, downsample
│       │   ├── folder.rs   # folder scanning, file list, selection
│       │   ├── loader.rs   # worker thread, bounded LRU cache, prefetch
│       │   ├── natsort.rs  # light_2 sorts before light_10
│       │   ├── crash.rs    # a panic becomes a log and a dialog
│       │   ├── icon.rs     # the window icon, drawn in code
│       │   ├── shortcuts.rs # one list, used by the overlay and --help
│       │   ├── jobs.rs     # background work with progress and cancellation
│       │   ├── actions.rs  # delete / rename / flag, behind the FileOps trait
│       │   ├── sidecar.rs  # .fitsview.json: keep flags stored beside images
│       │   └── ui/
│       │       ├── mod.rs      # FitsViewApp, texture cache
│       │       ├── input.rs    # raw input -> Action, tested directly
│       │       ├── toolbar.rs
│       │       ├── viewer.rs
│       │       ├── filelist.rs
│       │       ├── calibration.rs # the right panel: metadata and calibration
│       │       ├── header.rs  # the metadata section of that panel
│       │       └── dialogs.rs  # confirmation, rename editor, help, toasts
│       └── tests/
│           ├── rendering.rs    # end-to-end: file on disk -> texture
│           └── navigation.rs   # measured: no interface stall, bounded memory
├── docs/
│   └── manual-tests.md     # per-phase manual test checklist for UI-only criteria
├── scripts/
│   ├── check.sh            # everything CI runs, in one command
│   ├── check-unsafe.sh     # unsafe guard, run by CI and locally
│   └── check-modules.sh    # no source file is silently never compiled
├── rust-toolchain.toml     # pins the stable channel plus rustfmt and clippy
├── Cargo.lock              # committed: this workspace produces a binary
└── .github/workflows/ci.yml
```

Rule: `fits-core` must compile and test **without** any GUI dependency. This
keeps parsing, stretching and calibration testable and fast to iterate.

Rule, added in Phase 2: `fitsview` is a **library plus a thin binary**, not a
binary alone. Everything except drawing lives in the library, where it gets
doctests and can be exercised by integration tests in `tests/`. `main.rs` only
parses arguments, starts logging and opens the window.

---

## 4. FITS Format — Minimum You Must Know

A FITS file is a sequence of **HDUs** (Header Data Units). We only need the
**primary HDU** for single images. Some cameras write the image in the first
extension instead; handle that as a fallback.

**Header:**
- Made of 80-byte ASCII "cards". Cards come in 2880-byte blocks.
- Card format: `KEYWORD = value / comment`. Keyword is bytes 0–7, `= ` at bytes 8–9.
- Header ends at a card whose keyword is `END`. Then pad to the next 2880-byte boundary.
- Required keywords for an image: `SIMPLE`, `BITPIX`, `NAXIS`, `NAXIS1`, `NAXIS2`, optionally `NAXIS3`.
- Scaling keywords: `BZERO` (default 0.0), `BSCALE` (default 1.0). Physical value = `BZERO + BSCALE * raw`.
  - Common case: `BITPIX=16`, `BZERO=32768` → this means the data is really unsigned 16-bit.
- `BAYERPAT` (for example `RGGB`) means the file is a one-shot colour raw: a single-channel mosaic taken through a grid of colour filters. Phase 9 reconstructs colour from it; every other phase treats it as the mono frame it physically is, which is correct, since calibration must happen before reconstruction.

**Data:**
- Starts right after the padded header.
- Big-endian. Always, for every BITPIX.
- `BITPIX` values: `8` (u8), `16` (i16), `32` (i32), `64` (i64), `-32` (f32), `-64` (f64).
- Pixel count = `NAXIS1 * NAXIS2 * (NAXIS3 or 1)`. Row-major, `NAXIS1` is width.
- Data section is also padded to a 2880-byte boundary.
- If `NAXIS3 == 3` treat as RGB planes (plane-major: all R, then all G, then all B).

**Row order (important, easy to get wrong):** FITS stores the **bottom** row of the
image first. Screen coordinates put row 0 at the top. So the image must be flipped
vertically for display, or it will appear upside down compared with every other
viewer. Do the flip once, in `texture.rs`, when building the `ColorImage`; leave
`FitsImage.data` in native FITS order so that calibration frames line up with
lights without any flipping. Write a test that asserts the flip happens exactly
once.

**NaN and infinities:** `BITPIX = -32` and `-64` files can legitimately contain
`NaN` (undefined pixels) and infinities. Every statistic (`min`, `max`, median,
MAD, histogram) must skip non-finite values, and the display must map them to a
fixed colour (use black). A single `NaN` reaching a naive `min`/`max` will make
the whole image render blank, which is a confusing bug to chase later.

**Integer blanks:** for integer BITPIX, the optional `BLANK` keyword names the
value that means "no data". Treat it as `NaN` after conversion. Rare; handle it
because it is two lines of code.

**Detecting a FITS file:** first 6 bytes are `SIMPLE`, **and** extension is one
of `.fits`, `.fit`, `.fts` (case-insensitive). Check the extension first (cheap),
then verify the magic bytes.

**Trailing padding is optional on read (decided in Phase 1).** The standard pads
the data section out to a whole 2880-byte block, but a file that stops
immediately after its last pixel has lost nothing that matters. The reader
accepts that, so a capture that was interrupted at the very end still opens.
Anything shorter than the full pixel data is still refused as truncated. Files
this crate *writes* are always fully padded.

---

## 5. Core Data Structures, Safe I/O, and Test Plan

### 5.1 Types (define in `fits-core` in Phase 1)

```rust
/// A parsed FITS header. Keep it simple: ordered list of cards.
pub struct FitsHeader {
    pub cards: Vec<(String, String)>, // (keyword, raw value string)
}
impl FitsHeader {
    pub fn get(&self, key: &str) -> Option<&str>;
    pub fn get_i64(&self, key: &str) -> Option<i64>;
    pub fn get_f64(&self, key: &str) -> Option<f64>;
}

/// The decoded image, always f32.
pub struct FitsImage {
    pub width: usize,
    pub height: usize,
    pub channels: usize,      // 1 or 3
    pub data: Vec<f32>,       // len = width * height * channels; plane-major if channels==3
    pub header: FitsHeader,
    pub min: f32,             // computed at load time
    pub max: f32,
}
```

### 5.2 Errors and entry point

```rust
#[derive(thiserror::Error, Debug)]
pub enum FitsError {
    #[error("not a FITS file")] NotFits,
    #[error("unsupported BITPIX {0}")] UnsupportedBitpix(i64),
    #[error("truncated data")] Truncated,
    #[error("io: {0}")] Io(#[from] std::io::Error),
    #[error("bad header: {0}")] BadHeader(String),
}

pub fn read_fits(path: &std::path::Path) -> Result<FitsImage, FitsError>;

/// Everything needed to decode the data block, validated once so the hot loop
/// can assume it is correct.
pub struct Geometry {
    pub width: usize,
    pub height: usize,
    pub channels: usize,     // 1 or 3
    pub bitpix: i64,         // one of 8, 16, 32, 64, -32, -64
    pub bzero: f64,
    pub bscale: f64,
    pub blank_as_f32: Option<f32>, // BLANK keyword, integer BITPIX only
}
impl Geometry {
    /// Rejects unsupported BITPIX, NAXIS outside 2..=3, zero or negative axis
    /// lengths, and NAXIS3 that is neither 1 nor 3.
    pub fn from_header(h: &FitsHeader) -> Result<Geometry, FitsError>;
    pub fn pixel_count(&self) -> usize;      // width * height * channels
    pub fn bytes_per_pixel(&self) -> usize;  // bitpix.unsigned_abs() / 8
}
```

---

### 5.3 Safe, fast file reading (replaces memory-mapping)

```rust
// reader.rs — no unsafe anywhere
pub fn read_fits(path: &Path) -> Result<FitsImage, FitsError> {
    let t0 = std::time::Instant::now();
    let bytes = std::fs::read(path)?;              // one allocation; ~10-40 ms for 50 MB from page cache
    if !bytes.starts_with(b"SIMPLE") {
        return Err(FitsError::NotFits);
    }
    let (header, data_start) = header::parse(&bytes)?;
    let geom = Geometry::from_header(&header)?;    // validates BITPIX and NAXIS; width, height, channels, bzero, bscale

    // Checked arithmetic: NAXIS values come from the file and can be absurd.
    let n_bytes = geom
        .pixel_count()
        .checked_mul(geom.bytes_per_pixel())
        .ok_or(FitsError::Truncated)?;
    let end = data_start.checked_add(n_bytes).ok_or(FitsError::Truncated)?;
    let data = bytes.get(data_start..end).ok_or(FitsError::Truncated)?;

    let mut out = vec![0f32; geom.pixel_count()];
    image::convert_pixels(&geom, data, &mut out);  // rayon inside
    let (min, max) = image::finite_min_max(&out);  // rayon reduce, skips NaN/inf
    log::debug!("read_fits {:?} in {:?}", path.file_name(), t0.elapsed());
    Ok(FitsImage { width: geom.width, height: geom.height, channels: geom.channels,
                   data: out, header, min, max })
}
```

```rust
// image.rs — safe big-endian conversion, parallel.
// The BITPIX match is hoisted OUT of the pixel loop: branching per pixel costs
// roughly 30 % here. Each arm is a tight, vectorisable loop.
use rayon::prelude::*;

const CHUNK: usize = 65_536; // pixels per rayon task

pub fn convert_pixels(geom: &Geometry, raw: &[u8], out: &mut [f32]) {
    let bpp = geom.bytes_per_pixel();
    let (bzero, bscale) = (geom.bzero, geom.bscale);
    // Unsigned-16 is the overwhelmingly common case from astro cameras.
    let fast_u16 = geom.bitpix == 16 && bzero == 32768.0 && bscale == 1.0;
    let scaled = !fast_u16 && (bzero != 0.0 || bscale != 1.0);

    out.par_chunks_mut(CHUNK)
        .zip(raw.par_chunks(CHUNK * bpp))
        .for_each(|(dst, src)| {
            match geom.bitpix {
                8 => for (d, s) in dst.iter_mut().zip(src.iter()) {
                    *d = *s as f32;
                },
                16 if fast_u16 => for (d, s) in dst.iter_mut().zip(src.chunks_exact(2)) {
                    *d = (i16::from_be_bytes([s[0], s[1]]) as i32 + 32_768) as f32;
                },
                16 => for (d, s) in dst.iter_mut().zip(src.chunks_exact(2)) {
                    *d = i16::from_be_bytes([s[0], s[1]]) as f32;
                },
                32 => for (d, s) in dst.iter_mut().zip(src.chunks_exact(4)) {
                    *d = i32::from_be_bytes([s[0], s[1], s[2], s[3]]) as f32;
                },
                64 => for (d, s) in dst.iter_mut().zip(src.chunks_exact(8)) {
                    *d = i64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]) as f32;
                },
                -32 => for (d, s) in dst.iter_mut().zip(src.chunks_exact(4)) {
                    *d = f32::from_be_bytes([s[0], s[1], s[2], s[3]]);
                },
                -64 => for (d, s) in dst.iter_mut().zip(src.chunks_exact(8)) {
                    *d = f64::from_be_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]) as f32;
                },
                // Geometry::from_header rejects anything else, so this is dead code.
                // Fill with NaN rather than panicking in a worker thread.
                _ => dst.fill(f32::NAN),
            }
            if scaled {
                for d in dst.iter_mut() {
                    *d = (bzero + bscale * (*d as f64)) as f32;
                }
            }
            if let Some(blank) = geom.blank_as_f32 {
                for d in dst.iter_mut() {
                    if *d == blank { *d = f32::NAN; }
                }
            }
        });
}

/// Min and max over finite values only. Returns (0.0, 1.0) if nothing is finite,
/// so that callers never divide by zero.
pub fn finite_min_max(data: &[f32]) -> (f32, f32) {
    let (lo, hi) = data
        .par_iter()
        .filter(|v| v.is_finite())
        .fold(|| (f32::INFINITY, f32::NEG_INFINITY),
              |(lo, hi), &v| (lo.min(v), hi.max(v)))
        .reduce(|| (f32::INFINITY, f32::NEG_INFINITY),
                |a, b| (a.0.min(b.0), a.1.max(b.1)));
    if lo.is_finite() && hi.is_finite() && hi > lo { (lo, hi) } else { (0.0, 1.0) }
}
```

Note the `par_chunks_mut(CHUNK).zip(par_chunks(CHUNK * bpp))` pairing: both are
indexed parallel iterators, so rayon keeps the two sides aligned. `chunks_exact`
guarantees each `s` has the length the array literal indexes, so no bounds check
survives optimisation and no `unwrap` is needed.

Why this is fast enough without `mmap`: the conversion pass touches every byte
anyway, so the extra copy that `fs::read` performs is a small fraction of total
time and is done by the kernel at memory bandwidth.

**Measured in Phase 1** by `benches/read.rs` on an Apple silicon laptop, decoding
a 6000 x 4000 unsigned 16-bit image already in memory:

| Operation | Time | Throughput |
|-----------|------|------------|
| Full decode: header parse, conversion, min/max | 7.3 ms | 6.2 GiB/s |
| `finite_min_max` alone over 24 M samples | 4.5 ms | — |

The plan's target was 150 ms, so there is roughly twenty times more headroom
than required and no reason to revisit the no-`mmap` decision. Re-run with
`cargo bench --package fits-core --all-features` after any change to the read
path, and if a number regresses badly, report it before changing strategy
(rule 1.1).

### 5.4 Synthetic FITS generator for tests (`fits-core/src/testutil.rs`)

Expose behind a cargo feature `test-util` so the `fitsview` crate can use it in its own tests:

```rust
pub struct SyntheticSpec { pub width: usize, pub height: usize, pub channels: usize, pub bitpix: i64, pub bzero: f64, pub bscale: f64, pub extra_cards: Vec<(String, String)> }
pub fn synthetic_fits(spec: &SyntheticSpec, pixels: &[f64]) -> Vec<u8>;       // valid FITS bytes
pub fn write_synthetic(dir: &Path, name: &str, spec: &SyntheticSpec, pixels: &[f64]) -> PathBuf;
pub fn gaussian_background(width: usize, height: usize, mean: f64, sigma: f64, seed: u64) -> Vec<f64>; // deterministic PRNG, no rand crate
```

Every test that needs a file uses these. No binary fixtures are committed.

### 5.5 Test plan by module

| Module | Test type | What is covered |
|--------|-----------|-----------------|
| `header.rs` | unit + proptest | Card parsing, quoted strings with `/` inside, `END` detection, multi-block headers, missing `NAXIS` → `BadHeader`, arbitrary bytes never panic. |
| `image.rs` | unit + criterion | Every BITPIX, BZERO/BSCALE, u16 fast path equals the generic path, `finite_min_max` with NaN/inf present and with an all-NaN image, `BLANK` becomes NaN, 3-channel layout. |
| `reader.rs` | unit + proptest | Truncated, NotFits, absurd NAXIS values do not overflow or allocate wildly, primary-empty-then-extension fallback, missing trailing padding tolerated. The `write_fits`→`read_fits` identity test arrives with `write_fits` itself in Phase 6. |
| `stretch.rs` | unit | The transfer function is monotonic, bounded and self-inverting; the worked example reproduces exactly; skipping the rescale is caught; the median lands on the target for a noisy frame; the table is monotonic and agrees with direct evaluation; constant, all-NaN and single-pixel images fall back safely; every colour channel shares one stretch. |
| `calib.rs` | unit | Median rejects an outlier, mean for N≤2, an even count averages the two middle values, dimension mismatch errors, subtraction clamps at 0, undefined pixels propagate correctly, exposure and temperature mismatches warn without blocking, a master survives being saved and reloaded. Phase 7 adds: flat normalises to mean 1.0, near-zero gain becomes NaN and is counted, dark is subtracted before the flat divides. |
| `jobs.rs` | integration (tempdir) | Building a master reports progress and returns it, failures are reported rather than hanging, export writes every file and never modifies an original even into the same folder, cancellation stops early. |
| `folder.rs` | integration (tempdir) | Filters extensions, skips hidden, natural sort, sidecar round-trip. |
| `actions.rs` | unit | Rename rules including separators, reserved names, case-only clashes and files on disk but not listed; delete calls trash and advances the selection; failures leave the list untouched. All through the `FileOps` trait, so no test reaches the real trash. |
| `sidecar.rs` | unit (tempdir) | Flags round-trip, a damaged file falls back to defaults, unknown fields from a newer version survive a save, an empty sidecar is removed, no temporary file is left behind. |
| `loader.rs` | unit | LRU eviction by count and bytes, recently used entries survive, an oversized image is still kept, stale results dropped after a folder change, the queue is replaced rather than appended to, failures reported and not cached. |
| `natsort.rs` | unit | Numeric ordering, leading zeros, case insensitivity, overlong digit runs, and that the comparator is a valid total order. |
| `texture.rs` | unit | Vertical flip applied exactly once, downsample factor selection, NaN maps to black. |
| `app.rs` model | unit | Keyboard actions mutate `Model` correctly: next/prev at ends, delete advances selection, flagged delete requires confirm state. |
| UI files | manual | `docs/manual-tests.md` checklist per phase. |

---

## Phase 0 — Bootstrap

**Goal:** An empty but complete workspace that builds, tests, lints, and runs in
CI on all three platforms. No application code yet. This phase exists so that
every later phase starts from a green build.

### Steps

1. Root `Cargo.toml` as a workspace:
   ```toml
   [workspace]
   members = ["crates/fits-core", "crates/fitsview"]
   resolver = "2"

   [workspace.package]
   edition = "2021"
   rust-version = "1.78"

   [profile.release]
   opt-level = 3
   lto = "fat"
   codegen-units = 1
   panic = "abort"

   # Dependencies are still built with optimisation in debug builds, otherwise
   # decoding a 24 MP image while developing takes seconds instead of milliseconds.
   [profile.dev.package."*"]
   opt-level = 3
   ```
2. `cargo new --lib crates/fits-core` and `cargo new crates/fitsview`. Add `#![forbid(unsafe_code)]` as the first line of `crates/fits-core/src/lib.rs` and `crates/fitsview/src/main.rs`.
3. Add `rust-toolchain.toml` pinning `channel = "stable"` with components `rustfmt` and `clippy`, so every machine and CI agent agrees.
4. Create `docs/manual-tests.md` with a heading per phase and nothing under them yet.
5. Write `.github/workflows/ci.yml` now, not in Phase 8. Matrix over `ubuntu-latest`, `macos-latest`, `windows-latest`, with steps:
   - `cargo fmt --all --check`
   - `cargo clippy --workspace --all-targets --all-features -- -D warnings`
   - `cargo test --workspace --all-features`
   - `cargo build --release`
   - a guard step that fails if the string `unsafe` appears in `crates/**/*.rs`
   - on Linux only, first install `libgtk-3-dev libxkbcommon-dev libssl-dev` (needed by `rfd` and the windowing stack)
6. Add one trivial passing test in each crate so the test step is not vacuous.
7. Commit `Cargo.lock`. It is a binary crate, so the lock file belongs in version control.

### Acceptance criteria
- [x] `cargo build --workspace` and `cargo test --workspace` succeed locally.
- [x] `cargo clippy --workspace --all-targets --all-features -- -D warnings` is clean.
- [x] `cargo fmt --all --check` is clean.
- [x] The unsafe guard is present, and is itself tested against a real `unsafe`
      block and against a deleted `forbid` attribute.
- [x] `Cargo.lock` is committed.
- [x] CI is green on Linux, macOS, and Windows. Not true when Phase 0 was
      written: the workflow ran on every push from the first one and failed
      every time, unnoticed, until the failures were investigated after Phase 4.
      See "Continuous integration" below for what was wrong and what it cost.

### What Phase 0 actually produced

Built and verified locally on macOS with Rust 1.94.0:

- Workspace with `crates/fits-core` (library) and `crates/fitsview` (binary),
  both carrying `#![forbid(unsafe_code)]`.
- Six passing tests: three unit tests and one doctest in `fits-core`, two unit
  tests in `fitsview`. They are small but real, covering `block_align` rounding
  and its overflow behaviour, rather than `assert!(true)` placeholders.
- `scripts/check-unsafe.sh`, which checks both that each crate root has the
  `forbid` attribute and that the `unsafe` keyword appears nowhere in our
  sources. Prose mentioning the word in comments does not trip it.
- `.github/workflows/ci.yml` with three jobs: `checks` (fmt, clippy, unsafe
  guard, once on Linux), `test` (test and release build across all three
  operating systems), and `msrv` (checks the declared `rust-version` really
  builds).

**Resolved in Phase 2.** The predicted minimum-Rust-version problem happened
exactly as expected, and in a way worth recording: Cargo's version-aware
resolver did not fail the build, it silently selected `egui` 0.29 instead of the
current 0.35, because 0.29 was the newest release compatible with a declared
minimum of Rust 1.78. Raising `rust-version` to `1.92`, which is what `egui`
0.35 requires, made the resolver pick the current release. **If a dependency
resolves to a surprisingly old version, check `rust-version` before anything
else.**

---

## Phase 1 — FITS Reader Library (`fits-core`)

**Goal:** Open any common astrophotography FITS file into a `FitsImage` as fast as possible.

### Steps

1. Work in `crates/fits-core`, created in Phase 0. The crate currently holds
   only the block-size constants and `block_align`; build the reader around
   those rather than redefining them.
2. Add dependencies: `rayon`, `thiserror`. Add `#![forbid(unsafe_code)]` to `lib.rs`. Dev-deps: `tempfile`, `criterion`, `proptest`, `approx`.
3. Implement `header.rs`:
   - Read 2880-byte blocks. Split each into 36 cards of 80 bytes.
   - For each card: keyword = trimmed bytes 0..8. If keyword is `END` stop.
     If bytes 8..10 are `= ` then value = bytes 10..80 up to the first `/` that is
     **not** inside single quotes. Trim whitespace. Strip surrounding single quotes for strings.
   - Store `(keyword, value)`. Ignore `COMMENT`, `HISTORY`, and blank keywords.
   - Return the header **and** the byte offset where data starts (next 2880 boundary after END block).
4. Implement `image.rs`:
   - Function `convert_pixels(bitpix, raw_bytes, bzero, bscale, out: &mut [f32])`.
   - Use `rayon::par_chunks` over the raw byte slice to convert in parallel.
   - Use `from_be_bytes` on fixed-size chunks. **Do not** use `byteorder`'s per-element reader in a loop; it is slower.
   - Fast path: if `bitpix == 16 && bzero == 32768.0 && bscale == 1.0` treat as `u16` directly (`(i16 as i32 + 32768) as f32`).
   - Compute `min` and `max` with a parallel reduce during the same pass, or in a second parallel pass.
5. Implement `reader.rs`:
   - `read_fits(path)`: `std::fs::read` the file (see 5.3), check magic `SIMPLE`, parse header, verify `NAXIS` is 2 or 3, compute expected byte length, error `Truncated` if file is too short, convert pixels, return `FitsImage`.
   - If primary HDU has `NAXIS == 0`, skip its (zero-length) data and parse the next HDU header (`XTENSION= 'IMAGE'`). Only one level of fallback is required.
6. Add `pub fn is_fits_path(path: &Path) -> bool` — extension check only (`.fits`, `.fit`, `.fts`, case-insensitive). Used by folder scanning.
7. Write `testutil.rs` (see 5.4) **first**, then use it in tests for every supported `BITPIX`.
8. Add `proptest` tests: (a) `header::parse` never panics on arbitrary input; (b) `convert_pixels` u16 fast path equals the generic path for random data.
9. Add a `criterion` bench in `benches/read.rs` that times decoding a 6000×4000 16-bit synthetic image. Target: **< 150 ms** on a modern laptop, warm cache. Measured at 7.3 ms, so the target is met with room to spare.
10. Run `scripts/check-unsafe.sh` and confirm it is clean.

### Acceptance criteria
- [x] `cargo test -p fits-core` passes with tests for BITPIX 8, 16 (with BZERO 32768), 32, 64, -32, -64.
- [x] Reading a truncated file returns `FitsError::Truncated`, not a panic.
- [x] Non-FITS file returns `FitsError::NotFits`.
- [x] A 3-plane (`NAXIS3=3`) file returns `channels == 3`.
- [x] `min`/`max` are correct for the synthetic tests, and skip NaN and infinities.
- [x] No `unwrap()` on user data paths.
- [x] `#![forbid(unsafe_code)]` present and the unsafe guard passes.
- [x] Property tests and criterion bench exist and run.

### What Phase 1 actually produced

77 tests pass across the workspace: 66 unit tests, 7 property tests, 2 binary
tests and 2 doctests.

**Modules.** `error.rs` holds a `FitsError` whose variants carry enough context
to show a user, including the path on I/O failures and the expected against
actual byte counts on truncation. `header.rs` parses cards, handling the two
details that trip people up: a `/` inside a quoted string is not a comment, and
a doubled quote is an escape. `image.rs` holds `Geometry`, which validates once
so the conversion loop can assume correctness, plus `convert_pixels` and
`finite_min_max`. `reader.rs` reads files and falls back to the first extension
when the primary header is empty. `testutil.rs` builds valid FITS files in
memory so no binary fixtures are committed.

**Decisions made while building, worth knowing:**

- Keyword lookup is case-insensitive. The standard says keywords are upper case;
  files in the wild are not always careful.
- `get_i64` accepts a value written as a float with no fractional part, because
  cameras write `BZERO = 32768.0` and `BZERO = 32768` interchangeably.
- `get_f64` normalises Fortran-style exponents (`1.5D2`), which Rust will not
  otherwise parse.
- `BLANK` is only honoured for integer `BITPIX`, as the standard requires. A
  float image carrying the keyword does not get pixels silently blanked.
- `finite_min_max` returns `(0.0, 1.0)` when nothing is finite *or* when every
  sample is identical, so callers can always divide by `max - min`.
- A `BSCALE` of zero is rejected at header-validation time rather than producing
  a uniform image.

**Found by the property tests, not by the example tests.** Truncating a valid
file at every possible offset showed that a file missing only its trailing block
padding still decodes, because every pixel byte is present. That is the right
behaviour for a viewer, so it is now documented in section 4 and pinned by a
named unit test rather than left as an accident.

**Deferred to Phase 6, deliberately.** `write_fits` is not implemented. Nothing
in Phase 1 needs it, and it belongs with the calibration export that first uses
it. The `write_fits`→`read_fits` identity test in the section 5.5 table moves to
Phase 6 with it.

**Dependency note.** `log` was added to `fits-core` so the read path can record
timings. The library only emits records; choosing where they go stays with the
binary.

---

## Phase 2 — Minimal GUI: Open One File and Display It

**Goal:** A window that opens a single FITS file and shows it, fitted to the window, with zoom and pan.

### Steps

1. `cargo new crates/fitsview` (binary). Add `#![forbid(unsafe_code)]` to `main.rs`. Dependencies: `eframe`, `egui`, `rfd`, `fits-core`, `log`, `env_logger`, `anyhow`. Dev-deps: `tempfile`, `fits-core` with feature `test-util`.
2. `main.rs`: init logging, build `eframe::NativeOptions` (title "fitsview", initial size 1400×900, `vsync: true`), run `app::FitsViewApp`.
   - Accept an optional command-line argument: a file or folder path to open at startup.
3. `texture.rs`: `fn to_color_image(img: &FitsImage, mapper: &dyn Fn(f32) -> u8) -> egui::ColorImage`.
   - Map each `f32` to a `u8` using the supplied mapper. Phase 2 mapper: linear from `min..max`.
   - For `channels == 3` produce RGB, else gray.
   - Use `rayon` for the pixel loop. Build the `Vec<egui::Color32>` then `ColorImage`.
   - Upload with `ctx.load_texture(name, color_image, TextureOptions::LINEAR)`.
   - **Important for performance:** for images larger than 4096 on a side, downsample by integer factor (2× or 4×, box filter) for the display texture. Keep the full-resolution `FitsImage` in memory for stats and for later phases. A "1:1" zoom mode can re-upload a cropped full-res region later; not required now.
4. `ui/viewer.rs`: a central panel that draws the texture.
   - Fit-to-window on first show.
   - Mouse wheel = zoom about the cursor. Drag = pan. Key `F` = reset to fit. Key `1` = 100 % zoom.
   - Draw using `ui.painter().image(texture_id, rect, uv, tint)`.
5. `ui/toolbar.rs`: a top panel with buttons `Open File…`, `Open Folder…` (Phase 3 wires this), and a status label showing filename, dimensions, BITPIX, and load time in ms.
6. `app.rs`: split into a plain `Model` struct (no egui types except `Vec2`/`Rect` if needed) holding `current`, `ViewState`, toggles, toasts, and an `impl Model { fn handle(&mut self, action: Action) }` enum-driven state machine; then a thin `FitsViewApp` wrapper implementing `eframe::App::update` that translates input into `Action`s and renders `Model`. Unit-test `ViewState` zoom/pan math (zoom about cursor keeps the point under the cursor fixed; fit computes correct scale) and `Model::handle`.
7. Handle drag-and-drop of a file onto the window (`ctx.input(|i| i.raw.dropped_files)`).

### Acceptance criteria
- [x] `cargo run -p fitsview -- path/to/file.fits` displays the image. Verified by
      running the release binary against a 24 MP sample; the log shows the read
      and the downsample, and the window stays up.
- [x] Load-time label shows a real measured value.
- [x] Image is the right way up. Verified end to end in `tests/rendering.rs`,
      which renders a file whose first FITS rows are bright and asserts the
      bright band lands at the **bottom** of the texture, at both native size
      and at a size that triggers downsampling.
- [x] Non-finite pixels render black instead of blanking the image, asserted in
      the same end-to-end test.
- [x] Unit tests for `ViewState` (fit, zoom about cursor, pan, clamping) and
      `texture::downsample_factor` pass.
- [x] `docs/manual-tests.md` has a Phase 2 checklist.
- [ ] `Open File…` dialog works on all three OSes. **Only checked on macOS**, and
      only that the dialog opens. Cross-platform behaviour needs the manual
      checklist run on Linux and Windows.
- [ ] Zoom and pan are smooth at 60 fps on a 24-megapixel image. **Not measured.**
      The code paths that would make it slow are avoided (the texture is built
      once per image, not per frame) but no frame timing was taken.
- [ ] Drag and drop works. Wired up and unit tested at the input-mapping level,
      but not exercised by actually dragging a file onto the window.

### What Phase 2 actually produced

145 tests pass across the workspace, up from 77.

**A library, not just a binary.** `fitsview` is now a library plus a thin
binary. This was not in the original layout, and it is the one structural change
made during the phase. Without it, none of the view, texture or input logic
could be reached from an integration test, and doctests would not run at all.

**Where the logic lives.** `view.rs` is pure arithmetic over zoom and pan.
`app.rs` holds `Model` and an `Action` enum, so every state change is a value
that can be constructed in a test. `ui/input.rs` maps raw input onto those
actions and is tested directly. Only `ui/toolbar.rs` and `ui/viewer.rs` touch
`eframe`, and they contain no rules.

**Two bugs caught by tooling rather than by testing:**

- Clippy found that the argument parser's loop returned on its first iteration,
  so `fitsview image.fits --version` would have opened the window and ignored the
  flag. Fixed, with a regression test.
- The property that repeated zoom gestures do not drift, and that zooming in and
  back out returns exactly where it started, needed the zoom factor to be
  exponential in the scroll amount rather than linear. A test asserts the two
  factors multiply to 1.

**Decisions worth knowing:**

- Fit never enlarges past 1:1. Blowing a thumbnail up to fill the window on open
  is more surprising than useful.
- Opening a file that fails to read leaves the previous image on screen and shows
  the error, rather than clearing the view. Culling a folder should not lose your
  place because one file is corrupt.
- Downsampling averages in the sample domain before mapping to bytes, so one hot
  pixel cannot dominate an output block, and NaN samples are excluded from the
  average rather than counted as zero.
- Zoom only responds when the pointer is over the image, so the side panel added
  in Phase 3 will not move the image when scrolled.
- The texture is rebuilt only when a generation counter changes, not per frame.

**`egui` 0.35 differs from the 0.29 this plan was written against.** The
differences met so far, for whoever upgrades next: `eframe::App` now has a `ui`
method taking `&mut Ui` rather than an `update` method taking `&Context`;
`TopBottomPanel` and `SidePanel` are merged into one `Panel` type with `top`,
`bottom`, `left` and `right` constructors, which take a `&mut Ui`;
`NativeOptions` no longer has a `vsync` field; and `raw_scroll_delta` is now
`smooth_scroll_delta`.

**Sample files for manual testing.** This writes an orientation test, a NaN
test, a colour test and a non-FITS file into the directory you name:

```bash
cargo run --release --package fits-core --all-features --example make-sample -- /tmp/fitsview-samples
```

The orientation sample has a bright band along its bottom edge when displayed
correctly, and along its top edge if the vertical flip has been lost.

---

## Phase 3 — Folder Browsing

**Goal:** Open a folder, list only FITS files, navigate between them instantly.

### Steps

1. `folder.rs`:
   ```rust
   pub struct FileEntry { pub path: PathBuf, pub name: String, pub size: u64, pub flagged: bool }
   pub struct Folder { pub dir: PathBuf, pub files: Vec<FileEntry>, pub selected: Option<usize> }
   pub fn scan_folder(dir: &Path) -> anyhow::Result<Folder>;
   ```
   - Non-recursive. Use `is_fits_path` to filter. Sort by name (natural sort: `light_2.fits` before `light_10.fits`; use the `natord` crate or write a small comparator).
   - Skip hidden files (name starts with `.`).
2. `loader.rs`: background loading with a cache.
   - Spawn one worker thread. Channel `Request { path, generation }` → worker → `Response { path, generation, result: Result<Arc<FitsImage>, FitsError> }`.
   - Cache: `HashMap<PathBuf, Arc<FitsImage>>` bounded to N entries (default 8, LRU by simple `VecDeque` order). Memory guard: also cap by total bytes (default 2 GB).
   - **Prefetch:** when the user selects index `i`, request `i`, then `i+1`, then `i-1` if not cached. This makes "next image" feel instant.
   - The UI calls `loader.poll()` every frame (non-blocking `try_recv`) and calls `ctx.request_repaint()` when something arrived.
   - Texture creation also happens once per image and is cached alongside (`HashMap<PathBuf, TextureHandle>`), same bound.
3. `ui/filelist.rs`: a left side panel with a scrollable list of file names. Clicking selects. Show a small flag icon column (Phase 4) and file size.
4. Keyboard: `→` / `Space` / `PageDown` = next, `←` / `PageUp` = previous, `Home` / `End` = first/last. Selection wraps? **No.** Stop at ends.
5. `Open Folder…` toolbar button and drag-and-drop of a folder. Opening a single file via `Open File…` should also load its parent folder and select that file.
6. Show `"3 / 142"` counter in the toolbar.
7. Watch for external changes: **not required**. Add a `Rescan` button (key `F5`) instead.

### Acceptance criteria
- [x] Folder with mixed files shows only `.fits/.fit/.fts`.
- [x] Stepping through a folder never stalls the interface. Measured in
      `tests/navigation.rs`: the slowest single step is asserted under 16 ms,
      one frame at 60 fps, across 40 files and again across full-frame 24 MP
      images. See the note below on what was and was not measured.
- [x] Memory stays bounded, verified with a 200-file folder: peak cache
      occupancy is asserted against the entry bound and against a quarter of
      what holding the whole folder would cost.
- [x] Natural sort order is correct.
- [x] `loader::Cache` unit tests: eviction by count, eviction by bytes, stale
      results dropped, prefetch order.
- [x] `scan_folder` integration test on a tempdir with mixed files.

### What Phase 3 actually produced

210 tests pass across the workspace, up from 145.

**Loading moved off the interface thread, which changed the shape of the model.**
Opening a path no longer produces an image by the time the call returns. The
model gains `poll`, called once per frame, which collects finished work. Every
test that opens a file now waits for it. This is the change that makes holding
down the arrow key usable, and it is worth understanding before touching
`app.rs`.

**The queue is replaced, not appended to.** When the selection moves, the loader
hands the worker the complete list of what is now wanted, so work nobody wants
any more is dropped before it starts. Without this, jumping to the end of a
folder would wait for every file in between. A test asserts that jump completes
in about the time of a single decode.

**A bug worth recording, because the fix is not obvious.** The first version of
`Loader::request` skipped paths that were already in flight, then replaced the
queue, which cancelled those very paths. A file requested twice in quick
succession was therefore never loaded at all. The fix is that the loader tracks
which single path the worker has actually started, shared through the queue
mutex. Only that one path is skipped; everything else is re-queued. A test
covers the case.

**A second bug, in the test helper rather than the code.** The helper polled the
loader before running the predicate, so a predicate that also polled saw
nothing and timed out. Helpers that consume state need the same scrutiny as the
code they test.

**Decisions worth knowing:**

- Opening a single file also opens its folder, so the arrow keys work at once.
- Selection stops at both ends rather than wrapping. Wrapping while holding a
  key silently starts a second pass through the folder.
- Prefetch order is the selection, then the next file, then the previous one.
  Culling runs forwards, so the next file is much more likely to be wanted.
- Rescan keeps the selection on the same file if it still exists, and otherwise
  on the same position in the list, which is what deleting a file should feel
  like in Phase 4.
- A failed prefetch is silent. Only a failure on the file being looked at is
  reported, otherwise a corrupt file two positions ahead would interrupt.
- Natural sort is written here rather than taken from a crate, because the
  behaviour needed is specific: case-insensitive, a true total order so sorting
  is deterministic, and safe for digit runs longer than any integer type. A
  test checks reflexivity, antisymmetry and transitivity directly, since an
  inconsistent comparator makes `sort_by` panic.

**What was not measured.** The plan asked for 50 files of 24 megapixels. The
automated test uses 40 files at 1 megapixel plus 4 at 24 megapixels, because
50 full frames is 2.4 GB of temporary files. The property under test, that the
interface thread never decodes, does not depend on the count. Frame timing
inside a running window has still never been sampled; the tests measure the
model, not the renderer.

---

## Phase 4 — File Management: Delete, Rename, Flag

**Goal:** Fast culling workflow.

### Steps

1. **Flag to keep (d):**
   - Toolbar toggle button `★ Keep` and key `K` toggles `flagged` for the selected file.
   - Show ★ in the file list row and in the viewer overlay corner.
   - Persist flags in a sidecar file `<folder>/.fitsview.json` containing `{"flagged": ["name1.fits", ...]}`. Load it on `scan_folder`, write it on every change (small file, write atomically: write to temp then rename).
2. **Delete (c1):**
   - Toolbar button `🗑 Delete` and key `Delete` (also `Backspace` on macOS).
   - Behaviour: move to OS trash using the `trash` crate. Never hard-delete.
   - If the file is **not** flagged: delete immediately, no dialog. Selection moves to the next file (or previous if it was last). Show a 3-second toast "Deleted `name` — Ctrl+Z to undo" (undo = `trash::os_limited::restore_all` where supported; if unsupported on the platform, hide the undo hint).
   - If the file **is** flagged: show a modal dialog: "`name` is flagged to keep. Delete anyway?" with `Cancel` (default, `Esc`) and `Delete` (`Enter` must NOT trigger delete; user must click or press `Shift+Delete`).
   - Add a toolbar toggle `Confirm every delete` (off by default) that forces the dialog for unflagged files too.
3. **Rename (c2):**
   - Key `F2` or toolbar `Rename` opens an inline text edit in the file list row (or a small modal if inline is hard) pre-filled with the name, with the stem selected and the extension not selected.
   - `Enter` commits, `Esc` cancels. Reject: empty name, name containing path separators, name that already exists (show red hint text). Keep the original extension if the user removed it.
   - Use `std::fs::rename`. Update the entry in place, keep selection, keep flag state (update sidecar).
4. Refactor all three operations into `actions.rs` with functions that take `&mut Folder` and a `&dyn FileOps` and return `Result<ActionOutcome>`. Define
   ```rust
   pub trait FileOps { fn trash(&self, p: &Path) -> anyhow::Result<()>; fn rename(&self, from: &Path, to: &Path) -> anyhow::Result<()>; fn exists(&self, p: &Path) -> bool; }
   pub struct RealFileOps; // uses trash::delete and std::fs::rename
   ```
   In tests use a `RecordingFileOps` that records calls and simulates the filesystem in a tempdir, so tests never touch the real OS trash.
5. Add a `Help` overlay (key `?` or `H`) listing all shortcuts.

### Keyboard shortcut summary (keep this table in the app's Help overlay)

| Key | Action |
|-----|--------|
| `→` `↓` `Space` `PgDn` | Next file |
| `←` `↑` `PgUp` | Previous file |
| `Home` / `End` | First / last file |
| `K` | Toggle keep flag |
| `Delete` / `Backspace` | Delete (to trash) |
| `Shift+Delete` | Confirm delete of flagged file |
| `F2` | Rename |
| `Ctrl+Z` | Undo last delete (where supported) |
| `L` | Hide or show the file list |
| `B` | Toggle colour reconstruction |
| `I` | Show or hide the image metadata |
| `S` | Toggle stretch (Phase 5) |
| `D` | Toggle dark calibration (Phase 6) |
| `Shift+F` | Toggle flat calibration (Phase 7) |
| `F` / `1` | Fit / 100 % zoom |
| `F5` | Rescan folder |
| `?` | Help |

### Acceptance criteria
- [x] Deleting an unflagged file moves it to trash and advances selection with no dialog.
- [x] Deleting a flagged file always shows the confirmation. `Enter` does not
      confirm: the dialog handles only Escape, and the key mapping sends
      `ConfirmDelete` solely for `Shift+Delete`.
- [x] Flags survive app restart, verified by reopening the folder in a fresh model.
- [x] Rename rejects duplicates and bad names; the extension is preserved.
- [x] `actions.rs` unit tests pass locally, and on Linux and macOS in CI. The
      Windows job could not build the application at all until the dependency
      problem described under "Continuous integration" was found.

### What Phase 4 actually produced

284 tests pass across the workspace, up from 215.

**The important finding of this phase was a two-minute freeze.** Every automated
test uses a recording stand-in for the filesystem, exactly as this plan asks, so
nothing exercised the real trash. A deliberately separate check did, and it
failed after **120 seconds** with an Apple Event timeout. The `trash` crate
defaults on macOS to driving Finder through AppleScript, which needs automation
permission and blocks until it times out when it does not have it. Wired to a
delete button, that is a frozen window.

The fix is to use `NSFileManager` on macOS through the crate's
`DeleteMethod::NsFileManager`: a direct API call, no extra permission, no Finder
dependency. The same check now passes in 0.2 seconds. Windows and Freedesktop
systems keep the crate's default, which already uses a real trash API.

The lesson generalises, and is worth remembering for Phases 6 and 7: **a test
double proves the logic, never the integration.** Where a trait exists so tests
can avoid a side effect, something still has to exercise the real thing.

**How the real filesystem is tested.** `actions::real_filesystem_tests` holds
three checks. Rename and its failure path run normally, since they stay inside a
temporary folder. The trash check is marked `#[ignore]`, because it genuinely
puts a file in the trash of whoever runs it, and is run deliberately:

```bash
cargo test -p fitsview --all-features -- --ignored real_delete
```

Run it on each platform when touching deletion. This is the one `#[ignore]` in
the repository; it adds coverage rather than skipping any, but it is called out
here because ignoring tests otherwise needs asking first.

**Decisions worth knowing:**

- Deleting always moves to the trash. `move_to_trash` is the only deletion call
  in the crate, and nothing calls `remove_file` on a user's image.
- A dialog swallows every shortcut except Escape. Otherwise typing `d` or `k`
  into a file name would delete or flag files while the editor had focus.
- `Enter` cannot confirm a delete. The only keyboard route past the
  confirmation is `Shift+Delete`, so a burst of held keystrokes cannot destroy a
  file that was marked to keep.
- A failed delete or rename leaves the list exactly as it was, so what is on
  screen always matches what is on disk.
- The rename editor stays open when a name is unusable, with the reason shown,
  rather than discarding what was typed.
- Renaming re-sorts the list and follows the file, since the new name may belong
  elsewhere in the order.
- A rename is refused when the target exists on disk but is not listed. A
  non-FITS file is not in the list, and renaming over it would still destroy it.
- Case-only clashes are refused, because most desktop filesystems are
  case-insensitive and the rename would clobber the file.
- The sidecar keeps fields it does not recognise, so settings written by a later
  version, such as the calibration paths Phases 6 and 7 will add, are not
  silently dropped by an older build.
- The sidecar is deleted rather than left empty when the last flag is cleared,
  so the application does not litter a user's folders.
- Undo is offered only where it works. macOS has no programmatic restore from
  the trash, so the hint is hidden there rather than promising something that
  fails.

---

## Phase 5 — Astro Stretch

**Goal:** One button toggles a standard auto-stretch on every displayed image.

### Algorithm: Midtone Transfer Function (MTF) auto-stretch (the PixInsight "STF" convention)

Implement in `fits-core/src/stretch.rs`:

```rust
pub struct StretchParams { pub shadows_clip: f32, pub target_bg: f32 } // defaults: -2.8, 0.25
pub struct Stretch { pub shadows: f32, pub midtones: f32, pub highlights: f32 }

/// One Stretch per channel (len 1 for mono, 3 for RGB).
pub fn compute_stretch(img: &FitsImage, p: &StretchParams) -> Vec<Stretch>;

/// 65536-entry lookup table. Boxed so it is not copied on the stack.
pub fn build_lut(s: &Stretch) -> Box<[u8; 65536]>;
```

**The midtone transfer function.** Fix the argument order once and never vary it:

```rust
/// m is the midtone balance in (0,1); x is the input in [0,1].
fn mtf(m: f32, x: f32) -> f32 {
    if x <= 0.0 { return 0.0; }
    if x >= 1.0 { return 1.0; }
    if m == 0.5 { return x; }
    ((m - 1.0) * x) / (((2.0 * m - 1.0) * x) - m)
}
```

`mtf` has a property this algorithm depends on: if `t = mtf(m, x)` then
`mtf(t, x) = m`. The midtone and the output swap roles. That is why step 6 can
call `mtf` itself to *solve* for the midtone that puts the background where we
want it, instead of inverting the function by hand.

Steps to compute. For a colour image these run **once over all three planes
together**, and the result is applied to each of them. Measuring each plane
separately would put every channel's background at the same brightness, which
divides out the camera's colour response and renders a red nebula grey.

1. Normalise pixel values to `[0,1]` using the image `min`/`max`. Skip non-finite values entirely.
2. Compute the **median** `med` and the **MAD** (median absolute deviation) of the normalised samples.
   - Subsample: take every k-th pixel so at most ~1 million samples are used. Use `select_nth_unstable` for the median, which is O(n); never a full sort.
   - `sigma = 1.4826 * MAD` (this rescales MAD to a standard-deviation equivalent).
3. `shadows = clamp(med + shadows_clip * sigma, 0.0, 1.0)`, with `shadows_clip = -2.8`. Because `shadows_clip` is negative this lands below the median, at roughly the noise floor.
4. `highlights = 1.0`.
5. Rescale the median into the shadows-to-highlights window **before** solving:
   `x0 = (med - shadows) / (highlights - shadows)`.
6. `midtones = mtf(target_bg, x0)`. Clamp the result into `(0.001, 0.999)`.
7. Per pixel: `y = mtf(midtones, clamp((x - shadows) / (highlights - shadows), 0.0, 1.0))`, then `u8 = (y * 255.0).round()`.

Step 5 is the step that is easy to skip, and skipping it is silent. If you solve
for the midtone using `med - shadows` instead of `x0`, the background comes out
at about `0.28` instead of `0.25` for the example below: too bright, but not
obviously broken by eye. The unit test in the next section is what catches it.

**Worked example to test against.** Background median `0.20`, sigma `0.02`,
defaults `shadows_clip = -2.8`, `target_bg = 0.25`:

| Quantity | Formula | Value |
|----------|---------|-------|
| `shadows` | `0.20 + (-2.8 × 0.02)` | `0.144` |
| `highlights` | fixed | `1.0` |
| `x0` | `(0.20 - 0.144) / (1.0 - 0.144)` | `0.065421` |
| `midtones` | `mtf(0.25, 0.065421)` | `0.173554` |
| median through the full pipeline | `mtf(0.173554, 0.065421)` | `0.250000` → `64` as `u8` |

These values are verified. Assert the last two rows in a unit test to 6 decimal
places. If the median comes back at about `0.282`, step 5 was skipped. If it
comes back at some unrelated value, the argument order of `mtf` is reversed.

**Degenerate inputs that must not panic:** a constant image (`MAD = 0`, so
`sigma = 0` and `med - shadows = 0`; fall back to a linear ramp), an all-NaN
image (return an identity stretch), and `min == max` (already guarded by
`finite_min_max` returning `(0.0, 1.0)`).

**Performance:** do not evaluate `mtf` per pixel. Build the 65536-entry `u8` LUT
once per image (index = normalised value quantised to 16 bits), then map pixels
through it with `rayon`. That turns the stretch into one multiply, one cast and
one array index per pixel, so it costs about the same as the linear display path.
Cache the LUT next to the image in the loader cache, keyed by the stretch
parameters, so toggling back and forth does not recompute it.

### UI

1. Toolbar toggle `Stretch` (key `S`). Global setting: applies to every image shown, and is remembered across sessions (store in `eframe` persistence via `Storage`).
2. When toggled, invalidate the texture cache and rebuild the current texture (and prefetched ones lazily).
3. Optional (small): a collapsible "Stretch settings" with two sliders for `shadows_clip` (-5 … 0) and `target_bg` (0.05 … 0.5). Reset button.
4. Stretch parameters are computed **per image** (auto), not shared.

### Acceptance criteria
- [x] Unit test: synthetic Gaussian background, median maps to `target_bg * 255` ±3.
- [x] Unit test: the worked example table above reproduces to 6 decimal places.
- [x] Unit test: LUT is monotonic non-decreasing across all 65536 entries.
- [x] Unit test: constant image, all-NaN image, and single-pixel image do not panic.
- [x] Toggling stretch on a 24 MP image re-renders well inside 100 ms. Measured:
      11.6 ms to compute the stretch and 0.16 ms to build the table.
- [x] Setting persists across restart, tested through a save and restore
      round-trip against an in-memory storage back end.

### What Phase 5 actually produced

321 tests pass across the workspace, up from 284.

**A bug that contradicted reasoning already written in this document.** The first
implementation computed a separate stretch for each colour plane, which is what
the original wording of this phase suggested. An end-to-end test rendered a
strongly red frame and found it came out nearly grey: red 68, green 62, blue 63.
Measuring each plane separately puts every channel's background at the same
brightness, which is precisely the mistake the flat-calibration phase warns
against for the same reason. Fixed by measuring once across all planes and
applying that one stretch to each, which astronomy tools call the linked
variant. The phase text above now says so.

**Measured performance**, from `benches/read.rs` on an Apple silicon laptop, for
a 6000 x 4000 frame:

| Operation | Time |
|-----------|------|
| Full decode: header, conversion, min and max | 4.4 ms |
| `finite_min_max` over 24 M samples | 1.0 ms |
| Compute the stretch | 11.6 ms |
| Build the 65536-entry table | 0.16 ms |

The decode figure improved from the 7.3 ms recorded in Phase 1, because the
`as_chunks` rewrite made during the continuous integration fix removed the
per-sample indexing.

**Decisions worth knowing:**

- The stretch changes the display only. Pixel data is untouched, so calibration
  and statistics keep working on real values.
- All channels share one measurement and one lookup table set, for the colour
  reason above.
- A constant frame, an all-undefined frame, and any case where the background
  cannot be measured fall back to a straight ramp rather than a curve that would
  render black.
- The table is indexed by the sample quantised to 16 bits, so a stretched redraw
  costs one multiply, one cast and one array index per pixel.
- Toggling the stretch bumps the texture generation counter rather than
  reloading the image, so the change appears without touching the disk.
- Changing a setting while the stretch is off does not force a redraw.
- Settings persist through `eframe`'s storage. Damaged or missing values fall
  back to defaults rather than preventing startup, which is tested.

---

## Phase 6 — Dark-Frame Calibration

**Goal:** Select one or more dark frames, build a master dark, subtract it from every light frame in the folder (for display, and optionally write calibrated files).

### Concepts
- A **dark** is an exposure with the shutter closed, same exposure time and temperature as the lights. Subtracting it removes thermal signal and hot pixels.
- **Master dark** = pixel-wise **median** of N darks (median rejects cosmic rays). If N == 1 use it directly.
- Calibrated light = `light - master_dark`, clamped at 0 (or keep negatives and let the stretch handle it; **clamp at 0** for simplicity).
- Darks must match light dimensions exactly. Ideally match `EXPTIME` (±5 %) and `CCD-TEMP`/`SET-TEMP` — warn but do not block if they differ.

### Implementation in `fits-core/src/calib.rs`

```rust
pub struct MasterFrame { pub width: usize, pub height: usize, pub channels: usize, pub data: Vec<f32>, pub source_count: usize, pub exptime: Option<f64> }
pub fn build_master_median(frames: &[Arc<FitsImage>]) -> Result<MasterFrame, CalibError>;
pub fn subtract_dark(light: &FitsImage, dark: &MasterFrame) -> Result<FitsImage, CalibError>;
pub fn write_fits(path: &Path, img: &FitsImage) -> Result<(), FitsError>; // BITPIX=-32 output, copy header, add HISTORY card
```

- `build_master_median`: for each pixel index, gather N values, `select_nth_unstable` for the median. Parallelise over row chunks with `rayon`. For N ≤ 2 use mean.
- Keep the master in memory as `Arc<MasterFrame>`; also allow **saving** it as `master_dark.fits` (via `write_fits`) and **loading** an existing master (any FITS file can be used as a master).
- `write_fits`: write header cards (`SIMPLE`, `BITPIX=-32`, `NAXIS`, `NAXIS1/2/3`, copy other original cards except `BZERO/BSCALE/BITPIX/NAXIS*`, add `HISTORY fitsview: dark subtracted (N frames)`), pad to 2880, write big-endian f32 data, pad to 2880.

### UI

1. New collapsible right-side panel `Calibration`.
2. `Add darks…` (multi-file dialog) → shows list with count, dimension, EXPTIME; `Build master` button; `Load master…`; `Save master…`; `Clear`.
3. Toggle `Apply dark`, on `D`. When on, the display pipeline becomes: load → subtract master dark → (stretch) → texture. Cache calibrated images separately (`HashMap<PathBuf, Arc<FitsImage>>`) with the same size bound.
4. Mismatch (dimensions) → toggle is disabled and a red message explains why.
5. `Export calibrated…` → choose output folder → writes `<name>_cal.fits` for every file in the folder, using a background thread with a progress bar and cancel button. Never overwrites originals.

### Acceptance criteria
- [x] Unit test: master median of 3 synthetic frames with one outlier pixel rejects the outlier.
- [x] Unit test: `light - dark` for known values, clamped at 0.
- [x] Round-trip test: `write_fits` then `read_fits` returns identical data. Exact
      rather than approximate, because the output is 32-bit float.
- [x] Applying dark on a 24 MP image adds under 50 ms. Measured at 5.3 ms.
- [x] Export runs off the UI thread, is cancellable, and never touches originals.

### What Phase 6 actually produced

391 tests pass across the workspace, up from 321.

**`write_fits` arrived here, as Phase 1 planned.** Output is always 32-bit float:
a calibrated frame holds values that are no longer integers, and rounding them
back to 16 bits would discard the precision calibration exists to provide. It
also means no scaling keywords, so what is written is exactly what was in
memory, and the round-trip test is an equality check rather than a tolerance.

Writing goes to a temporary name and is renamed into place, so an interrupted
write cannot leave a half-written image where a valid one used to be. Cards
describing the observation are carried through; cards describing the old file's
structure are not, since a stale `BZERO` would misread every pixel of a float
file. There is a test for exactly that.

**Measured performance** on a 6000 x 4000 frame:

| Operation | Time |
|-----------|------|
| Subtract a dark | 5.3 ms |
| Combine five frames into a master | 31 ms |

**Decisions worth knowing:**

- The median is used to combine, not the mean, because a cosmic ray strikes one
  frame and the median discards it rather than averaging a share of it into
  every calibrated light. With one or two frames there is no majority, so the
  mean is used instead.
- An even number of frames averages the two middle values. Taking whichever the
  partition landed on would make the result depend on scheduling.
- Subtraction clamps at zero. A pixel below what the dark predicts is noise, not
  negative light, and negatives would drag the background statistics the stretch
  depends on.
- An undefined light pixel stays undefined, and a pixel the dark cannot describe
  becomes undefined, because there is no honest value for it.
- Only a dimension mismatch blocks calibration. Exposure and temperature
  differences warn instead: plenty of usable dark libraries are slightly off,
  and the user is better placed to judge than the software. A blocked master
  still shows the raw image rather than nothing.
- Calibrated images are cached separately from raw ones, so stepping back and
  forth through a folder does not subtract the dark repeatedly.
- Export output is always named `<name>_cal.fits`, which differs from every
  input name, so exporting into the source folder cannot overwrite an original.
  A test asserts the originals are unchanged after exporting in place.
- Only one background job runs at a time. A second request while one is running
  is ignored rather than starting a competing job.

---

## Phase 7 — Flat-Frame Calibration

**Goal:** Divide out the optical system's response, and get the calibration
order right when darks and flats are both in play.

Flats correct a different and more visible problem than darks do. A dark
removes signal the sensor adds; a flat removes *variation in sensitivity*
across the frame. Without one, images show vignetting, a bright centre falling
off to dark corners, and dark rings from dust on the sensor window. Those
artefacts survive stacking and are what makes an image look amateurish, so flats
usually matter more to the final picture than darks do.

### Concepts

- A **flat** is an exposure of an evenly illuminated surface, taken through the
  same optical train, at the same focus and rotation, as the lights. It records
  vignetting, dust shadows and pixel-to-pixel sensitivity differences all at once.
- **A flat must itself be calibrated before use.** Flats are short exposures, so
  they carry the sensor's read offset. Subtract either a **flat dark**, a dark of
  the same exposure and temperature as the flats, or a **bias**, the shortest
  exposure the camera can take. A flat dark is the better choice and is what this
  plan supports; a bias frame works in the same slot, since the code cannot tell
  them apart and does not need to.
- **Master flat** = pixel-wise median of the calibrated flats, then **normalised
  by its own mean** so the average pixel is 1.0. That turns it into a gain map:
  multiplying by it changes brightness, dividing by it removes the variation
  while leaving overall brightness alone.
- **The full calibration, in order:**

  ```text
  master_dark  = median(darks)
  master_flat  = median(flats) - median(flat_darks)
  gain         = master_flat / mean(master_flat)     # average pixel is 1.0
  calibrated   = (light - master_dark) / gain
  ```

  **Subtraction before division, always.** Dividing first would scale the dark
  signal by the gain map and smear it across the frame in a way nothing later
  can undo.

- **Dividing by near-zero is the trap.** A heavily vignetted corner, or a flat
  taken with the lens cap on by mistake, produces gain values near zero, and
  dividing by them turns read noise into enormous bright pixels. Any gain below
  a floor is treated as having no usable data and its pixel becomes `NaN`, which
  the display already renders black and every statistic already skips. Report
  how many pixels this affected: a large count means the flats are wrong, and
  the user needs to know that rather than wonder about the speckles.
- **Colour images are normalised by a single global mean**, not per channel.
  Normalising each plane separately would divide out the camera's colour
  response along with the vignetting, leaving a grey image.
- Flats must match the lights in dimensions. Matching filter, focus and rotation
  matters just as much physically, but nothing in the header reliably records it,
  so that stays the user's responsibility.

### Implementation in `fits-core/src/calib.rs`

```rust
/// A master flat, already normalised so its mean is 1.0.
pub struct MasterFlat {
    pub width: usize,
    pub height: usize,
    pub channels: usize,
    /// Gain per pixel, centred on 1.0.
    pub gain: Vec<f32>,
    /// How many frames were combined.
    pub source_count: usize,
    /// Pixels whose gain fell below `MIN_GAIN` and will produce NaN.
    pub unusable: usize,
}

/// Gain below this is treated as no data. Chosen so a corner at 5 % of centre
/// brightness still calibrates, while a near-black flat does not explode.
pub const MIN_GAIN: f32 = 0.01;

/// Builds a master flat: median-combine, subtract the flat dark, normalise.
pub fn build_master_flat(
    flats: &[Arc<FitsImage>],
    flat_dark: Option<&MasterFrame>,
) -> Result<MasterFlat, CalibError>;

/// The one entry point the UI calls. Applies dark then flat, in that order.
pub fn calibrate(
    light: &FitsImage,
    dark: Option<&MasterFrame>,
    flat: Option<&MasterFlat>,
) -> Result<FitsImage, CalibError>;
```

1. Reuse `build_master_median` from Phase 6 for the median combine.
2. Normalise by the mean of the **finite** values only, and refuse a flat whose
   mean is not positive: that means the frames were blank, and every pixel would
   become `NaN`.
3. In `calibrate`, subtract the dark first and clamp at zero, then divide by the
   gain. Parallelise with `rayon` over the same chunking the conversion path uses.
4. Write `HISTORY` cards recording what was applied, including the frame counts,
   so a calibrated file says how it was made.

### UI

1. Extend the `Calibration` panel from Phase 6 with a `Flats` section that
   mirrors `Darks`: `Add flats…`, `Add flat darks…`, `Build master`,
   `Load master…`, `Save master…`, `Clear`.
2. Toggle `Apply flat`, on `Shift+F`. Plain `F` already fits the image to the
   window, and stealing it would be worse than a two-key shortcut.
3. When a master flat is built, show its frame count and, if any pixels fell
   below `MIN_GAIN`, a warning naming the count.
4. A dimension mismatch disables the toggle and explains why, exactly as darks do.
5. `Export calibrated…` runs `calibrate`, so it picks up flats with no further
   work.
6. Persist the master dark, flat and flat-dark paths per folder in the
   `.fitsview.json` sidecar, so reopening a folder restores the setup.

### Acceptance criteria

- [x] Unit test: a master flat built from frames with a known gradient normalises
      to a mean of 1.0.
- [x] Unit test: dividing a light by a synthetic flat with known vignetting
      recovers a flat field, to within floating-point tolerance.
- [x] Unit test: calibration order. Dividing before subtracting leaves a
      gradient more than ten times larger than doing it correctly.
- [x] Unit test: gain below `MIN_GAIN` produces `NaN`, is counted in `unusable`,
      and does not produce an infinity.
- [x] Unit test: a flat whose mean is zero or negative is refused with an error
      rather than producing an all-`NaN` image.
- [x] Unit test: an RGB flat is normalised by one global mean, so a colour cast
      in the flat is preserved rather than divided away.
- [x] Unit test: all four combinations of dark and flat, present or absent.
- [x] Sidecar restores calibration paths on reopen.
- [x] Applying dark and flat to a 24 MP image adds under 100 ms. Measured at
      17.8 ms for both together.

### What Phase 7 actually produced

397 tests pass across the workspace, up from 391.

**Two tests failed at first, and the tests were wrong, not the code.** Both
concerned what a gain map does to overall brightness. Normalising a flat by its
mean preserves the frame's **average** brightness, not its peak, so a vignetted
frame calibrates to an even field sitting at the light's own mean rather than at
its bright centre. That is the conventional and correct result. The assertions
now state that relationship explicitly, with a comment, instead of asserting a
number that merely looked plausible.

**A bug in this phase's own plumbing, worth recording.** The function deciding
whether a master can be applied still had its Phase 6 shape: it returned early
unless a dark was present, so a flat-only setup silently produced no warnings
and no size check. Two tests caught it. The rewritten version checks each frame
independently, and a dimension mismatch in either one blocks.

**Measured on a 6000 x 4000 frame:**

| Operation | Time |
|-----------|------|
| Subtract a dark | 6.6 ms |
| Dark and flat together | 17.8 ms |
| Combine five frames into a master | 36 ms |

**Decisions worth knowing:**

- The order lives in one place, `calibrate`, so a caller cannot get it wrong:
  subtract, clamp at zero, then divide.
- A gain map is stored normalised, and files this crate writes are marked so
  they are not normalised twice on reload. Any other image loaded as a flat is
  normalised on the way in, so a single frame can serve as a flat without being
  combined first.
- A blank flat is refused with an explanation rather than producing an image of
  entirely undefined pixels. Loading one from disk is the exception: it falls
  back to no correction, because refusing to open a file the user asked for is
  worse than applying nothing.
- Flat darks are combined on the interface thread. There are usually only a
  handful and they are short exposures; the flats themselves go to the
  background worker.
- `Shift+F` toggles the flat. Plain `F` fits the image to the window and is used
  constantly, so it was not worth stealing.
- The sidecar remembers which masters were used with a folder, by absolute path
  since calibration frames live elsewhere. A master that has been moved or
  deleted is skipped quietly on reopen rather than reported as an error.

### Note on bias frames

An earlier version of this plan gave bias frames their own phase. Flats replace
it deliberately. A bias is only useful in two situations: calibrating flats,
which is covered above by the flat-dark slot, and scaling darks to a different
exposure time, which is a refinement that matters far less than removing
vignetting. Bias frames work wherever a flat dark is asked for, because the code
treats both as "the frame to subtract from the flats" and does not inspect the
exposure time. If dark scaling is wanted later, it belongs in its own phase
after this one.

---

## Phase 8 — Packaging, CI, and Polish

1. **CI** was set up in Phase 0. Extend it here to upload the release binary as a per-OS build artifact, and add a tag-triggered job that attaches those binaries to a GitHub release.
2. **Release profile** was set in Phase 0. Verify `cargo build --release` still produces a single self-contained binary per platform.
3. **App icon** and window title.
4. **Settings persistence**: stretch toggle, stretch params, last folder — via `eframe` `Storage`.
5. **Error handling**: every failure surfaces as a non-blocking toast; never a panic. Add `std::panic::set_hook` that logs and shows a message box before exit.
6. **Header viewer**: key `I` toggles a metadata section listing the header cards of the current file. It sits in the right-hand panel above the calibration controls, because deciding whether a dark suits a light is a question about exposure and temperature, and those are header values. The keywords that identify a frame are pinned above the rest, in `ui::header::PINNED`: `OBJECT`, `TELESCOP`, `CAMERAID`, `IMAGETYP`, `FILTER`, `EXPOSURE`, `GAIN`, `CCD_TEMP`, `BAYERPAT`, `DATE-OBS`. Hyphen and underscore are treated as the same separator when matching, since programs disagree about which they write.
7. **Histogram**: small histogram widget under the viewer. Optional.

### Acceptance criteria

- [x] CI uploads a binary per platform, retained for two weeks.
- [x] A `v*` tag builds all three platforms, packages them, and attaches them to
      a draft GitHub release. The release job runs its own tests first, because
      a release that fails its tests is not worth publishing.
- [x] `cargo build --release` produces a self-contained binary. Verified on
      macOS: 10 MB, linking only system frameworks, nothing from a package
      manager.
- [x] The window carries an icon.
- [x] Settings persist, including the folder from last time.
- [x] A panic writes a log and shows a dialog rather than closing silently.
- [x] `I` shows the image metadata, with a filter, in the same panel as the
      calibration controls.
- [ ] **Histogram: not built.** It was the one item marked optional in this
      phase, and the header viewer covers the same need — knowing what is in a
      frame — with more of the information a capture session actually raises
      questions about. Worth adding if the stretch controls ever need tuning by
      eye.

### What Phase 8 actually produced

414 tests pass across the workspace, up from 397.

**A crash now says something.** Launched from a dock or a file manager there is
nowhere to print, so a panic previously closed the window with no explanation.
The hook writes to a crash log beside the settings and shows a dialog. The
message deliberately says that images are unchanged and that deleting always
moves files to the trash, because that is the first thing anyone wonders after a
crash in a program with a delete button.

**One list of shortcuts, not three.** The `--help` output had quietly gone stale:
it still listed only the Phase 2 keys, six phases later. Rather than fix the copy
and leave the same trap, the help overlay and `--help` are both generated from
`shortcuts.rs`, and a test asserts the list covers every key the application
acts on. Documentation that is derived cannot drift.

**Decisions worth knowing:**

- The icon is drawn in code rather than committed as an image, so there is no
  binary asset in the repository and no build step to produce one. It is tested
  for the properties that matter: opaque, dark ground, bright centre, not a flat
  block of colour.
- The folder from the previous session reopens on start, unless the command line
  names something, and a folder that has since been deleted is skipped quietly.
- The release workflow runs on a tag rather than on every push, because macOS
  minutes bill at ten times on a private repository.
- The release is created as a **draft**, so a human decides whether to publish.

---

## Phase 9 — Debayering for One-Shot Colour Cameras

**Goal:** Show a one-shot colour frame in colour.

A one-shot colour camera has a monochrome sensor under a grid of tiny colour
filters, so a raw frame is a single-channel mosaic in which each pixel measured
only red, green or blue. Without reconstruction it displays as greyscale, with a
fine checkerboard visible when zoomed in. Phases 1 to 8 handle such a file
correctly in every other respect; this phase makes it look right.

### Concepts

- The filter grid repeats every two pixels. `BAYERPAT` names the arrangement of
  that 2x2 tile: `RGGB`, `BGGR`, `GRBG` or `GBRG`.
- **Reconstructing the missing two channels is interpolation, so it invents
  detail.** That is acceptable for looking at an image and wrong for measuring
  one, which is why calibration happens first and why exported files stay as
  mosaics. See the ordering rule below.
- Some cameras offset the pattern by a pixel and record it in `XBAYROFF` and
  `YBAYROFF`. Shifting the tile by one in either direction turns one pattern
  into another, so offsets are handled by picking a different pattern rather
  than by special-casing them.

### The ordering rule

```text
raw mosaic
  → subtract the dark        (Phase 6)
  → divide by the flat       (Phase 7)
  → debayer                  (this phase)
  → stretch and display      (Phase 5)
```

**Calibration acts on the mosaic, before debayering, always.** A dark and a flat
are themselves mosaics taken through the same filter grid, so subtracting and
dividing pixel by pixel is exactly right. Debayering first would mix
neighbouring filter sites together, and the calibration frames would no longer
correspond to what they are correcting.

This is the same ordering trap as Phase 7's, one level out, and it is enforced
the same way: in one function, with a test asserting the wrong order gives a
measurably different answer.

### The row-order problem, which is the hard part

FITS stores the bottom row of an image first (section 4). A capture program
writing `BAYERPAT = 'RGGB'` may mean the top-left of the sensor as it reads it
out, or the first pixel as stored in the file. **These differ by a vertical
flip, and the two conventions are both common.** Getting it wrong does not fail:
it silently swaps red and blue, or shifts the tile by a row, and the image comes
out magenta or green.

There is no reliable way to tell from the file which convention was used. So:

- Interpret `BAYERPAT` against the data **as stored**, which is the more literal
  reading.
- Offer a **Flip pattern rows** control, and say in its tooltip that the symptom
  of needing it is wrong colour rather than a broken image.
- Remember the choice per folder in the sidecar, since one camera and one
  capture program will always need the same answer.

### Implementation in `fits-core/src/debayer.rs`

```rust
/// The 2x2 filter tile, named by its top-left pixel reading across then down.
pub enum BayerPattern { Rggb, Bggr, Grbg, Gbrg }

impl BayerPattern {
    /// Parses a `BAYERPAT` value.
    pub fn parse(value: &str) -> Option<Self>;
    /// The pattern seen when the tile is shifted by this many pixels.
    pub fn shifted(self, dx: usize, dy: usize) -> Self;
    /// The pattern seen when the rows are read in the opposite order.
    pub fn flipped_rows(self) -> Self;
    /// Which filter sits over the pixel at these coordinates.
    pub fn colour_at(self, x: usize, y: usize) -> Colour;
}

/// Reads `BAYERPAT`, `XBAYROFF` and `YBAYROFF` from a header.
pub fn detect(header: &FitsHeader) -> Option<BayerPattern>;

/// Reconstructs three channels from a mosaic.
pub fn debayer(image: &FitsImage, pattern: BayerPattern) -> Result<FitsImage, DebayerError>;
```

Interpolation is bilinear: a pixel keeps its own measurement, and each missing
channel is the average of the neighbours in the surrounding 3x3 that carry it.
That is the standard starting point, it is what "bilinear demosaic" means, and
it degrades gracefully at the edges where fewer neighbours exist. Better
algorithms exist and produce fewer artefacts along sharp edges; none of them is
worth the complexity for a viewer, and none of them would change what a stacker
receives, because exports stay as mosaics.

Undefined pixels propagate: a `NaN` contributes nothing to an average, and a
pixel with no usable neighbour of a channel is undefined in that channel.

### UI

1. A **Debayer** toggle in the right-hand panel, on `B`, enabled only when the
   image is a single-channel mosaic.
2. Turn it on automatically when `BAYERPAT` is present, since a file that says
   it is a colour raw almost certainly wants to be seen as one. Leave it off for
   a file without the keyword, where a pattern would have to be guessed.
3. A pattern chooser, defaulting to whatever the header said, so a file that
   omits `BAYERPAT` can still be debayered by naming the pattern.
4. A **Flip pattern rows** checkbox, for the ambiguity above.
5. Both choices persist per folder in the sidecar.
6. **Export is unaffected and stays a mosaic.** A stacker wants raw calibrated
   frames and does its own debayering, usually better than this. The export
   description says so, because writing debayered files would triple their size
   and quietly degrade the data anyone stacks them with.

### Acceptance criteria

- [x] Unit test: each of the four patterns reports the right filter at the four
      positions of its tile.
- [x] Unit test: shifting a pattern by one pixel in each direction, and flipping
      its rows, produce the patterns they should, and doing either twice is the
      identity.
- [x] Unit test: a synthetic mosaic built from a known colour image debayers
      back to approximately that image.
- [x] Unit test: a flat field of one colour debayers to that colour, with no
      colour cast at the edges.
- [x] Unit test: the wrong pattern gives a measurably different, wrong answer.
- [x] Unit test: calibration order, checked both in `fits-core` and through the
      whole application.
- [x] Unit test: `NaN` pixels propagate rather than poisoning their neighbours.
- [x] Unit test: a three-channel image is refused rather than debayered twice.
- [x] `detect` reads `BAYERPAT` with and without quotes, in either case, and
      applies `XBAYROFF` and `YBAYROFF`.
- [x] Debayering a 24 MP frame takes **77 ms**, alongside 6.6 ms for a dark and
      17.8 ms for a dark and flat together. It happens once per image and is
      cached with the calibrated result.
- [x] The pattern and flip choices are restored when a folder is reopened.

### What Phase 9 actually produced

487 tests pass across the workspace, up from 453 before this phase.

**A bug this phase was always going to introduce, caught by its own test.** The
check deciding whether a master matches the current image compared it against
the **displayed** frame. Once a mosaic is debayered that frame has three
channels, so a perfectly valid single-channel dark was reported as the wrong
size and calibration was blocked. `Loaded` now keeps the raw frame alongside the
displayed one, and every calibration comparison uses the raw. The same applies
to deciding whether an image is a mosaic at all, which is otherwise false as
soon as reconstruction is switched on.

**Offsets need no special handling.** Shifting a Bayer tile by a pixel always
yields another valid Bayer tile, so `XBAYROFF` and `YBAYROFF` are applied by
selecting a different pattern rather than by threading an offset through the
interpolation. The same trick expresses the row-flip: flipping the rows of
`RGGB` is `GBRG`.

**Decisions worth knowing:**

- Reconstruction is turned on automatically when the file declares a pattern,
  because a file that says it is a colour raw plainly wants to be seen as one.
  It stays off for a file without the keyword, where the pattern would have to
  be guessed.
- The pattern is adopted once per folder rather than per image. Every frame in a
  session comes from the same camera, and re-reading it each time would undo a
  deliberate choice.
- A remembered choice wins over the file's own header, for the same reason.
- Interpolation is bilinear: a pixel keeps its measurement, and each missing
  channel is the mean of the neighbours carrying it. Undefined pixels contribute
  nothing rather than poisoning their neighbours.
- **Exports stay as mosaics.** A stacker wants raw calibrated frames and
  debayers them better than this does. Writing debayered files would triple
  their size and quietly degrade what anyone stacks with them. The export
  description says so when reconstruction is on.

---

## Phase 10 — Measure the Display Path

**Goal:** Find out what turning samples into a texture actually costs, before
optimising anything else.

Every benchmark so far lives in `fits-core`. Nothing measures `texture.rs`,
which is the one piece of work that happens on the way to the screen for every
image. It calls `FitsImage::sample` once per channel per pixel, through a bounds
check and an `Option`, and for a 24 MP frame it averages 24 million samples down
into 6 million texels. **It could easily cost more than decoding the file, and
nobody knows.**

This phase is deliberately measurement first. The temptation is to rewrite the
loop on the assumption it is slow; the discipline is to find out, because the
last two optimisations in this project (`as_chunks`, the stretch lookup table)
both mattered and both were justified by a number beforehand.

### Steps

1. Add `crates/fitsview/benches/display.rs`, a criterion bench covering:
   - `to_color_image` at factor 1 on a 4 MP mono frame,
   - the same at factor 2 on a 24 MP mono frame, which is the common case,
   - the same for a three-channel frame, since colour walks three planes,
   - and with a stretch mapping rather than linear, since that adds a table
     lookup per sample.
2. Record the numbers in this phase's write-up, next to the existing ones for
   decoding, stretching and calibration, so the whole per-image cost is visible
   in one place for the first time.
3. **Then decide.** If the texture build is small next to the 4.6 ms decode,
   write that down and stop. If it dominates, the likely causes, in order:
   - `sample()` per channel per pixel, each with a bounds check and an `Option`,
     where the loop already knows the index is valid;
   - the same nested block loop running at factor 1, where it averages a single
     pixel;
   - accumulating in `f64` for a value that ends as a `u8`.
4. Any change must keep every existing texture test passing, especially the
   vertical flip and the NaN handling, which are the two things a rewritten
   pixel loop is most likely to break.

### Acceptance criteria

- [x] `cargo bench --package fitsview` reports the texture build for mono and
      colour, at factor 1 and 2, linear and stretched.
- [x] The numbers are written into this phase, alongside decode, stretch and
      calibration, giving one honest per-image total.
- [x] The optimisation is justified by a before and after number, both recorded.
- [x] Every texture test still passes, unchanged.

### What Phase 10 actually produced

**The measurements**, on a 6000 x 4000 frame unless stated, from
`crates/fitsview/benches/display.rs` and the existing `fits-core` benches:

| Step | Mono | One-shot colour |
|------|------|-----------------|
| Decode the file | 4.6 ms | 4.6 ms |
| Debayer | — | 77 ms |
| Measure the stretch | 11.8 ms | 16.7 ms |
| Build the lookup table | 0.16 ms | 0.16 ms |
| Build the texture | 7.0 ms | 15.6 ms |

**The finding worth acting on is not any single step.** Decoding happens on a
worker thread, but everything after it runs on the interface thread when an
image is displayed. That totals about **19 ms for a mono frame** and about
**110 ms for a one-shot colour frame**, against a frame budget of 16.7 ms at
60 frames per second. Stepping to a new image therefore drops a frame in the
mono case and stutters visibly in the colour case. Phase 12 addresses the
largest part of that; moving the work off the interface thread entirely would
address the rest, and is the obvious next architectural change.

**The texture build was worth optimising, and the reason was not the obvious
one.** It called `FitsImage::sample` once per channel per output sample, each
call performing bounds checks and returning an `Option`, when the surrounding
loop had already established the index was valid. At 24 megapixels that ran a
hundred million times. Iterating a row slice directly instead:

| Case | Before | After | Change |
|------|--------|-------|--------|
| 4 MP mono, factor 1 | 3.46 ms | 3.26 ms | −6% |
| 24 MP mono, factor 2 | 8.04 ms | 6.78 ms | −16% |
| 24 MP mono, factor 2, stretched | 8.07 ms | 7.04 ms | −13% |
| 6 MP colour, factor 1 | 11.18 ms | 9.65 ms | −14% |
| 24 MP colour, factor 2 | 21.67 ms | 15.57 ms | −28% |

Every texture test passed unchanged, including the vertical flip and the NaN
handling, which are what made the rewrite safe to attempt.

**A lesson about benchmarking, recorded because it nearly caused a wrong
decision.** The first comparison reported the mono cases as **50% slower** and
looked like a clear regression. It was machine load: builds were running
alongside. Re-running gave confidence intervals spanning zero, and a controlled
comparison, swapping only the one file and running the two versions back to
back, showed a consistent improvement. **Benchmark on a quiet machine, compare
back to back, and treat a wide confidence interval as no result rather than a
bad one.**

**The stretch costs nothing extra at display time**, which confirms the lookup
table from Phase 5 was worth building: the linear and stretched texture builds
are within noise of each other, 6.78 ms against 7.04 ms.

---

## Phase 11 — True Full-Resolution Zoom

**Goal:** Make `1` show one image pixel per screen pixel, which it currently
does not.

A frame larger than 4096 pixels on a side is downsampled for the texture, so a
6000 x 4000 image becomes 3000 x 2000. At "100%" the viewer then stretches that
back across 6000 screen pixels. **What you are looking at is a two-times blur,
not the image.**

That is a limitation Phase 2 introduced deliberately and recorded, and it is the
most important thing in this plan still to fix, because it defeats the purpose
of the application. Culling means judging focus, star shape and tracking. None
of those can be judged through a blur, so at present the tool cannot do the job
it exists for on a full-frame camera.

### Concepts

- The downsampled texture stays, and remains right for a fitted view: there is
  no point uploading 24 million texels to fill a 1400-pixel window.
- When the zoom passes roughly 1:1, upload **only the part of the image that is
  visible**, at full resolution. The work is then bounded by the size of the
  window rather than the size of the image, so a 100-megapixel frame costs the
  same as a 6-megapixel one.
- Two textures, then: the overview, rebuilt when the image or the tone mapping
  changes, and the detail crop, rebuilt when the visible region changes enough
  to matter.
- The crop must be padded beyond the visible rectangle, or every small pan
  rebuilds it. Round the region out to a grid so that panning within a tile
  reuses the upload.

### Implementation

```rust
/// The region of the image a detail texture covers, in image pixels.
pub struct DetailRegion { pub x: usize, pub y: usize, pub width: usize, pub height: usize }

/// The region to upload for a view, rounded out so small pans reuse it,
/// and clamped to the image. `None` when the overview is good enough.
pub fn detail_region_for(image: Vec2, view: &ViewState, viewport: Rect) -> Option<DetailRegion>;

/// Builds a texture for part of an image, at full resolution.
pub fn to_color_image_region(image: &FitsImage, mapping: &Mapping, region: &DetailRegion) -> ColorImage;
```

`detail_region_for` is pure arithmetic and is where the bugs will be, so it is
tested directly: at the edges, at extreme zoom, with a viewport larger than the
image, and with a region that would fall outside it.

The viewer draws the overview as it does now, and draws the detail texture over
the top of it when one exists, at the rectangle that region maps to on screen.

### Acceptance criteria

- [x] Unit test: below the magnification threshold no detail region is asked
      for, and the overview is used.
- [x] Unit test: above it the region covers the visible part of the image and no
      more, clamped at the edges.
- [x] Unit test: panning by a few pixels returns the same region, so the texture
      is not rebuilt for every frame of a drag.
- [x] Unit test: a viewport larger than the image gives a region covering the
      whole image, not one running off the end.
- [x] End-to-end test: a one-pixel feature on a 6000 x 4000 frame is recovered
      at full resolution, where the overview averages it to under a third of its
      brightness.
- [x] The uploaded texture stays bounded by the window size, not the image size,
      asserted from 24 up to 600 megapixels.

### What Phase 11 actually produced

**The threshold is not 1:1, and getting that right mattered.** The obvious rule
would be "switch to detail above 100% zoom", but the overview holds one texel
per `factor` image pixels, so it stops carrying real detail as soon as the zoom
passes `1 / factor`. For a full frame that is **50%**, not 100%. Using 1:1 would
have left a whole octave of zoom looking soft for no reason.

**Regions are rounded out to a 256-pixel grid.** Without that, every frame of a
drag computes a slightly different region and rebuilds the texture, which would
have made panning at high zoom worse than before rather than better. A test
pans by a few pixels and asserts the region is unchanged.

**The detail texture is uploaded with nearest-neighbour sampling**, not linear.
The entire point is to show the pixels as they are; smoothing them would undo
the phase.

**The overview is still drawn underneath.** Painting detail over the top means a
pan shows something immediately rather than a gap while the new region uploads.

**A wasted upload found by running it rather than by testing.** The debug log
showed a 2048 x 1280 detail texture being built for a freshly opened image that
was about to be fitted to the window. The view had not been fitted yet, so the
zoom still held the previous value, and the region was computed against a view
one frame from being replaced. Detail is now skipped while a fit is pending. The
symptom was invisible in the interface and cost a 2.6 megapixel upload on every
file opened; only the log revealed it.

**Bounded by the window, as intended.** A 600-megapixel frame at 1:1 asks for
about the same upload as a 24-megapixel one, since both are showing a window's
worth of pixels. The test asserts this across a twenty-five-fold range of image
sizes.

---

## Phase 12 — Faster Colour, and Fewer Copies

**Goal:** Take the three worst costs out of the per-image path, each justified by
a measurement.

Measured on a 6000 x 4000 frame: debayering takes **77 ms**, four times the
decode and calibration together, and is by a distance the slowest step. Two
smaller wastes sit beside it.

### The three

1. **Debayering is written generically.** Every pixel scans a 3x3 neighbourhood,
   calls `colour_at` for each neighbour, and accumulates into `f64`. That was
   the right first version: it is obviously correct and it made the tests easy
   to write. But a pixel's site type determines exactly which neighbours carry
   which colour, so the general scan is doing work the pattern already knows the
   answer to. Specialising the four cases, and separating the interior from the
   edges so the interior needs no bounds checks, should cut it several times
   over. **The existing tests must pass untouched**, because they are what makes
   this safe to do at all.

2. **Calibration copies the image twice.** `subtract_dark` clones the samples,
   and `divide_flat` clones them again: 192 MB of copying for a 24 MP frame to
   produce one result. The second copy can be avoided by dividing in place, once
   the value is already owned.

3. **The calibrated cache is sized for mono.** A debayered 24 MP frame is
   288 MB, and the cache allows 512 MB, so **fewer than two fit**. Stepping
   through a colour folder therefore re-debayers almost every frame at 77 ms
   each. Either the budget rises, or the cache holds the calibrated mosaic and
   debayering becomes part of the texture build.

### Acceptance criteria

- [x] Debayering a 24 MP frame is measurably faster: **77 ms to 36 ms**, a 53%
      reduction.
- [x] Every debayer test passes unchanged, including the four patterns, the
      colour reconstruction, the NaN propagation and the edge behaviour.
- [x] A property test asserts the specialised implementation agrees with the
      general one **bit for bit**, on random images with scattered undefined
      pixels, for every pattern and at four sizes.
- [x] Calibration makes one copy of the samples rather than two: dark and flat
      together fall from **17.8 ms to 8.8 ms**.
- [x] Stepping back to a colour frame does not rebuild it, proved by pointer
      identity rather than by counting.

### What Phase 12 actually produced

**The per-image cost, before and after:**

| Step | Before | After |
|------|--------|-------|
| Decode | 4.6 ms | 4.6 ms |
| Debayer a mosaic | 77 ms | **36 ms** |
| Subtract a dark | 6.6 ms | 5.5 ms |
| Dark and flat together | 17.8 ms | **8.8 ms** |
| Measure the stretch, mono | 11.8 ms | 12.3 ms |
| Measure the stretch, colour | 16.7 ms | 17.1 ms |
| Combine five frames | 36 ms | 34 ms |

Taken with the texture work in Phase 10, a one-shot colour frame now costs
roughly **65 ms** of interface-thread work where it cost about 130 ms.

**The specialisation was safe because of one test.** The general path scans a
3x3 neighbourhood and asks the pattern what colour each neighbour carries. But
the site type already determines that: at a red site the greens are always the
four orthogonal neighbours and the blues always the four diagonals. Writing the
four cases out removes a lookup and a dynamically indexed accumulator from every
one of a hundred million neighbour visits.

Rewriting arithmetic that produces an image is exactly the kind of change that
introduces a subtle, invisible error, so the general implementation was **kept**
and a property test holds the two to agreeing **bit for bit**, not
approximately. That required care: both accumulate in `f64` and visit
neighbours in the same order, because floating point addition is not
associative and a different order would differ in the last place. The edges keep
the general path entirely, since they are a rounding error's worth of pixels and
the general version already copes with missing neighbours.

**Calibration was copying the image twice.** Subtracting the dark cloned the
samples, and dividing by the flat cloned them again: 192 MB of copying on a
24-megapixel frame to produce one result. `calibrate` now makes one copy and
works on it in place. `divide_flat` is still there for callers who want a copy,
implemented in terms of the in-place form, so there is one behaviour rather than
two that might drift.

**The calibrated cache was sized for mono.** A debayered 24-megapixel colour
frame is 288 MB, and the budget was 512 MB, so fewer than two fitted and
stepping through a colour folder re-debayered almost every frame. It now holds
three, matching the working set the loader prefetches, with a budget stated in
terms of that case so the reasoning survives the next change.

**The test for it compares pointers, not values.** A recomputed image would hold
equal values in a different allocation, so an equality check would have passed
while the work was being repeated. `Arc::ptr_eq` is what actually demonstrates
the cache was used.

---

## Phase 13 — Frame Quality Measures

**Goal:** Let bad frames announce themselves, instead of being found by eye.

This is the feature that turns a viewer into a culling tool. Going through two
hundred frames one at a time is the job the application exists for, and at
present the only way to judge one is to look at it. What is actually wanted is a
number per frame, so the ones ruined by cloud, wind or a tracking error sort
themselves to the top.

### Concepts

- **Background level** is already measured for the stretch: the median. A frame
  taken through cloud or moonlight has a background well above its neighbours.
  This costs nothing extra.
- **Sharpness** is the useful proxy for focus and tracking. The mean squared
  difference between neighbouring pixels, over the same subsample the stretch
  uses, is cheap and monotonic in blur. It is not a star measurement, and it is
  affected by how much signal a frame contains, so it is comparable **within a
  folder** and meaningless across folders. Say so where it is shown.
- **Star measurements** are the real answer: count, full width at half maximum,
  roundness. They need star detection, which is a phase of its own. The cheap
  measures above find most bad frames, and are worth having first.
- Measurement happens on the **raw** frame, before calibration and debayering,
  so numbers are comparable however the display is configured.

### Implementation

```rust
/// What a frame looks like, for comparing it with its neighbours.
pub struct Quality {
    /// Median sample value: the sky background.
    pub background: f64,
    /// Spread of the background, from the same statistics the stretch uses.
    pub noise: f64,
    /// Mean squared difference between neighbouring samples. Higher is sharper.
    pub sharpness: f64,
}

/// Measures a frame, using the same subsample the stretch takes.
pub fn measure(image: &FitsImage) -> Quality;
```

Computed once when a frame is loaded, cached with it, and shown in the file
list as a column and in the metadata panel in full.

### UI

1. A column in the file list, switchable between background and sharpness.
2. Sorting the list by that column, as well as by name.
3. Frames more than a chosen distance from the folder's median marked, so they
   stand out without being deleted for you. **Nothing is ever deleted
   automatically**; the tool suggests, the user decides.
4. The numbers in the metadata panel, with a note that they compare within a
   folder only.

### Acceptance criteria

- [x] Unit test: a deliberately blurred frame measures less sharp than the same
      frame unblurred, and blurring twice is less sharp again.
- [x] Unit test: a frame with a raised background measures a higher background,
      and its sharpness changes by under 10%.
- [x] Unit test: measurement is unaffected by NaN pixels and does not panic on a
      constant, single-pixel or all-undefined frame.
- [x] Unit test: sorting by a measure orders a folder as expected, keeps the
      selection on the same file, and sorting by name still works.
- [x] Measuring a 24 MP frame costs **10 ms**, and is paid on the loader's
      worker thread rather than the interface thread.
- [x] Marking an outlier never changes a file: tests assert nothing is deleted
      or flagged, in the folder logic and again through the application.

### What Phase 13 actually produced

**The sharpness measure is normalised so a number means something.** The raw
mean squared difference between neighbouring samples scales with how bright the
frame is, which would make it useless for comparing frames. Dividing by what
that difference would be for noise alone puts a frame of pure noise at about
**1.0**, with real structure above it. A test asserts that: pure noise measures
within 0.15 of 1.

**Each claim was tested rather than assumed**, because a quality measure that
does not actually respond to quality is decoration that invites bad decisions.
Blurring reduces it, blurring twice reduces it further, stars raise it above
empty sky, and a raised background moves the background reading without
disturbing sharpness by more than a tenth.

**A regression I introduced, and how it showed up.** Measuring was done where
the frame was displayed, which put ten milliseconds of statistics on the
interface thread for every image. The Phase 3 navigation tests, which assert no
step exceeds one frame at 60 frames per second, failed immediately at 265 ms in
a debug build. Measurement moved to the loader's worker thread, which has just
read the samples anyway. **The guard tests written six phases earlier caught
this within a minute of it being written.**

That move turned out better than the original design: the loader prefetches
neighbours, so browsing a folder measures it as a side effect, without asking.

**Nothing is ever decided for the user.** Frames unlike the rest of the folder
are marked, and that is all. Two tests assert that measuring and marking delete
nothing, flag nothing, and leave every file on disk.

**Outliers use the median and the median absolute deviation**, not the mean and
standard deviation, so that a handful of ruined frames cannot widen the range
enough to hide themselves. Marking is suppressed entirely below five measured
frames, where every frame is an outlier and the answer is noise, and for a
folder of identical frames, where there is no spread to judge against.

---

## Phase 14 — Readouts

**Goal:** Answer the two questions a viewer gets asked constantly.

Small, and worth having once the larger work is done.

1. **The pixel under the pointer.** Its coordinates in image space and its value
   in each channel, in the status bar. Constantly wanted when judging whether
   stars are saturated, and cheap: the view arithmetic to convert a screen
   position to an image position already exists and is already tested.
2. **A histogram**, which Phase 8 listed as optional and skipped. 256 bins over
   the same subsample the stretch measures, drawn under the viewer, with the
   stretch's black point and midtone marked on it so the effect of the stretch
   settings is visible rather than guessed at.
3. **Blink comparison**, optional: hold a key to flip to the previously selected
   frame and back, which is how two frames are actually compared. Needs both to
   be in the cache, which they are.

### Acceptance criteria

- [x] Unit test: a screen position maps to the right image pixel at three zoom
      levels and several positions, and a pointer off the image reports nothing
      rather than the nearest pixel.
- [x] Unit test: the value shown is the raw sample. A frame with a dark applied
      displays 500 and reads out 900, which is what the file holds.
- [x] Unit test: histogram bins sum to the finite samples counted, undefined
      samples are counted nowhere, and an all-undefined frame is empty rather
      than a panic.
- [x] The readout costs nothing measurable: it reads one pixel. The histogram is
      recomputed only when the image changes, not per frame. **This was not true
      when first written**; see below.
- [ ] **Blink comparison: not built.** It was the optional third item. The two
      frames are already cached, so it remains cheap to add, but the pixel
      readout and the histogram answer questions asked far more often.

### What Phase 14 actually produced

**The readout reports the file's value, not the screen's.** Calibration,
stretching and colour reconstruction all change what is displayed. A readout of
those would answer a question nobody asks; what is wanted is whether the star is
saturated **in the data**. The test makes the two differ deliberately and
asserts the readout follows the file.

**The histogram is drawn square-rooted, not linearly or logarithmically.** An
astronomical frame puts almost every sample into a handful of buckets, so a
linear plot is one spike and nothing else. A logarithm would fix that and lie:
it makes a bucket holding one sample look occupied. The square root keeps the
stars visible while an empty bucket stays empty.

**A twelve millisecond cost on every frame, found by asking rather than by a
test.** The histogram marks where the stretch puts its black point and midtone,
and the first version worked that out **while drawing**. Measuring a stretch
costs 12 ms on a full frame and 17 ms on colour, so with the histogram open and
the stretch on, most of a frame's budget went on a decoration, sixty times a
second, and a colour frame exceeded the budget outright.

Both are now computed once per image and cached with the histogram, keyed on the
same generation counter the textures use. A test marks the cached copy and calls
the sync again, asserting the mark survives, which a rebuild would destroy.

| Work | Before | After |
|------|--------|-------|
| Stretch marks | 12.4 ms **every frame** | shared, no extra cost |
| Measuring the stretch | **three times per image** | once |
| Counting the samples | once per image | 2.2 ms, once per image |
| Pixel readout, every frame | 7.7 ns | unchanged |
| Phase 13's outlier range, over 200 files | 1.2 µs per frame | unchanged |

**Asking what it cost found a second, larger waste.** The stretch was being
measured **three times for every image**: once for the overview texture, once
for the detail texture, and once for the histogram's marks. Worse, the detail
one repeated on **every pan** once zoomed past the overview, so dragging around
a stretched full frame paid 12.4 ms per rebuild for an answer it already had.

The tone mapping is now built once per image and shared by all three. It carries
the stretch it was built from, so nothing else needs to work it out.

**Nothing here needs a toggle it does not already have.** The histogram has one,
on `G`, and starts hidden. The pixel readout has none and needs none: at 7.7
nanoseconds it is five millionths of a frame.

Phase 13 turned out to cost nothing worth measuring: the file list works out
what counts as unusual on every frame, and that takes **1.2 microseconds** over
two hundred files, which is under a ten-thousandth of a frame. Its real cost,
measuring a frame, is 10 ms and is paid on the loader's worker thread.

**A whole feature that compiled, passed every test, and did nothing.** The
histogram module was written, the model state added, the key mapped, the panel
implemented. One line was missing: `mod histogram;`. **Rust says nothing about a
source file no module declares** — it simply never compiles it. The build stayed
green, 350 tests passed, and the feature was not in the program. It was found
only by running `--help` and noticing `G` was absent from a list generated from
the shortcut table.

That is the third time in this project an edit silently failed to apply, and the
first time the result was an entire feature quietly missing. So
`scripts/check-modules.sh` now asserts that every source file is declared in its
own parent module, and it is part of `scripts/check.sh` and of continuous
integration. It was verified by deleting the very line whose absence caused the
bug and confirming the check fails. **The declaration has to be checked against
the file's own parent**: two crates each have a `histogram.rs`, and finding one
declared says nothing about the other, which is exactly how the first attempt at
this guard passed while the bug was present.

---

## Phase 15 — Star Detection

**Goal:** Measure the stars, rather than approximating them.

Phase 13 gives every frame a background level and a sharpness proxy, and says
plainly what that proxy is not: it finds gross problems, not small differences
in focus. Stars are the real measurement. Their count, their width and their
roundness are what an astrophotographer judges a frame by, and they answer
questions the proxy cannot: whether the focus drifted, whether the mount slipped
for thirty seconds, whether the seeing softened halfway through the night.

Optional throughout. Detection costs real time, so it happens only when asked
for, behind a toggle beside the stretch button where the other display
decisions live.

### Concepts

- **Detection.** Threshold the frame at the background plus a few deviations,
  both already measured by Phase 13. Group the pixels above the threshold into
  connected regions. Each region that survives the filters below is a star.
- **Rejection matters more than detection.** A raw frame is full of things that
  pass a threshold and are not stars:
  - single hot pixels and cosmic ray hits, rejected by requiring a minimum area;
  - satellite trails and aeroplane lights, rejected by an upper bound on
    elongation and on area;
  - nebulosity and galaxies, rejected by an upper bound on area;
  - the frame edges, where a star is cut in half and its shape is a lie, so
    regions touching the border are ignored.
- **Measurement.** For each star, the intensity-weighted centroid gives its
  position to better than a pixel. The second moments of the same weights give
  its width and its shape: the full width at half maximum follows from the mean
  moment, and roundness from the ratio of the two axes. A trailed star is
  elongated, and its roundness falls.
- **Saturation.** A star whose peak sits at the top of the range has a flat top,
  so its width is understated and its centroid is unreliable. Saturated stars
  are counted but excluded from the width and roundness figures, and the count
  of them is worth reporting on its own: a frame with many is overexposed.
- **Detection runs on the raw frame**, after calibration but before debayering.
  A colour mosaic would otherwise show every star as a cluster of four, one per
  filter site. For a one-shot colour frame, detect on the green sites, which are
  half the pixels and the closest thing to luminance the sensor offers.

### Implementation in `fits-core/src/stars.rs`

```rust
/// One detected star.
pub struct Star {
    /// Centroid, in image pixels, to sub-pixel precision.
    pub x: f64,
    pub y: f64,
    /// Total signal above the background.
    pub flux: f64,
    /// Full width at half maximum, in pixels.
    pub fwhm: f64,
    /// 1.0 is circular; a trailed star tends towards 0.
    pub roundness: f64,
    /// Whether the peak reached the top of the range.
    pub saturated: bool,
}

/// What a frame's stars say about it.
pub struct StarField {
    pub stars: Vec<Star>,
    /// Median width, over the unsaturated stars.
    pub fwhm: Option<f64>,
    /// Median roundness, over the unsaturated stars.
    pub roundness: Option<f64>,
    /// How many peaked at the top of the range.
    pub saturated: usize,
}

/// How hard to look.
pub struct DetectionParams {
    /// Deviations above the background a pixel must reach. Default 5.
    pub threshold: f64,
    /// Smallest region worth calling a star, in pixels. Default 4, which
    /// rejects single hot pixels and cosmic ray hits.
    pub minimum_area: usize,
    /// Largest region worth calling a star, which rejects nebulosity.
    pub maximum_area: usize,
    /// Longest a region's bounding box may be against its width, which is
    /// what rejects satellite trails.
    pub maximum_elongation: f64,
    /// Most stars to measure, so a rich field cannot cost unbounded time.
    pub limit: usize,
}

pub fn detect(image: &FitsImage, params: &DetectionParams) -> StarField;
```

Connected regions are found with a scan and a union-find, which is a single pass
over the frame plus near-constant work per pixel, rather than a flood fill per
seed. The threshold pass is the expensive part and parallelises over rows.

### UI

1. A **Stars** toggle in the toolbar, **beside the stretch button**, since both
   are decisions about what the display shows rather than about the file.
2. When on, detection runs on the **worker thread**, like measuring, and the
   result is cached with the frame. The interface never waits for it.
3. Detected stars are drawn as circles over the image, sized to their measured
   width, so what was detected is visible and a bad detection is obvious rather
   than hidden inside a number.
4. Count, median width and median roundness join the metadata panel beside the
   Phase 13 figures.
5. The detection settings are worth exposing, behind the same gear menu pattern
   the stretch uses, because a rich field and a sparse one want different
   thresholds. Defaults must be sensible enough that the menu is rarely opened.

### Acceptance criteria

- [x] Unit test: a synthetic field of a known number of Gaussian stars is
      detected, with the right count.
- [x] Unit test: centroids are recovered to better than half a pixel.
- [x] Unit test: the measured width recovers the synthetic width, within 15%,
      across at least three different widths.
- [x] Unit test: a blurred frame measures a larger width than the same frame
      unblurred, which is the claim the whole feature rests on.
- [x] Unit test: single hot pixels and cosmic ray hits are not counted as stars.
- [x] Unit test: a trailed star measures a lower roundness than a round one of
      the same flux.
- [x] Unit test: saturated stars are counted and excluded from the width figure.
- [x] Unit test: stars touching the frame edge are ignored rather than measured
      wrongly.
- [x] Unit test: a frame of pure noise finds no stars, and an all-undefined
      frame does not panic.
- [x] Unit test: the star limit is respected on a dense field, so time stays
      bounded.
- [x] Detection on a 24 MP frame is measured and recorded here, and runs on the
      worker thread; the navigation tests still pass, which is what proves it.
- [x] The toggle is off by default and its state persists.


### What Phase 15 actually produced

**`fits-core/src/stars.rs`.** The background and noise come from the existing
Phase 13 estimate, pixels above `background + threshold × noise` are collected,
and connected regions are found with a sparse union-find over just those pixels
rather than over the whole frame. On an empty sky that is a handful of pixels;
the threshold pass itself is the cost, and it parallelises over rows.

Each surviving region is measured from a **window around it**, not from the
thresholded pixels alone. Measuring the moments of only the pixels above the
threshold clips the wings of every star and understates the width by roughly the
same amount every time, which would still rank frames correctly but would report
a number no one could compare against a stacker's. The window includes the
wings, so the widths agree with the synthetic truth to within a few per cent.

`detect_mosaic` handles one-shot colour by walking only the green sites, which
is a half-resolution image, and doubling the coordinates and widths afterwards.
That finds each star once instead of four times and costs a quarter of the work.

**`fitsview/src/stardetect.rs`.** A one-shot background detector, in the same
shape as the loader: a request carries the generation it belongs to, the answer
is dropped if the frame has moved on, and the interface never waits. Detection
is off unless asked for, and the Phase 3 navigation timing tests still pass,
which is what proves it never ran on the UI thread.

**Measured:** **64 ms** for 3,000 stars on a 24 MP frame (`stars/detect on
24 MP`) as first written, brought to **16 ms** afterwards — see Phase 16. That
is still three times the cost of decoding the frame, which is why the toggle
exists rather than the measurement simply always being taken.

#### Two things that went wrong

**The area cap rejected the stars it was meant to keep.** `maximum_area` was set
to 400 pixels to reject satellite trails, and a σ=4 star covers about 570 above
the threshold — so on a night of poor seeing, exactly when the measurement
matters most, every star was thrown away and the frame reported as empty. The
cap is now 2,000, and trails are rejected by the **bounding box being long and
thin** instead. That filter had to be measured on a real trail before it was
trusted: because the moment window truncates a long trail, a trail's *measured*
roundness looks respectable, so roundness alone would not have caught it.

**A test asserted a duration.** `requesting_does_not_block_the_caller` asserted
that a request returned within 5 ms and failed at 5.3 ms, because spawning a
thread in a debug build is not free. It was rewritten to assert the structure —
that the detector reports itself busy and the result arrives later — which is
the thing actually worth guaranteeing. Timing assertions belong in benchmarks.

#### Not done, deliberately

Star width is not a sort key in the file list. Every other sort key is measured
as the folder loads, at about 1 ms a frame; adding detection there would put
another 16 ms on every file in the folder for an ordering the sharpness key
already approximates. Sorting by width would need the measurement cached to
disk beside the keep flags, which is a phase of its own.

---

## Phase 16 — Faster Star Detection

Phase 15 shipped at 64 ms for a 24 MP frame, which was fast enough to be
useful and slow enough to need a toggle. This phase asked where that time
actually went, rather than guessing.

### What the measurements said

Timing the parts, rather than reasoning about them, moved the target twice:

| Part | Before |
|------|--------|
| Estimating background and noise | 9.5 ms |
| Thresholding 24 M pixels | 11.1 ms |
| Grouping bright pixels into regions | 5.9 ms |
| Measuring each star | 16.4 ms |
| **Total** | **63.9 ms** |

The comment above the grouping code claimed the threshold pass was the
expensive part and that it parallelised over rows. It was neither: it was a
serial loop, and it was not even the largest cost. Measuring the stars was.

### What changed

**Each star is measured on its own thread.** Stars share nothing — each is
measured from its own window — so this is the one part of the work that divides
perfectly. The cheap rejections (area, edge, elongation) now happen in one pass
first, so a thread is only ever spent on a region that could be a star.
16.4 ms → 3.5 ms.

**The threshold pass parallelises over rows**, as its comment always claimed.
It counts first and collects second: counting is the same scan without the
allocation, and it keeps the bail-out on a mostly-bright frame from building a
list of millions of indices before noticing it should not.
11.1 ms → 4.1 ms.

**Grouping no longer hashes anything.** Bright pixel indices ascend, so the
previous row can be walked in step with the current one, and a neighbour costs
a couple of comparisons instead of a hash lookup. Collecting the regions is a
counting sort over the roots for the same reason. 5.9 ms → 5.5 ms, which is
the smallest of the three wins but brought something better with it: regions
now come out in a fixed order, so **the same frame always yields the same
stars**. Under a hash map, which stars survived the limit could change between
runs of the same build.

**Detection takes the cheaper background estimate.** It needs a threshold, not
a figure to compare with another frame, and it never uses the sharpness number
at all. A quarter of the samples puts the median within about a four-hundredth
of a deviation, which no threshold can tell apart. 9.5 ms → 4.5 ms.
`quality::measure` is untouched, so the numbers shown in the interface and used
for sorting are exactly as they were.

**Result: 63.9 ms → 15.8 ms**, a little under four times faster.

### On proving the rewrite equivalent

Two of these changes replaced an obvious algorithm with a non-obvious one, so
the tests had to grow accordingly:

- `grouping_agrees_with_a_flood_fill` runs the new grouping and a plain flood
  fill over forty random patterns and asserts they partition identically.
- `a_region_does_not_wrap_around_the_end_of_a_row` pins the specific error the
  index arithmetic invites: the last pixel of one row and the first of the next
  are adjacent in memory and nowhere near each other on the sky.
- `the_same_frame_always_gives_the_same_stars` asserts the determinism the
  counting sort brought, with the limit deliberately set low enough to bite.

Both grouping tests were checked by breaking the guard on purpose and watching
them fail. A test that has never failed has not been shown to test anything.

### Acceptance criteria

- [x] Detection on a 24 MP frame is at least twice as fast, measured with the
      same benchmark: 63.9 ms → 15.8 ms.
- [x] Every Phase 15 test still passes, unchanged.
- [x] The new grouping is checked against a flood fill on random input.
- [x] Repeated runs on one frame give identical stars.
- [x] `quality::measure`, which the file list sorts by, is not altered.
- [x] The figures quoted in the interface and the README are corrected to
      match.

### Not done

`quality::measure` still runs on the frame inside `detect`, even though the
loader has already measured that file. Reusing it would save another 4.5 ms,
but the loader measures the **raw** frame while detection may run on a
calibrated one, whose background is not the same number. Passing the wrong
background would shift every threshold. It needs the measurement to be tracked
per calibration state, which is more bookkeeping than the saving justifies.

---

## Phase 17 — Stacking

Culling a night leaves a pile of good frames. Stacking is what turns them into
one image: the signal adds with the number of frames while the noise adds with
its root, so a hundred frames of the same field are ten times cleaner than one.
Everything the application already does — reading, calibrating, debayering,
finding stars — is the input to it.

### What it has to do

1. **One stack per filter.** A night through a filter wheel holds several
   filters interleaved, and combining them would average away the thing the
   filters were for. Frames are grouped by `FILTER` and each group produces its
   own file.
2. **Survive a meridian flip.** A German equatorial mount tracking past the
   meridian swings to the other side of the pier, and the field arrives rotated
   by 180 degrees. Stacked without noticing, the second half of the night
   cancels the first into a blur. The header says which side the telescope was
   on — `PIERSIDE`, `East` or `West`, which both cameras tested here write — and
   frames from the other side are turned before they are added.
3. **Align before adding.** Mounts drift, guiding corrects, and the field walks
   across the sensor over an hour. Adding frames as they lie smears every star
   into a line. Alignment is what makes stacking worth doing at all.
4. **Stay within memory.** Forty-seven 61-megapixel frames are eleven gigabytes
   as floats. Nothing may hold them all: frames are read one at a time and added
   into a running total.

### Concepts

**Registration from the stars.** The application already finds stars to a
fraction of a pixel, which is exactly what alignment needs. Two frames of the
same field give two lists of positions differing by a shift; the shift is found
by taking every pairing of a bright star in one with a bright star in the other,
and looking for the offset that many pairs agree on. Wrong pairings scatter,
right ones pile up, and the pile is the answer. A hundred stars from each frame
is ten thousand pairings, which is nothing, and no pairing has to be correct for
the vote to work — only more of them have to agree than disagree.

Rotation is handled first and separately, because the only rotation that occurs
in practice is the half turn of a meridian flip, and the header names it. A
frame from the other side of the pier has its star positions turned about the
centre of the sensor before the vote, which reduces the problem to a shift
again.

**Normalisation.** The sky brightens and dims through a night. Frames are
brought to a common background before they are added, or a frame taken as the
moon rose lifts the whole stack.

**Adding a frame.** A row at a time, in parallel, with the arithmetic that
decides which pixels are covered done once for the row rather than once for each
of its pixels; what is left inside is a walk along two slices, which vectorises.
Written the obvious way, a pixel at a time with its bounds worked out
individually, it took 28 ms for a 24-megapixel frame against 3.8 ms this way.

**Combination.** The average of N frames is the simplest estimator. A median
rejects satellites and cosmic rays but costs every frame in memory at once,
which is not affordable at this size; clipping against the spread gets most of
the benefit from a running sum and a running sum of squares.

**And the thing that catches out a first attempt at clipping.** A satellite
twenty thousand counts above the sky, in one frame of six, widens that pixel's
spread enough to make itself acceptable — the outlier sets the standard it is
then judged against, and survives. Excluding each pixel's single brightest
sample from the statistics removes exactly that case, which is also exactly the
case rejection exists for: a bright mark in one frame that is in no other. It
costs four bytes a pixel to remember. Below five frames nothing is clipped at
all, because the spread of four samples is too uncertain to judge anything
against.

**Where colour fits.** A one-shot colour frame is stacked after reconstruction,
not before: alignment moves frames by fractions of a pixel and by odd numbers of
pixels, either of which scrambles a filter mosaic. That costs three times the
memory of a mono stack and is the honest price of the alignment being correct.

### Delivery

- **17a — the arithmetic**, in `fits-core/src/stack.rs`: pier side from the
  header, the registration vote, and an accumulator that adds shifted frames
  into a running total and hands back the average. Tested on synthetic frames
  with known shifts, a known half turn, and known noise.
- **17b — the button** (done), on the right-hand panel above Export: group the
  folder by filter, run the stack on a worker thread with the progress and Stop
  the other jobs have, and write one file per filter beside the frames.
- **17c — rejection** (done): each sample measured against what the other
  frames found ordinary, so satellite trails and cosmic rays are left out.
  Costs a second read of every frame; the alignments are already known by then,
  so no stars have to be found again.
- **17d — levelling and honesty about what will not line up** (done): frames
  brought to a common sky before they are added, and alignments that only a
  handful of stars agree on refused rather than believed.
- **Sub-pixel resampling: measured, and not worth doing.** On a real night the
  offsets miss the pixel grid by 0.26 of a pixel on average and 0.56 at worst.
  Against stars five and a half pixels wide that is a blur of under one per
  cent, and bilinear resampling — the usual way of fixing it — softens a frame
  by more than that. It would make these stacks slightly worse. It becomes
  worth revisiting only if the stars ever get near two pixels wide.
- **17e — rotation** (done): a turn fitted alongside the shift, which recovers
  the frames a meridian flip leaves behind. Drizzle wants undersampled and
  dithered data, which this is not.

### Acceptance criteria

- [x] Unit test: the pier side is read from the header, and an absent or
      unrecognised keyword is reported as unknown rather than guessed.
- [x] Unit test: a synthetic frame shifted by a known number of pixels has that
      shift recovered exactly.
- [x] Unit test: a frame turned through half a circle, as a meridian flip turns
      it, is recovered when the header says the pier side changed.
- [x] Unit test: frames that share no stars report no offset rather than an
      arbitrary one.
- [x] Unit test: stacking N frames of the same field reduces the noise by about
      the root of N, which is the entire claim of the feature.
- [x] Unit test: stacking aligns before adding, shown by a stack of shifted
      frames holding stars as sharp as one frame's rather than smeared.
- [x] Unit test: frames of different filters never enter the same stack.
- [x] Memory: a stack of forty frames never holds more than two of them at once
      beyond its accumulators.
- [x] Measured on real frames. Eight 61-megapixel frames of Sh2 131 stack in
      **3.3 seconds**, all eight aligned, which puts a 47-frame night at about
      twenty. Per frame: **read 170 ms**, find the stars 80 ms, work out the
      alignment 1 ms, add to the stack 10 ms. Reading the file is two thirds of
      it, so the stacking itself is not what anyone waits for.
- [x] The interface stays responsive throughout, and Stop works. Watched on
      real folders.
- [x] Every frame of the night that crossed the meridian lines up. The one that
      would not was the last of the session, taken as the sky brightened
      ninefold: it held fewer than half the stars of the reference and broader
      ones, so the brightest hundred of each barely overlapped, and with the
      flip on top there was nothing to start from. Considering the brightest two
      hundred instead settles it, for two milliseconds a frame against the fifty
      a search costs.
- [x] A satellite crossing one frame of six is left out of the stack, and the
      stars are not.
- [x] Rejection costs a second read and nothing measurable in the arithmetic:
      adding a frame is unchanged at 3.7 ms whether the spread is being kept or
      not.

### What a night that crossed the meridian showed

A folder was found that does: 49 frames through one filter, 37 on the west side
of the pier and 12 on the east, plus 60 through another.

**The flip is recognised and the frames are turned, and it is not enough.** A
turned frame lines up with the reference on seven stars where a frame from the
same side agrees on fifty to ninety. Seven is the middle of the sensor: a flip
is a half turn about the optical axis and the mount does not come back to
exactly half a turn, so half a degree of residual displaces a star five thousand
pixels out by forty. The centre matches and the rest does not.

A translation fitted to those seven would smear everything outside the middle,
so an alignment that only a tenth of the stars offered agree on is now refused,
and the frame is reported as one that could not be lined up. That is honest and
it loses a quarter of the night.

**17e was therefore rotation**, and it works. A shift alone matches the middle
of the frame; those few matches are enough to estimate the turn; with the turn
known the rest of the frame matches, which gives a better estimate again. Three
passes of that take it from seven stars to forty.

On the night in question the residual turn measures between **0.139 and 0.187
degrees** — a fifth of a degree, exactly the "the mount did not come back to
exactly half a turn" that the seven-star agreement implied. The frames it
recovers went from 36 of 49 to **48 of 49**.

A turned frame has to be resampled to be added, since its pixels no longer fall
on the stack's grid, and that softens it very slightly. Worth it here and not
worth it for a frame that only needs shifting, so frames that need no turn take
the old path untouched.

The synthetic test passed all along because a synthetic flip is exactly half a
turn. Only real frames have a mount in them.

### 17f — counting the better frames for more

Weighting each frame by the inverse square of its noise is what makes a stack
as clean as it can be, and it is the part of PixInsight's weighted
preprocessing worth having here. Measured on the night above, where the sky
brightened fivefold between the first frame and the last:

| Filter | Frames | Noise, low to high | Equal weights | Weighted | Gain |
|--------|--------|--------------------|---------------|----------|------|
| L-Ultimate | 49 | 11.9 to 65.2 | 5.41 | 3.76 | 44% |
| L-Pro | 60 | 222 to 1226 | 64.6 | 45.2 | 43% |

The late frames carry a quarter of what the early ones do, and counting them
alike throws most of that away. Dividing by the square of the star width as
well favours the frames that hold detail over the ones that are merely quiet.

**What that broke, and why it is worth knowing.** Rejection sets each pixel's
brightest sample aside before working out what is ordinary, and it did so at
the average weight, since which frame the sample came from was not recorded.
That is exact when every frame counts the same. With weights it is not, and the
error grows with the square of the sample being removed — which is precisely
the satellite the whole mechanism exists to catch. On a trail it made the
measured spread come out as **zero**, and a spread of zero rejects everything:
the trail's pixels came back undefined rather than clean. The weight of the
brightest sample is now recorded beside it, four bytes a pixel.

**A stack is no longer folded back into the next one.** The result is written
beside the frames, so the folder holds it the second time round; without a
guard it joined its own filter's group and was stacked again.

### The star widths a colour sensor reports

They were wrong, by about half again, and it took reading a frame's own pixels
off by hand to see it.

A colour sensor records a star on half its pixels, so detection searches a
half-size image built from the green ones. Doubling the width found there is
arithmetically right and practically wrong: a star three pixels across on the
sensor is one and a half on that image, which is below what a grid can
describe. Its half-maximum region comes to one or two pixels, fewer than a
width is measured from, so those stars are dropped and the median is taken from
the broad ones that survive.

Widths are now measured again on the sensor's own green pixels, which lie in a
chequer and so sample the sky at the full spacing along the diagonals. No
interpolation, and no filter pattern in the way.

Counting pixels was not enough either. A region of twelve pixels says the
radius is 1.95 whether it is 1.6 or 2.2, and a well focused star covers few
enough pixels for that to be the largest error left. Interpolating where the
profile crosses half its height — which is what a person does reading the
numbers off — agrees with them.

| Measured how | On a real frame |
|--------------|-----------------|
| Half-size green, doubled | 5.05 px, 9.06 arcseconds |
| Full spacing, counting pixels | 3.91 px, 7.02 arcseconds |
| Full spacing, interpolated | **3.22 px, 5.78 arcseconds** |
| The frame's own pixels, by hand | 3.0 to 3.5 px |

On synthetic stars of known width the error is now 3 to 7 per cent, against 60
before.

**And it was worse than that.** Real stars of that width were *not* being
found: they were thrown out as hot pixels. The test that rejects a defect asks
how much of a peak the ring around it carries, and on the half-size image a
well focused star is a pixel and a half across, so its neighbours have already
fallen away. Three stars read off a real frame — ten, eighteen and twenty-seven
thousand counts, plainly stars — came to ring fractions of 0.27, 0.27 and 0.18,
all under the mark. The sharpest stars on every frame, thrown away for being
sharp, which also means a night of good seeing loses more of them than a night
of bad.

The test now runs where the star is sampled properly, at the sensor's own
spacing, where a hot pixel still has nothing beside it — one bright green pixel
reaches its four neighbours at a quarter strength and no further — and a real
star reaches them all. On that frame: 2,615 stars became **4,246**, and the
median width 3.86 pixels became **2.70**, which is 4.85 arcseconds rather than
6.93.

Reading the frame's own pixels again, more carefully than the first time,
confirms it: along the peak row the star crosses half its height at −0.67 and
+0.69 green pixels, which is 2.7 of the sensor's. The earlier hand figure of
3.5 was the sloppy one — measured along a row that did not pass through the
peak.

Shape is now reported only for stars whose width could be measured. A frame
with the cover on holds a few bright defects that survive everything else, and
they are compact, so reporting their shape said such a frame was full of
beautifully round stars.

**Why a stack read narrower than its own frames.** Not the noise estimate: a
stack of thirty-six has a noise of 1.4 against a frame's 8.4, which is exactly
root thirty-six, and differencing pixels two apart underreads it by only 15 per
cent on interpolated data. The twenty thousand stars it finds are mostly real —
a deep stack does find that many.

It is the width of a faint star that is wrong. The measurement looks for where
the profile falls to half its height, and for a star ten times the noise that
half-height is five times the noise, a level the noise itself crosses often
enough to stop the walk early. Every faint star therefore measures narrow, and
in a deep stack the faint ones carry the median on their own.

Widths are now taken only from stars whose peak stands a hundred deviations
above the sky. The figure was checked against how much it moves as that cut
rises: a single frame does not move at all between twenty and four hundred,
while the stack climbed from 2.31 to 3.25 and then stopped. A hundred is where
both are settled.

| | Before | Now |
|---|--------|-----|
| A narrowband frame | 5.05 px, 9.06 arcsec | 3.85 px, 6.91 arcsec |
| Its stack of 36 | 2.26 px, 4.05 arcsec | 3.25 px, 5.83 arcsec |
| A broadband stack | 4.65 px | 3.72 px |
| A frame with the cover on | 7.6 px | **no width at all** |

**And it costs nothing.** Measuring at the sensor's own spacing meant filling
the gaps between the green pixels, which was first done across the whole frame:
seventy per cent added to the time detection takes on a 61-megapixel image, to
compute sixty-one million values of which a few hundred thousand were ever
read. The gaps are now filled where the measurement looks. Detection on a real
frame takes 50 to 70 ms, the same as before any of this.

That last row is the one to keep in mind. A frame with the cover on has no
stars, and it now says so rather than reporting a width that looks like a
measurement.

### Also learnt from that night

- The sky ran from 2321 counts down to under 1500 through one session. Without
  levelling, rejection treats the brightest frame as the outlier at every pixel
  and discards the whole of it — measured, on six frames, as exactly one sixth
  of every sample rejected.
- Between 2 and 7 per cent of samples are rejected as outliers, which is more
  than noise alone explains and worth understanding before this is relied on.
  Ten frames of the Barnard's Loop night, stacked in colour, rejected 11.5 per
  cent (212 million of 1.84 billion). Phase 20 found out why, and answers it:
  almost all of it was ordinary noise from the noisiest frames.

---

## Phase 18 — Remembering Measurements

Measuring a night for its stars takes seconds — 9.4 s for the 85 frames of the
Barnard's Loop session — and every figure was lost the moment the folder was
closed. The frames had not changed; the numbers could not have either.

### What it has to do

- A frame measured once is not measured again unless the file changes.
- Opening a target, a night or a filter finds the same figures, whichever of
  them was open when the measuring was done.
- Figures from another release are never shown as current. 0.1.7 changed every
  star width on a colour sensor; a folder measured by 0.1.6 must not quietly
  show 0.1.6's numbers.
- Star figures found at one detection threshold are not taken for those found
  at another.
- Nothing about it may cost the user a frame, a flag, or an error message.

### Where the figures live

In a hidden `.fitsview-measurements.json` **in the folder that holds the
frames**, keyed by file name — not in `.fitsview.json` beside the keep flags,
which is written to whichever folder was opened. Keep flags are named relative
to the opened folder, so a flag set from the target is not seen when the night
is opened alone. That is tolerable for a handful of flags and would be absurd
for measurements, which are worth the most exactly when a target is revisited
from a different level. Keeping them apart also means the settings file stays
short enough to read, and that the measurements file can be deleted freely:
nothing in it cannot be worked out again.

Each entry carries the file's size and modification time as they were when it
was listed. An entry is used only while both still match, and is written only
if they still match at the moment of writing — a frame changed between listing
and measuring may have been measured as it used to be. Star figures carry a
hash of the detection settings, and the whole file carries the version that
wrote it; a file from any other version is ignored.

### What it measured

| Barnard's Loop, 85 frames | Time |
|---------------------------|------|
| Measure stars, from nothing | 9.4 s |
| Recording the figures | 0.5 ms |
| Opening the folder again, figures included | 0.6 ms |

The folder opens as fast as it did when it had nothing to remember.

### Found on the way

- **The figures came back one bit out.** `serde_json` parses floating point
  quickly rather than exactly unless its `float_roundtrip` feature is on;
  13.343419966550417 came back as …416. Harmless on screen, but a remembered
  figure should be the figure. The feature is on, and a test holds that value.
- **The README described two sections twice**, left behind by an earlier edit,
  and said background and sharpness were measured as a folder loads. They are
  measured as each frame is viewed, or by **Measure**.

### Acceptance criteria

- [x] A folder measured for stars and opened again shows every figure without
      reading a frame, and offers no measuring to do.
- [x] Opening a night finds figures measured by opening its target.
- [x] A frame rewritten in place is blank on reopening; the rest are not.
- [x] A frame changed after listing is not recorded.
- [x] Figures written by another version are ignored.
- [x] New detection settings make **Measure stars** available again, and
      running it measures under the new settings.
- [x] A rename carries the figures to the new name; deleted frames are dropped
      from the record.
- [x] A value JSON cannot hold — infinity, not-a-number — loses that figure,
      not the file.
- [x] Measuring the same figures again does not rewrite the file.
- [x] A read-only volume is measured as before, and nothing is written.

### Not done

- **The frame being viewed is not recorded.** Its background and sharpness are
  taken as it loads, at no cost, but writing a file on every arrow key would
  churn the folder and anything syncing it. They are recorded with the next
  **Measure**.
- **A folder copied without its times** — `cp` without `-p`, some sync tools —
  is measured again, because every frame looks changed. The safe mistake.

---

## Phase 19 — Watching a Session

The viewer was built for the morning after: open a night, go through it, keep
the good frames. The same judgement is worth more while the night is still
going, when a slipped focus or a bank of cloud can still be done something
about. This phase makes an open folder keep up with the camera, and does the
three smaller things that needed doing first.

### Tests on Linux

With continuous integration unavailable, the 700-odd tests had been run on the
Mac they were written on and nowhere else, though a good many of them are
about exactly what differs between systems: the trash, renaming, file times,
read-only volumes. `scripts/test-linux.sh` runs the whole suite in a Linux
container, and `check.sh` runs it whenever Docker is up. The container is
arm64, matching the Mac, rather than the x86-64 the Linux release is built
for: it is the system that differs, and emulating another processor turns
three minutes into thirty. A warm run takes about thirty seconds.

### Frames still being written

A file cut short used to be reported as damaged, and during a session the
newest frame is cut short for as long as it takes to write. Now a file that
ended early **and** was written to within the last minute is taken to be
arriving: the status line says so, the viewer looks again every 750 ms, and the
frame opens when it is finished. After a minute untouched it is damaged, and
reported as before.

An empty file, and one holding only the first letters of `SIMPLE`, now read as
cut short rather than as not FITS, since that is what a file is for an instant
after it is created. A test cuts a valid file off at every length it passes
through while being written and requires each to read as either finished or
truncated, never as anything else.

The price is that a short, freshly written file of nonsense that happens to
begin with `SIMPLE` is waited on for a minute before being called damaged.
Nothing in the bytes tells the two apart.

### Measuring a frame ahead

| Per frame, Barnard's Loop (61 MP) | ms |
|-----------------------------------|----|
| Reading the file | 24 |
| Decoding it | 8 |
| Background and sharpness | 13 |
| Finding the stars | 64 |

All four ran one after another. Now a second thread reads and decodes the next
frame while this one is measured, and the background is taken at the same time
as the star search. The reader holds one frame and no more, since a 61-megapixel
frame is a quarter of a gigabyte decoded.

| 85 frames, warm disk cache | Before | After |
|----------------------------|--------|-------|
| Measure stars | 8.9 s | 6.2 s |
| Measure | 3.4 s | 2.3 s |

Both measured with the files already in memory, which flatters the reading; on
an external disk the reading is a larger share, and hiding it is worth more.
The star search is now nearly all that is left.

**Stacking read every frame one time too many.** It decoded each in full just to
read its `FILTER` card before grouping them — under a comment saying it read
the header alone — then again to stack it. `read_fits_header` now reads a
block at a time as far as the `END` card and returns exactly the header
`read_fits` would, extension layout included. Grouping 83 frames went from
2.56 s to 3 ms, and ten frames stacked to a byte-identical result either way.
On a warm disk cache the saving is lost in the noise of a whole stack; it is
worth its keep on a slow disk, where each frame is 120 MB to fetch. A frame
whose header reads and whose pixels do not now reaches the stacking pass, and
is passed over there, as a frame that will not line up is.

### Watching the folder

A thread lists the folder every two seconds and hands over a new listing when
anything has changed. A listing rather than change notifications, because
notifications are not delivered for network shares everywhere and a camera
controller saving over the network is the case that matters most. A listing
costs a millisecond for a night; one that takes longer is followed by a wait
ten times as long, so watching a large archive over a slow share never becomes
the main thing the disk does.

A file joins the list only once its size and modification time are the same on
two looks running, so a frame being written does not flicker into the list and
is not measured half there. Merging a listing keeps everything known about a
file that has not changed; a changed file keeps its flag, which is the user's,
and loses its measurements, which described what it used to be.

New frames are measured on arrival, stars included when the rest of the folder
has star figures. A new frame outside the usual range of any measure is named
in a message; an ordinary one arrives without a word. Someone sitting on the
last frame in name order is following the session and moves on to each new one;
anyone who has stepped back is left where they are. Stacks this program writes
into the folder are neither followed nor measured.

The run that mattered was the real application with nobody touching it: a
frame copied into the open folder was listed and measured two seconds later,
and a frame written slowly in six pieces over four seconds was read exactly
once, two seconds after it finished.

### Found on the way

- **Rescanning threw every decoded image away**, and left the list in name order
  under a menu that said it was sorted by something else. It now lets go of
  only what changed and keeps the ordering.
- **The reader does have random-input tests**, in `tests/properties.rs`; a search
  of `src/` alone had said otherwise.

### Acceptance criteria

- [x] The whole suite passes in a Linux container, and `check.sh` runs it.
- [x] Every prefix of a valid file reads as finished or truncated.
- [x] A frame still being written opens once finished, without an error.
- [x] A file cut short long ago is reported as damaged.
- [x] Stepping away from a frame being written stops waiting for it.
- [x] Measuring reads one frame ahead, keeps the order asked for, and a cancel
      with a frame waiting to be handed over still finishes.
- [x] A frame written into the open folder joins the list and is measured.
- [x] Sitting on the newest frame follows the session; elsewhere, nothing moves.
- [x] A new frame unlike the rest is pointed out; an ordinary one is not.
- [x] A frame rewritten on disk is shown as it is now.
- [x] A frame deleted elsewhere leaves the list.
- [x] A stack written into the folder is neither followed nor measured.

### Not done

- **The message is a passing one.** A frame that stands out is named for a few
  seconds; after that it is only coloured, and only under the ordering in force.
- **Nothing is flagged or deleted because it stands out.** As everywhere else
  here, the tool points and the user decides.

---

## Phase 20 — Rejection That Judges Each Frame By Itself

Stacking ten frames of the Barnard's Loop night with rejection on left out 212
million samples of 1.84 billion: 11.5 per cent, and 43 per cent of the noisiest
frame. Almost none of it was satellites or cosmic rays. The stack came out
**twenty per cent noisier than no rejection at all**, and its brightest stars
0.6 per cent too bright.

### What was wrong

Each pixel's allowance came from its own samples, and three things made that
allowance wrong:

1. **It was weighted.** The quiet frames counted up to twenty times what the
   noisy ones did, so the spread was essentially the quiet frames' noise.
   A frame three times noisier failed against it wholesale.
2. **Setting the brightest sample aside made it too narrow.** That step stopped
   a satellite excusing itself, and cost the spread its upper tail: on ten
   frames of pure noise it rejected 1.4 per cent where chance says 0.27.
3. **One allowance served every frame.** Even unweighted, a frame three times
   noisier than its neighbours lost up to 17 per cent of a colour.

A fourth was found while fixing them: **the second pass placed frames
differently from the first.** A fitted alignment holds a turn of a
hundred-thousandth of a radian, which sent the first pass down the resampling
path and left the second placing the frame to the nearest whole pixel. Each
sample was then judged against figures it had never contributed to.

### What it does now

Each sample is judged against **the other frames at that position, with itself
left out**, in units of **its own frame's noise**:

- Leaving the sample out of its own test is what stops a satellite excusing
  itself, without narrowing the spread for everything else.
- The brightest of the others is set aside as well, so that two outliers in one
  pixel — a satellite and a cosmic ray — cannot excuse each other. That is the
  one place the old rule was right.
- The scatter of the others, measured in units of their own noise, is about one
  per sample on sky and much more across a star, where the light moves with the
  seeing. The allowance widens where the sky itself varies.
- The threshold is Student's t for the number of frames, not a flat three
  deviations, so pure noise loses the same 0.27 per cent whether there are six
  frames or sixty.

Noise is measured **per colour, on the frame as it is stacked**, from second
differences along a row, which cancel a level and a slope and so are blind to
vignetting and nebulosity. The single figure from the raw frame said the last
frame of that night was three times as noisy as the first; in each colour it
was between two and two and a half.

A resampled frame is quieter than the frame it came from, by a factor the
resampling itself works out, and is judged by the noise it has once placed.
Without that, the reference frame — the one never resampled — is the odd one
out and is rejected wherever it differs from the rest.

### What it measures

Ten 61-megapixel frames of that night:

| | Old rule | New rule | No rejection |
|---|---|---|---|
| Samples rejected | 211,822,495 (11.5%) | 10,877,147 (0.59%) | — |
| Noise, frame centre (R) | 9.31 | 7.86 | 7.75 |
| Noise, a corner (R) | 2.65 | 2.45 | 2.42 |
| Brightest stars (R) | +0.60% | +0.02% | — |
| Time | 7.5–8.2 s | 10.8–11.2 s | 3.9 s |
| Peak memory | 14.0 GB | 11.7 GB | — |

On pure noise, in simulation and in the tests: 0.27 per cent rejected with the
sample left out, 0.43 with the brightest of the others out too, whatever the
mix of frame noises. The old rule: 8.3 per cent on that night's mix.

Every outlier the old rule caught is still caught — a satellite, a satellite
with a cosmic ray in the same pixel, a faint trail eight deviations above a
quiet frame — except a cosmic ray only five deviations above the noisiest
frame's noise, which the old rule "caught" only because it was throwing that
frame away regardless.

### The cost, and where it went

The second pass reads every recorded figure for every sample of every frame:
1.84 billion times here. Two things were done about it, and one thing was left:

- **Tested squared, and multiplied through by quantities known to be positive**,
  which is the same decision without three divisions and a square root.
  4.02 s → 3.63 s.
- **One record a sample rather than six arrays**, and the brightest set aside
  once at the turn into the second pass rather than once per sample judged.
  3.63 s → 3.14 s. Four pixels of 183 million changed by the rewrite, by
  rounding.
- **The job no longer copies the first pass** to keep a fallback: 0.6 s and
  several gigabytes.

What remains is that nearly every frame is resampled, in both passes now that
they agree. Resampling costs about 2.4 s of the 10.7 here.

### Not done

- **Nearly every frame is resampled.** A fitted alignment carries a turn of
  about 10⁻⁵ radians, which moves a pixel by a thousandth of one, and the code
  resamples for any turn at all — its own comment says "almost no frame needs
  this". Resampling only for a turn that moves a corner by more than half a
  pixel takes the stack from 10.7 s to 7.7 s, and changes the image: frames go
  down to whole-pixel placement, which is sharper but leaves up to 0.7 of a
  pixel of misregistration. Rejection then finds 19.1 million samples rather
  than 10.9, most of it real disagreement at the stars. A decision about the
  picture, not about speed, and so left to the user.
- **Frame weights still come from the raw frame's single noise figure**, which
  overstates how much the colour channels' noise grows. Weighting decides what
  a frame counts for, not whether a sample is ordinary, so this no longer
  affects rejection.
- **Noise is measured over the whole frame.** A frame whose sky gradient is
  steep has more noise where it is brighter, and one figure covers both.

### Acceptance criteria

- [x] Pure noise loses what chance says, whatever the mix of frame noises.
- [x] What is rejected does not change when frames are weighted differently.
- [x] A satellite, and a satellite with a cosmic ray in the same pixel, are
      both left out.
- [x] A faint trail eight deviations above a quiet frame is left out.
- [x] A resampled frame is judged by the noise it has once resampled.
- [x] A turned frame is judged where it was placed.
- [x] A channel's noise is measured through gradients and stars.
- [x] The chances match published tables of the normal and t distributions.
- [x] Too few frames hands the first pass back rather than copying it.

---

## Phase 21 — Placing Frames Between Pixels

A mount does not drift in whole pixels, so nearly every frame of a stack
belongs somewhere between the reference's pixels. There were two ways of
putting it there, and both cost the picture. A frame that only needed shifting
went to the nearest whole pixel: sharp, but up to 0.7 of a pixel out, and a
stack of frames each a different fraction out is a stack of slightly doubled
stars. A frame with any turn at all — and a fitted alignment always has one,
of about a hundred-thousandth of a radian — was blended from the four nearest
pixels, which puts it in the right place and blurs every star.

### What it does now

Every frame but the reference is placed by the Lanczos kernel of radius three,
the standard in astronomical registration, in `fits-core/src/resample.rs`:

- **Two passes** — along the frame's rows, then down the result's columns —
  which is exact for any shift, turn, and the half turn of a meridian flip, at
  twelve pixels read for each placed rather than thirty-six. The weights come
  from a table at a two-thousandth of a pixel.
- **Straight lines stay straight.** Lanczos as usually written does not
  reproduce a line: a quarter of the way between two pixels it reads from
  0.2303 of the way, and a star placed there lands a fiftieth of a pixel short.
  Found because the tests' stars landed 0.02 pixels out. The table's weights
  are corrected, once, by the least change that makes them exact.
- **Rings are judged against the frame's noise.** The kernel's negative lobes
  dig a dark ring beside a very sharp star: five per cent of its peak at a
  pixel across, 0.8 at two, and 0.016 per cent at the 2.8 pixels this rig
  gives. A dip below both of the nearest two pixels deeper than three
  deviations of the frame's noise is taken for a ring, and those two are
  blended there instead. The first rule tried — PixInsight's, comparing the
  negative lobes with the positive — clamped 31 per cent of ordinary noise
  back to the blend it was meant to replace.
- **Rejection is told how much noise survived** the placing, from the same
  table: all of it on a pixel, 0.62 of it midway between four.

### What it measures

Ten 61-megapixel frames of the Barnard's Loop night, stacked three ways:

| | Blended (0.1.8) | Whole pixels | Lanczos |
|---|---|---|---|
| Median star width | 3.310 px (5.94″) | 3.238 px | **3.155 px (5.66″)** |
| Width, frame centre | 2.995 px | 2.943 px | **2.861 px** |
| Width, a corner | 5.098 px | 5.040 px | **4.985 px** |
| Roundness | 0.783 | 0.802 | **0.808** |
| Background noise, red | 2.41 | 2.80 | 2.90 |
| Samples rejected | 10.88 M | 19.05 M | **9.42 M** |
| Time, with rejection | 10.1–10.3 s | 7.2–7.3 s | 10.6–11.1 s |
| Time, without | 3.9 s | — | 4.2–4.3 s |

Stars are 4.7 per cent narrower than 0.1.8's and rounder, and fewer samples
disagree because the frames line up better. The background noise figure
rises by a fifth, and that is not new noise: blending was smoothing the grain
away along with the stars. Whole-pixel placement, which does not smooth at
all, reads within four per cent of the kernel.

### Where the time went

The first version cost 3.5 s on that stack. Most of it was not the kernel:

- **The row pass needs no table at all for a real frame.** With a turn of a
  hundred-thousandth of a radian, the fraction a pixel lands at drifts by a
  millionth of a pixel along a row, so one set of weights serves the whole row
  and the kernel slides along it — forwards, or backwards for a flipped frame.
  Only a frame turned by a measurable angle is worked out pixel by pixel.
- **The weights are passed in**, not fetched through a lazily built global
  for every pixel, and whether any of the six pixels is undefined is asked of
  their sum, once, rather than of each.
- **Inlining was the rest.** Profiling the application showed the per-pixel
  step compiled as a call in one build and inlined in another; the stand-alone
  timing had it inlined and saw half a second where the application saw three.
  It is now always inlined, and `stack/add a 24 MP frame between pixels` in the
  benchmarks watches it: 27 ms against 3.7 ms for a frame on whole pixels.

### Acceptance criteria

- [x] A frame moved by whole pixels is placed unchanged.
- [x] A star placed by a fraction lands within 0.002 of a pixel of where it
      belongs, at its own width; blending widens it several times as much.
- [x] A star turned, and a star from across the meridian, land where the
      arithmetic says.
- [x] Smooth sky is reproduced at least ten times as accurately as blending.
- [x] The weights place a straight line exactly at every table step.
- [x] A star sharper than any real one digs no ring deeper than the noise; a
      star as wide as a real one is not clamped at all.
- [x] Ordinary noise is clamped less than 0.2 per cent of the time.
- [x] The noise said to survive placing is the noise that does.
- [x] Nothing is invented near an edge or an undefined pixel.
- [x] Frames a fraction of a pixel apart stack to stars within 3 per cent of
      one frame's width; to the nearest pixel they come out wider.
- [x] A turned, shifted frame from across the meridian lands its stars on the
      reference's.

### Not done

- **Colour is still reconstructed twice for every frame**, once in each pass of
  a rejecting stack: 1.6 s of the 10.7. Phase 22 halved it instead of
  removing one of the runs; see there for why.
- **Corners are soft in every version**: five pixels against under three in the
  middle. That is the optics — tilt or field curvature — and no placement can
  take it out.

---

## Phase 22 — Faster Colour Reconstruction

A rejecting stack reconstructs the colour of every frame twice, once in each
pass: 1.64 s of a 10.4 s stack of ten 61-megapixel frames. The plan was to
remove one of the two. Timing the reconstruction first changed the plan: it was
taking 84 ms a frame, about 9 GB/s of output on a machine that moves far more,
so the cheaper thing was to make it fast — which helps both passes, and every
colour frame looked at in the viewer as well.

### What was slow

- **A branch on every pixel.** Each pixel asked the pattern which colour it
  was, and the answer alternates with every step along a row, so the processor
  mispredicted it half the time.
- **Eight neighbours read at every site**, though a green site uses four.
- **Every pixel written twice.** The planes were filled with "undefined" and
  then every pixel overwritten.
- **A loop over every pixel to find the edges**, and then **a whole further
  pass over all three planes** for the lowest and highest values.

### What changed

Each row is taken as its even pixels and then its odd ones, each a single kind
of site, with a loop written out for each kind: no question asked per pixel.
Means of neighbours that are all defined — nearly all of them — skip the check
on each while summing in the same order and precision. The ends of each row are
done in the same pass as its middle, the range is gathered as the values are
written, and the planes start as zeros.

The existing property test holds the fast path to the general one **bit for
bit**. It was widened to larger and awkward sizes — odd widths, three-pixel
strips, dense and sparse undefined pixels — and now also checks the range
against a separate pass over the planes. Swapping two colours at one kind of
site, confusing the two kinds of green site, leaving a colour out of the range,
and skipping a neighbour in the fast mean each fail it.

### What it measures

| | Before | After |
|---|---|---|
| 24-megapixel mosaic, benchmark | 32.9 ms | **15.7 ms** |
| Both passes, ten 61-megapixel frames | 1.64 s | **0.79 s** |
| Whole stack, with rejection | 10.9–11.0 s | **10.0–10.3 s** |

The stack is back to 0.1.8's time with Phase 21's sharper stars, and its output
is unchanged to the bit.

### Why not remove the second run

It now costs 0.39 s, four per cent of the stack. Removing it means placing the
raw mosaic rather than the colour frame, and so judging each sample's noise
before colour reconstruction has quietened it — a change to how rejection
works, for four per cent. Not worth it yet.

---

## Phase 23 — A Stack That Fits in Memory

Ten 61-megapixel colour frames stacked with rejection peaked at 11.5 GB. It does
not grow with the number of frames, but it is already more than a 16 GB machine
with anything else open can give without swapping, and far more than an 8 GB
one has.

### Where it went

Measured at each stage of a stack, rather than worked out:

| | |
|---|---|
| Rejection records, 34 bytes a sample | 6.2 GB |
| Running totals, 12 bytes a sample | 2.2 GB |
| The frame being worked on — raw, in colour, half placed | ~1.5 GB |
| The viewer's own images: the frame on screen and a neighbour | 1.2 GB |

### What changed

**The rejection records are single precision.** They were sums of each sample
and of its square, from which the brightest was subtracted and the scatter
found as the small difference of two large numbers — which is what needed
double precision. Two changes remove every subtraction of that kind:

- The brightest sample, which is set aside to judge the others by anyway, is
  **held apart from the start**. When a brighter one arrives, the old brightest
  joins the rest. Nothing is ever taken back out.
- The rest are kept as **a running mean and the scatter about it**, updated a
  sample at a time as Welford gave, rather than as sums.

A record is twenty bytes instead of thirty-two. Its figures match a
double-precision calculation over three hundred samples of a sky at 50,000
counts: the scatter to a thousandth, the mean to a fiftieth of the quietest
frame's noise, which is all a comparison with a sample needs. Sixty frames of
that sky still lose only what chance says.

**The totals are single precision, summed above the sky.** Summed as they are,
five hundred frames of a sky at 30,000 counts reach tens of millions, where
single precision resolves two counts, and the average came out a fourteenth of
its own noise wrong. Each channel's sky, taken from the first frame, is now
subtracted before summing and added back at the end: the totals stay small where
the sky is, and a star keeps a relative precision far beyond anything visible.
Five hundred frames now land within a hundredth of their noise of the
double-precision average.

### What it measures

| Ten 61-megapixel colour frames, with rejection | 0.1.9 | Now |
|---|---|---|
| Peak memory | 11.47 GB | **8.53 GB** |
| Time | 10.8–11.2 s | 10.6–11.6 s |
| Samples rejected | 9,418,933 | 9,418,932 |
| Star width, roundness, background noise | | unchanged |

### A colour at a time, when memory is short

The stack's own figures were still 5.5 GB of the 8.5. Stacking red, then green,
then blue takes them to 1.8 GB, but reads every frame three times as often,
which costs little from an internal disk and seconds a frame from a slow
external one. So it is done only when all at once would not fit.

**What fits** is half the machine's memory and four fifths of what the system
says is free, less what the viewer already holds. Half, because macOS reports
far more free than it can give without compressing and swapping — 60 GB free
on a 68 GB machine using 42 GB and 12 GB of swap — and the free figure too,
because on a busy Linux or Windows machine half of everything may already be
spoken for. A stack is reckoned at 30 bytes a sample for its figures and 32 a
pixel for the frame being worked on, which matches the 7.46 GB measured for the
Barnard's Loop night stand-alone. A 16 GB machine splits that stack; a 32 GB
one does not. Asking the system is the one thing the standard library cannot do
on every platform, so it goes through `sysinfo`. Its current release needs
Rust 1.95, and the minimum was raised from 1.92 to match rather than holding it
at an older release.

The frames are lined up once, in the first colour's first pass; each further
colour reads them again and adds its channel where they were put. A stack can
now take some of a frame's channels, straight from the frame, and every figure
is worked out exactly as when all three go in together: **the result is the same
to the bit**, which a test holds on colour frames with fractional shifts, a turn,
a meridian flip and a satellite in one colour, with rejection and without.

| Ten 61-megapixel colour frames, with rejection | All at once | A colour at a time |
|---|---|---|
| Peak memory, viewer included | 9.27 GB | **5.47 GB** |
| Time, files already in memory | 11.2 s | 14.4 s |
| Values that differ | | **none of 183,514,464** |

The message at the end of a stack says when it was split, and so does the
file's history.

### Not done

- **The viewer's images** stay while a stack runs. Only the prefetched
  neighbour could go without blanking the screen, a quarter of a gigabyte.

---

## Phase 24 — A Calibration Library

Calibration was chosen by hand: build or load a master dark and flat and apply
them. Forget, or choose one of the wrong exposure or temperature, and the stack
carries vignetting, dust shadows or amplifier glow, and nothing says so. The
L-Pro stack of the Barnard's Loop night had a gradient for exactly that reason:
no flat had been applied.

### What it does

**Reads a library once.** Every FITS header under a folder, a few kilobytes
each: 585 frames of a real library in 85 ms. Frames are gathered into sets
taken the same way — folder, kind, camera, size, binning, gain, offset,
exposure, cooler setting, and for flats the filter. Lights, and anything that
does not say what it is, are passed over; so is anything hidden, which includes
its own masters.

**Matches each night.** For each filter of the lights being stacked or exported:

- **A dark:** the same camera, size, binning, gain, offset and exposure, the
  cooler within two degrees. Of those, the closest in temperature, then **the
  most frames**, then the nearest in date. Frames before date: on the real
  library the date-first rule picked a night's own five darks over forty taken
  a day later, which is the wrong way round for a cooled sensor.
- **A flat:** the same camera, size, binning and filter, **nearest in date**,
  since dust moves. Gain, exposure and temperature do not matter to a flat —
  that library's flats were taken with the cooler off, at +34 °C.
- **Its dark:** a flat dark of its exposure, else a dark of it, else a bias.

A miss says what was looked for and what there is instead: *no 180 s dark near
−10 °C; the nearest was taken at −14 °C*, or *no darks at gain 100, offset 3*.
Both are real: three Pleiades nights ran warmer than any dark, and one used a
different offset.

**Makes masters a frame at a time.** A set is combined by the stack's own
outlier-rejecting average, reading each frame twice, rather than by holding
every frame and taking the median:

| 40 × 180 s darks | Median, all at once | A frame at a time |
|---|---|---|
| Peak memory | 10.7 GB | **2.4 GB** |
| Time | 4.8 s | 8.0 s |
| Noise in the master | 0.91 | **0.77** |

The average sits about a count above the median: dark signal is skewed, and
the lights carry its average, not its median. Flats have their dark taken off
before they are normalised, by the same normalising the hand-built flats use.

**Keeps them.** In `.fitsview-masters` inside the library, named for what each
is and a fingerprint of every frame's path, size and time of change — and for a
flat, of its dark's frames too. A set that gains, loses or changes a frame is
made again. A library that cannot be written to still gets its masters.

**Says so before the stack, and after it.** The Calibration panel lists each
filter of the open folder with its dark and flat, or in warning colour why
there is none, and how far a flat is from the night when it is more than a
month. The message at the end of a stack counts what was missing; the lines
stay in the panel; and each stack's and exported file's history names its dark
and flat, or what was missing, in plain ASCII — a `HISTORY` card turns anything
else into a question mark.

**A master chosen by hand always wins**, dark and flat separately. A library on
a drive that is not plugged in is said to be not found, not taken for one with
nothing in it.

### What it measured

Ten L-Pro frames of the Barnard's Loop night, through the application, with a
library of the real darks, flats and biases:

| | Without the library | With it |
|---|---|---|
| Corners' sky below the centre's | 22–27 % | **9–15 %** |
| Samples rejected as outliers | 16.5 M | **11.6 M** |
| Time | 13.5 s | 48 s the first time, **14.1 s** after |

The flat roughly halves the fall-off at the corners, and taking the dark off
removes the hot pixels that rejection had been catching. What is left is not
symmetrical, so it is not all vignetting: the only L-Pro flats were taken 103
days before, and anything moved in the optical train since leaves them not
quite matching, and some of it is the sky's own light-pollution gradient, which
no flat can take out. Fresher flats would do more; the gradient of the sky needs
background extraction.

**Corrected in Phase 27: this measurement was wrong about the flat.** The L-Pro
flats of 2024-10-04 were taken with something shadowing the bottom of the field:
the master reads 0.32 along its bottom edge against 1.21 in the middle. Dividing
by it multiplied the bottom of each frame about fourfold, and that brightened
the two bottom corner boxes; the corners measured closer to the centre because
half of them had been made too bright, not because vignetting was taken out.
Measured over the whole sky, the flat left these frames less even than they
were. The dark's part of the result — the hot pixels, and fewer samples rejected
— stands.

### Acceptance criteria

- [x] Frame types are read however capture programs write them.
- [x] The dark of the same exposure and temperature is chosen from near misses;
      more frames beat a nearer date; a miss is explained.
- [x] The flat through the same filter nearest in date is chosen; a miss names
      the filters there are flats for.
- [x] A flat's dark is a flat dark, then a dark, then a bias.
- [x] A master keeps hot pixels and loses a cosmic ray, is kept, and is made
      again when a frame changes.
- [x] A master flat has its dark taken off before it is normalised.
- [x] A stack through the application has the library's dark taken off and its
      flat divided out, and says so in its history.
- [x] A missing flat is said in the panel, the message and the file.
- [x] A dark chosen by hand wins.
- [x] A library that is not there is not taken for an empty one.
- [x] Export calibrates from the library too.

### Not done

- **The frame on screen is not calibrated from the library.** Masters can take a
  minute to make the first time; doing that on opening a folder would make the
  viewer wait. Stacking and export use it.
- **A filter group of mixed exposures** gets the dark of its first frame's, and
  the panel says one dark suits only one of them.

---

## Phase 25 — Reading Ahead

Stacking and making masters read and prepared each frame, then added it, one
after the other: while a frame came off the disk the processors waited, and
while it was added the disk did. Measuring a folder had been changed to read a
frame ahead in Phase 19, for a third of its time; these had not.

### What changed

A small helper, `ahead::each`, runs the work on a thread of its own exactly one
item ahead of the consumer, in order, and stops making items as soon as the
consumer stops taking them. Its tests hold the order, the stopping, the overlap
— ten items of 20 ms making and 20 ms using take about 220 ms rather than 400 —
and that no more than two items ever exist at once.

- **A stack's first pass** does everything about a frame that does not depend
  on the others on the thread ahead: read, calibrated, reconstructed, measured,
  and searched for stars. Choosing the reference, lining up and adding stay on
  the consumer, in order, which is what keeps the result the same. The frame as
  it came off the disk is let go of on the thread ahead once it is measured.
- **A stack's later passes**, and each further colour, prepare a frame ahead.
- **Making a master** reads a frame ahead in both passes.

### What it measured

Ten Barnard's Loop frames, calibrated from the library with its masters kept,
the released build and this one interleaved:

| | Before | After |
|---|---|---|
| Stacking | 11.7–12.4 s | 10.2–11.6 s |
| Master of 128 biases | 16.1–16.5 s | 13.5–13.7 s |
| Master of 40 darks | 5.4 s | 4.4 s |
| Stack, masters: bit for bit | | **the same** |

Masters gain the most, being mostly reading. Stacking gains about a tenth: its
adding already keeps every core busy, and the thread ahead competes for them.

The price is the frame waiting: a prepared colour frame, about a gigabyte on
61 megapixels. Measuring for it showed the estimate that decides when to stack
a colour at a time had also never counted the library's master dark and flat.
The stacking job alone now peaks at 9.36 GB all at once and 5.81 GB a colour at
a time, and the estimate was set from that: 63 bytes a pixel of working memory
beside the stack's own figures, where it had assumed 32.

---

## Phase 26 — Background Extraction

A toggle, `E`, that takes a smooth gradient out of what is displayed: light
pollution, the moon, vignetting a flat did not remove. For judging a frame or a
stack by eye, and never written to a file.

### How

`fits-core/src/gradient.rs`. The frame is cut into boxes, 32 across its longer
side, and each box's sky taken as the median of its pixels once the stars are
clipped away. A polynomial surface of order 2 is fitted through those by least
squares, over coordinates from −1 to 1 so that it stays well conditioned; boxes
more than two deviations *above* the surface — nebulosity, a galaxy, the glow
round a bright star — are dropped and the surface fitted again until none are,
while boxes below it must be twice as far out to go, since what is darker than
the sky is rarer. The surface is taken off each colour separately and that
colour's typical sky put back, so the stretch still has a sky to set and the
colour balance is unchanged. Along a row the surface is a polynomial in x alone,
found once for the row, so a pixel costs a few multiplications.

### What it did to a real stack

Ten L-Ultimate frames of the Barnard's Loop night, which takes in M42, stacked
without calibration: extraction evened the sky and brought out dust and faint
nebulosity across the whole field that the gradient had hidden, with M42 kept
whole. 89 ms on the 61-megapixel colour stack; about 100 ms more to show each
new colour frame while it is on.

A background mesh — boxes judged against their neighbours, median-filtered,
interpolated — was tried in a prototype as a more flexible alternative. It
followed nothing the polynomial missed and left a dark ring below M42, where the
nebula's outer light lifted the boxes around it. The polynomial stayed.

### What it found on the way

The same frames stacked **with** the calibration library came out with a bright
glow along the bottom edge that no gradient model removed. It was not in the
sky: the stack without calibration had none. The library's only L-Ultimate flat,
from 2024-10-04, reads 0.33 along its bottom edge against 1.27 in the middle and
1.26 along its top — something shadowed the bottom of the field when it was
taken — so dividing January's frames by it multiplied their bottom edge
fourfold. The library chose it because it was the only one; a flat that makes a
frame's sky less even than it was is a flat that does not match. Phase 27 tries
each flat on the frames before using it.

### Acceptance criteria

- [x] A tilt and a bowl come out, and stars keep their height above the sky.
- [x] A nebula an eighth of the frame across keeps more than 80 per cent of its
      brightness.
- [x] An even sky is left alone.
- [x] Each colour loses its own gradient and keeps its own level.
- [x] Undefined pixels stay undefined; a frame too small to measure is left.
- [x] The displayed sky evens out with the toggle on, and is exactly as it was
      with it off; the file is never changed.
- [x] `E` toggles it, and the setting is remembered.

### Not done

- **It runs as each frame is shown**, on the interface's own thread: 100 ms on a
  61-megapixel colour frame. The loader thread could do it instead.
- **Only for display.** A stack can be written with its gradient taken out once
  the display has shown it can be trusted.

---

## Phase 27 — A Flat Must Suit the Frames

The library chose a flat by filter and date alone. A flat that was taken badly —
a shadow across the field, a dew cap in the way, the camera turned since — was
still chosen, and pressed its faults into every frame. Phase 26 found one: both
flats of 2024-10-04, L-Pro and L-Ultimate, a third as bright along the bottom
edge as in the middle.

### How

A flat is tried on the frames before it is used. `gradient::unevenness`
measures how uneven a frame's sky is: the frame cut into boxes 32 across, as for
background extraction, each box's sky taken with the stars clipped away, and the
spread between the 5th and 95th percentile boxes divided by the median box.
Three frames are sampled — the first, middle and last of the night — and each
measured with the dark taken off, then again with the flat divided out as well.
The flat is used if, on the median of the three, the sky is no more than 1.2
times as uneven with it as without.

A flat that suits evens the sky, or leaves it about as it was where vignetting
is slight and the sky's own gradient dominates. A shadowed one leaves it far
less even. On the real data, the ratio for the December L flat on its own
nights was 0.37 to 1.03; for the October flats on January's frames, 1.19 to
1.87, with a median of about 1.65. The 1.2 sits between them, nearer the good
side, since one bad flat costs a whole stack while a flat passed over only
leaves vignetting that background extraction can take out.

The library offers every flat for the filter, best first; the first that suits
is used. When none does, there is no flat, and the panel, the message and the
stack's history all say why: "none of the flats suits these frames, so none is
used", with the first choice's figures and how many others did no better. The
figures go in the report either way — "sky 77% uneven without it, 78% with it"
— so a flat that was used can be judged too.

The panel tries flats whose masters are already kept, reading the three frames
in the background; one not yet made is said to be tried when stacking. Stacking
makes the master, tries it, and moves on to the next if it does not suit. Export
tries flats on the frames taken alike — same filter, exposure, size, binning,
gain, offset, temperature and camera — since those are what calibrate alike. A
flat chosen by hand is never tried: it wins, as before.

### What it measured

| Frames | Flat | Sky uneven, without → with | Verdict |
|---|---|---|---|
| Barnard's Loop, L-Ultimate, 2025-01-15 | four of 2024-10-04/05 | 119 % → 154–169 % | none used |
| IC 434, L | the December L flat | 77 % → 78 % | used |

Trying the flats cost 2.3 s in the panel and 1.0 s in a stack, with the masters
already kept. IC 434's sky barely changes on the median, though single frames
measured earlier went from 66 % to 28 % and 65 % to 24 %: its sampled frames
are dominated by a twilight gradient no flat can take out, which is why a flat
is let through at a little worse, rather than required to be better.

### Acceptance criteria

- [x] Unevenness is near zero for an even sky and grows with a gradient or a
      shadow; a frame too small to measure is not measured.
- [x] Every flat for a filter is offered, best first.
- [x] A flat that leaves the sky less even is passed over for an older one that
      suits, in the stack and in the panel.
- [x] With only an unsuitable flat there is none, and the panel, the message
      and the file say why.
- [x] Flats are tried on the first, middle and last frames.
- [x] A flat chosen by hand is not tried.

### Not done

- **One test for the whole night.** A flat that suits the start of a night and
  not its end — the camera turned halfway — is judged on the median of three.
- **The threshold is set from one observer's data**, two filters and two
  nights. It is a constant, `FLAT_MAY_WORSEN`, and the report gives the
  figures, so a flat passed over wrongly can be seen and chosen by hand.

---

## Phase 28 — What a Read-Through Found

Three faults found by reading the code rather than by using it, each of which
gave a wrong result and said nothing.

### What was wrong, and what was done

**Calibrated copies were stacked beside their frames.** A folder is searched
two levels down, so an export into a subfolder of the open folder — `calibrated`
is the obvious name for one — put its copies in the list. Three frames exported
and then stacked reported six, with the dark taken off three of them twice; a
second export wrote `_cal_cal.fits`. A stack is told apart by its name, but a
copy's name is the user's frame's name, so a copy is told apart by a card,
`FITSVCAL = T`, as a gain map is by `FITSVFLT`. `jobs::frames_to_stack` is the
one place that decides what a stack is made from, used by the stack and by the
panel's plan alike: copies are left out while there are frames that are not
copies. A folder of nothing but copies is stacked from them and not calibrated
again, whatever is chosen by hand, and the stack's `HISTORY` says so. Export
leaves copies out and counts them in its message.

**Two nights' frames of one name were exported over each other.** The copy was
named for the frame alone and written straight into the chosen folder, while
the list holds every night below the folder that is open. The second
`light_0001_cal.fits` replaced the first and the message still counted two.
Copies are now written below the chosen folder as the frames are below the open
one (`jobs::output_path_for`).

**A cleared master came back.** `Clear` forgot the master and did not tell the
folder's sidecar, so opening the folder again loaded and applied it. Clearing
the flat also left its path behind, which the next thing recorded wrote out
again. Both now record what they did. `Clear` beside the darks used to clear
the flat too, though it says darks and sits under Darks; it clears the darks.

### Acceptance criteria

- [x] An exported copy carries the card, and a frame does not.
- [x] Copies below the open folder are left out of a stack and of the plan.
- [x] A folder of copies stacks, and a dark in force is not taken off again.
- [x] A second export writes nothing new and says how many it left out.
- [x] Frames of the same name in two subfolders are both exported.
- [x] A cleared dark or flat stays cleared when the folder is reopened.
- [x] Clearing the darks leaves the flat.

### Not done

- **Copies are still listed, measured and displayed as frames.** With a dark
  switched on, a copy on screen has it taken off again; only the stack and the
  export know better.
- **Copies exported before this carry no card**, and are still taken for
  frames.
- **`a.fits` and `a.fit` in one folder** are both written as `a_cal.fits`.

---

## Phase 29 — Each Night Its Own Calibration

The fourth fault from the same read-through, and the worst: it gave a wrong
stack and said it was calibrated.

### What was wrong

A stack is of a filter, and a filter's dark and flat were chosen once, by how
its first frame was taken. A target's folder holds every night of it, so every
night after the first was divided by the first night's flat. Dust moves and
cameras are turned between evenings; a flat from the wrong one divides dust in
where there is none and leaves the real dust where it was. Export chose by how
a frame was taken but not by when, so it did the same. The panel warned that a
filter's frames were not all one exposure and then gave them all one dark.

### How

- **A group is what one dark and one flat suit** (`masters::Group`): one
  filter, taken one way — exposure, gain, offset, set temperature, binning,
  size, camera — on one night. `masters::groups_from` makes them from headers
  alone, and the stack, the export and the panel's plan all use it.
- **A night is told by the gap before it**, six hours (`NIGHT_APART`), not by
  the date. `DATE-OBS` is universal time, and a night in Europe runs across its
  midnight; by the date it would be two nights, and the half after midnight
  would be nearer in date to the next evening's flats than to its own. Cloud
  and a meridian flip are shorter than six hours, and the day between two
  nights is longer even at midwinter in the north. Frames that do not say when
  they were taken are a group together.
- **One stack per filter still.** Each frame is calibrated with its own group's
  masters as it is read, in every pass, and then lined up and added as before.
  The frames keep the order they came in, so the frame the rest are lined up
  with is the one it always was. Each frame is already brought to the
  reference's sky before it is added, which is what lets a night with its dark
  taken off sit beside one without.
- **A night with nothing to calibrate it goes in as it came.** The stack is
  made and can be opened; the message counts the frames that went in
  uncalibrated, and the panel and the file's history name the night and what it
  lacked. Chosen over leaving the night out, or refusing to stack: nothing is
  dropped without being said, and the user decides whether it will do.
- **A group is named by what sets it apart** from the others of its filter and
  no more: `L-Pro` when it is alone, `L-Pro, 2025-01-16` when there are nights,
  `L-Pro, 60 s` when there are exposures. Two nights begun on one date get the
  time as well.
- **Masters are shared** (`masters::Made`). Nights that the same dark suits
  hold the one copy of it — a 61-megapixel master is a quarter of a gigabyte —
  and one that could not be made is remembered with why, not tried again for
  each night. Flats are let go of between filters. What the masters of further
  nights take comes out of the room the stack is given (`memory::room_beside`),
  so a stack of many nights goes a colour at a time sooner rather than
  swapping.
- **Nothing to choose between, nothing split.** Without a library, with both
  masters chosen by hand, or with a folder of calibrated copies, every frame
  gets the same and the lines are said once for the filter, as before.

### Acceptance criteria

- [x] Two nights of one filter, the camera turned between them, a flat for
      each: the stack's sky is even, and it slopes by a fifth if both nights
      are given the first night's flat.
- [x] The panel plans each night apart, and the stack's history names each.
- [x] Two nights the same dark suits hold one copy of it.
- [x] A night with neither dark nor flat is stacked with the rest, counted in
      the message, named in the panel and the history, and the stack is listed.
- [x] An export gives each night's copies that night's flat.
- [x] A night across midnight is one night; cloud for a few hours does not make
      two; two nights begun on one date are told apart.

### Not done

- **A flat chosen by hand goes to every night**, as the user asked for; only
  what the library chooses is by night.
- **An export holds every night's masters until it ends.** A stack lets flats
  go between filters; an export of many nights of full frames holds a quarter
  of a gigabyte for each night's flat.
- **A frame with no `DATE-OBS`** cannot be given a night, and is matched as if
  no date were known: the flat with the most frames, not the nearest.
- **The viewer still calibrates what is on screen** with the masters chosen by
  hand alone; the library's choice is seen only in the stack and the export.

---

## Phase 30 — Nothing Written Over, Nothing Waited For

Three more from reading the code: one lost a file, two made the window wait.

### What was wrong, and what was done

**An export wrote over whatever had its copy's name.** A copy of `a.fits` is
`a_cal.fits`, written with a rename that replaces what is there. A frame of the
user's own called `a_cal.fits` was replaced, not put in the trash; `a.fit` and
`a.fits` in one folder were both written as `a_cal.fits`, and Phase 28 left
that as not done. A copy now replaces a file only if it is one fitsview
exported, known by its `FITSVCAL` card, so exporting again still updates the
copies it wrote. Anything else of that name, or a name already taken in this
export, ignoring case, sends the copy to `a_cal_2.fits`, `a_cal_3.fits` and so
on (`jobs::first_free`); the message counts how many. Stacks are told apart by
name only, and `stack_Ha 7nm` and `stack_Ha-7nm` were both made safe as
`stack_Ha-7nm.fits`, the second replacing the first in one run; the second is
now `stack_Ha-7nm_2.fits`. A stack still replaces a stack of its name from an
earlier run, and a file of that name that fitsview did not write, as the user
decided.

**The stretch copied the whole frame to measure a sample of it.**
`compute_stretch` turned every value into an `f64` — 1.47 GB for 61 megapixels
in colour — and then took one in so many. It now takes the sample first and
converts only that, with the same result to the bit, which a test compares
against the old way: 209 ms to 13 ms on that frame, on the interface's thread.

**Calibration ran on the interface's thread.** Taking off the dark, dividing by
the flat, reconstructing colour and taking out the gradient came to 230 ms a
61-megapixel colour frame, during which the window did not draw or answer.
`prepare.rs` does it on a thread of its own, `fitsview-prepare`, which keeps
only the newest request: stepping through frames faster than they are made
ready makes only the one stepped to. The frame on screen stays, with the
loading indicator, until the next is ready. A frame made ready with settings
since changed is thrown away (`prepared_generation`), and one made ready after
the user moved on is kept in the cache, so stepping back shows it at once.

### Acceptance criteria

- [x] An export never writes over a file it did not write, FITS or not, and
      writes its copy beside it under a numbered name.
- [x] Exporting again replaces the copies written before.
- [x] Two frames whose copies share a name, whatever its case, are both kept.
- [x] Two filters made safe alike each keep their stack.
- [x] The stretch is the same to the bit, mono and colour, with gaps in the
      data.
- [x] A calibrated frame is made ready without the interface waiting for it;
      one made ready with settings since changed is never shown; moving on
      shows the frame moved to.

### Not done

- **Each calibrated frame newly visited still takes about 230 ms to appear.**
  The window answers meanwhile; making the neighbours ready ahead, as the
  loader reads ahead, would hide most of it at the cost of CPU and memory.
- **Combining flat darks, loading and saving a master, and restoring a folder's
  masters** still read or write on the interface's thread.
- **Whether a frame is calibrated** is decided from whether the frame before it
  matched the master's size, so in a folder of mixed sizes a frame can be shown
  uncalibrated.


---

## Phase 31 — Out of the Window's Way, and Easier to Cull

A review asked what would most improve the application to use. It found one
cost every step through a folder still paid on the interface's thread, and five
things a night's culling wanted and did not have.

### What was wrong, and what was done

**Every new frame was still drawn where the window is drawn.** Phase 10 found
it and called moving it off the interface thread "the obvious next
architectural change"; Phases 25 and 30 moved the reading and the calibrating,
and this was what was left. Measuring the stretch, converting every sample to a
display pixel and counting the histogram came to about 16 ms for a 24-megapixel
mono frame and 26 ms for colour, against 16.7 ms for a frame at sixty a second,
so every step dropped a frame and colour visibly stuttered. `render.rs` now
does all three on a thread of its own, `fitsview-overview`, and the
full-resolution detail shown when zoomed in on another, `fitsview-detail`, so
that a pan asking for a new tile can never displace the overview of the frame
just stepped to. The window only registers the finished pixels.

Both workers keep only the newest request, the rule `prepare.rs` already
followed, so that rule now lives once in `latest.rs` and the preparer uses it
too. An answer is taken when it is newer than what is on screen, even if the
model has moved on since it was asked for: with an arrow key held, the model
always has, and waiting for an answer that matched would show nothing until the
key was let go. Until the new frame's picture is ready the last one stays up,
unless it is a different size, which would be stretched across the wrong
rectangle; then the window says it is loading. A detail is drawn with the
mapping of the overview beneath it, so it waits for that overview, and one
belonging to an older overview is never drawn over a newer one. Each worker
wakes the window when it finishes, rather than leaving the answer until the
mouse moves.

| Drawing a new frame, 24 MP | On the interface thread before | Now, on the renderer's |
|------|------|------|
| Mono, stretched | about 16 ms | 14.5 ms |
| Colour, stretched | about 26 ms | 28.3 ms |

The figures on the right are `cargo bench -p fitsview --bench display`'s new
`overview` group, which does the three together, the conversion and the
histogram side by side. What the interface thread pays now is handing a
finished image to egui; copying it to the GPU happens while painting, as it
always did, and has no benchmark here because it needs a GPU.

**The review's own numbers were off by machine load.** The first run of the
display benchmarks reported the 4-megapixel conversion at 16 ms, five times
Phase 10's figure; on a quiet machine it was 3.6 ms. Phase 10 recorded the same
lesson. It is recorded again because it happened again.

**A frame could only be kept out of a stack by deleting it.** `X` marks a frame
to reject. It is struck through in the list and left out of every stack and
export, whose closing message says how many were left out; nothing happens to
the file. **Rejected → Move to the trash** sends them all, after a confirmation
that names the first eight, and on macOS, where a deleted file cannot be put
back from inside the application, this is the undo a single delete lacks.
Rejections are written beside the keep flags in `.fitsview.json`, as a
`rejected` list left out of the file when empty, so a folder nobody has
rejected anything in reads as it did before. Keeping and rejecting take each
other off; a sidecar that somehow lists a frame as both is read as keeping it.

**The frames that stand out had to be found and dealt with one at a time.**
**Rejected → Reject the frames that stand out** marks every frame outside the
usual range of any measure the folder has, the same ranges that colour a figure
orange in the list, passing over frames marked to keep. Before the folder is
measured it says to measure it. The rejected frames still count towards the
usual ranges: a rejection is a decision about a frame, not about what a typical
frame of the night looks like.

**There was no way to flip between two frames.** `C` goes back to the frame
viewed before, and again to return, keeping the zoom and pan as stepping does.
The frame to go back to is kept in the loader's wanted list, so the flip shows
it at once however far apart in the list the two are — as read from the file.
With calibration or colour on, it may have to be made ready again first, since
the cache of prepared frames holds only three. A frame deleted, trashed
or renamed away is never what is flipped to; one removed from disk behind the
application's back is reported. Opening another folder forgets it.

**Zoom needed a wheel.** `+` (or `=`) and `-` zoom by the square root of two
about the middle of the window, and the toolbar has the same as buttons. With
Command or Control held they are left to egui, which scales the interface.

**It could only be started from a terminal.** The macOS download now holds
`fitsview.app`, made by `scripts/package-macos.sh`: an `Info.plist`, an `.icns`
drawn from the same code as the window icon by the `make-icon` example (which
uses the `png` crate, as a dev-dependency only), and an ad-hoc signature over
the whole bundle. It does not claim FITS files: macOS hands a double-clicked
file to an application as an Apple Event, which winit does not pass on, and
receiving it would take an Objective-C delegate written in `unsafe` code. The
Linux download holds a desktop entry, its icon and `install.sh`, which installs
the three under the home folder and writes the program's full path into the
entry, quoted, because a desktop session's PATH does not always include
`~/.local/bin`. The release workflow validates the entry with
`desktop-file-validate` and starts the bundled macOS program before packing
either. The window icon is now drawn at 256 pixels rather than 64, which a Dock
on a high-density display shows at full size.

**An older macOS would have closed the application as it opened.** Launched
from the Finder, older versions pass `-psn_` and a process number. The argument
parser read any unknown flag as a request for help, printed it to nowhere, and
quit. That argument is now ignored.

### Acceptance criteria

- [x] Stepping to a new frame measures, converts and counts nothing on the
      interface thread; a test asserts the frame that asks for a picture
      returns without one.
- [x] Each frame's picture is asked for once, and the last stays up until the
      next is ready, unless their sizes differ.
- [x] An older picture never replaces a newer one, and a detail is never drawn
      over an overview it does not belong to.
- [x] A rejected frame is left out of stacks and exports, survives reopening the
      folder, and is not moved to the trash until that is confirmed.
- [x] Rejecting the frames that stand out passes over frames marked to keep, and
      says to measure first when nothing is measured.
- [x] `C` returns to the frame viewed before, instantly, at the same zoom and
      pan, and never to a frame that has gone.
- [x] `+` and `-` zoom about the middle of the window.
- [x] `scripts/package-macos.sh` builds a bundle that `codesign --verify
      --strict` accepts and whose program starts; the Linux desktop entry
      passes `desktop-file-validate`, and `install.sh` writes a valid entry for
      a home folder with a space in its name.
- [x] `-psn_` is ignored on the command line.

### Not done

- **The release workflow's new packaging steps have not run on GitHub.** The
  scripts they call were run on an Apple silicon Mac and, for Linux, in an
  Ubuntu 24.04 container; the steps themselves run first at the next tag, or
  with `gh workflow run Release --ref main`.
- **Double-clicking a FITS file in the Finder** does not open it in fitsview,
  for the reason above. On Linux it does, through the desktop entry.
- **Neighbours are not drawn ahead.** The loader reads them ahead, but each
  frame's picture is drawn when it is reached, about 15 ms for mono, during
  which the last frame stays on screen.
- **The Calibration panel's plan still counts rejected frames.** It reads
  every frame's header off the interface thread, and doing that again on every
  `X` was not worth it; a filter whose frames are all rejected is still listed.
  Stacking and exporting leave them out regardless.
- **Neither the `.app` nor the Linux desktop entry has been launched from a
  desktop yet.** See `docs/manual-tests.md`.

---

## 9. Performance Checklist (apply throughout)

- Read files with a single `std::fs::read`; do not use `BufReader` per-element reads, and do not use `mmap` (unsafe).
- Convert pixels in parallel with `rayon`; use `from_be_bytes` on `[u8; N]` chunks.
- Never block the UI thread on I/O. All loading/calibration/export runs on worker threads and communicates via channels.
- Prefetch neighbours; cache decoded images and textures with a bounded LRU.
- Downsample display textures for very large images; keep full-res data in memory.
- Stretch via a 64 K LUT, never a per-pixel `powf`/division.
- Compute statistics (median/MAD/histogram) on a ≤ 1 M sample, never the full image.
- Hoist the BITPIX match out of the pixel loop (section 5.3). A per-pixel branch costs roughly 30 %.
- Keep `[profile.dev.package."*"] opt-level = 3` so debug builds decode images at usable speed.
- Build in `--release` for any timing measurement. Log load/convert/texture times with `log::debug!`.
- Profile before optimising further: `cargo flamegraph` on Linux/macOS.

---

## 10. Definition of Done (whole project)

- [x] All phase acceptance criteria checked, with the exceptions noted in each
      phase and gathered below.
- [x] `cargo clippy --workspace --all-targets -- -D warnings` clean.
- [x] `cargo test --workspace` green in CI on all three operating systems.
- [x] Zero `unsafe` in `crates/`: both crates carry `#![forbid(unsafe_code)]`
      and the CI guard step passes.
- [x] Every module in the test plan table (5.5) has the listed tests.
- [x] `./scripts/check.sh` passes: formatting, lints, the full test suite, the
      unsafe guard, a build at the minimum Rust version, and a Windows compile.

**On the test counts quoted in earlier phases.** Those were produced by summing
the "N passed" lines by hand, which both undercounted and, worse, ignored
failures; a broken test survived two phases that way. The figures up to Phase 8
are therefore low. `scripts/check.sh` exists because of it, and the only number
worth trusting is its exit status.
- [x] A 24 MP file opens and displays in well under one second: 4.4 ms to
      decode, 11.6 ms to compute a stretch, 17.8 ms to apply dark and flat.
- [x] Delete, rename, flag, stretch, dark and flat all work from the keyboard
      alone, and the shortcut list is generated from one place.
- [x] Images display right way up, and files containing NaN pixels render
      correctly.
- [x] Frames can be judged without leaving the application: sky background,
      noise, sharpness, and the star count, width and roundness.
- [ ] **Manual test with real files from at least two capture programs.** Not
      done: every test to date uses synthetic files. This is the one gap that
      cannot be closed without real data, and it is the most likely place for a
      surprise, since the synthetic generator writes what the standard says
      rather than what cameras actually do.
- [ ] **The manual checklist in `docs/manual-tests.md` has never been run on
      Linux or Windows.** CI proves the code builds and its tests pass there;
      nobody has watched the application draw a window on either.

### Where to look first if something is wrong

| Symptom | Likely cause |
|---------|--------------|
| Image upside down | The vertical flip in `texture.rs`; see section 4 |
| Whole image blank or one flat colour | A `NaN` reaching a statistic unguarded |
| Colour image renders grey | A per-channel measurement where one global one belongs; this has been the bug twice, in the stretch and in flat normalisation |
| Background too bright after stretching | The rescale in step 5 of the stretch was skipped |
| Uneven background after calibration | The flat divided before the dark was subtracted |
| Bright speckles after calibration | A flat with near-zero gain; check the unusable pixel count |
| A dependency resolves to a surprisingly old version | `rust-version` is too low for the version you expect; see section 3.6 |
| Lints fail in CI but not locally | The local toolchain is older than CI's; run `rustup update` |
