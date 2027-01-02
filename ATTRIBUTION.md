# Attribution

Every non-code asset in EffectCraft, with its author, source and licence. Each repository file listed here also has
a `<file>.attribution` sidecar with full details. The rules are in [AGENTS.md](AGENTS.md) §1: no Adobe
iconography, images or other Adobe assets; open licences only; every asset attributed.
`cargo xtask assets` checks that this index and the sidecars cover every asset in the repository.
The complete licence texts and copyright notices for the bundled fonts, including the fonts embedded
by the pinned egui dependency, are reproduced in [`NOTICE`](NOTICE), which every package ships; the
`assets/fonts/OFL-*.txt` files are the upstream copies kept beside the fonts.

## Native WebAssembly plug-ins

The optional `wasm-jit` feature uses the Bytecode Alliance's [Wasmtime and Cranelift](https://github.com/bytecodealliance/wasmtime)
and RustCrypto's [SHA-256](https://github.com/RustCrypto/hashes). Native hosts default to the interpreter.
The inventory covers the registry packages in the locked all-target union of normal and build dependencies
of `effectcraft-plugin`. Individual platforms use subsets. The 18 workspace and Craft packages (including
the root) use MIT OR Apache-2.0, with Apache-2.0 selected here.

Compare `cargo tree --locked -p effectcraft-plugin --target all -e normal,build --features wasm-jit`
with the same command using `--features wasm`. Count each package/version once. Versions identify the
[crates.io](https://crates.io) sources in `Cargo.lock`. Each group gives the declared licence and, for
alternatives, the selected licence. Legacy slash expressions mean OR. See [NOTICE](NOTICE) for the terms.

### Additional packages enabled by wasm-jit (58)

- `Apache-2.0 WITH LLVM-exception` —
  cranelift-assembler-x64 0.135.12, cranelift-assembler-x64-meta 0.135.12,
  cranelift-bforest 0.135.12, cranelift-bitset 0.135.12, cranelift-codegen 0.135.12,
  cranelift-codegen-meta 0.135.12, cranelift-codegen-shared 0.135.12, cranelift-control 0.135.12,
  cranelift-entity 0.135.12, cranelift-frontend 0.135.12, cranelift-isle 0.135.12,
  cranelift-native 0.135.12, cranelift-srcgen 0.135.12, pulley-interpreter 48.0.12,
  pulley-macros 48.0.12, regalloc2 0.15.4, target-lexicon 0.13.5, wasmtime 48.0.12,
  wasmtime-environ 48.0.12, wasmtime-internal-component-util 48.0.12, wasmtime-internal-core 48.0.12,
  wasmtime-internal-cranelift 48.0.12, wasmtime-internal-jit-icache-coherence 48.0.12,
  wasmtime-internal-unwinder 48.0.12, wasmtime-internal-versioned-export-macros 48.0.12
- `MIT OR Apache-2.0` (using `Apache-2.0`) —
  allocator-api2 0.2.21, anyhow 1.0.104, arbitrary 1.5.0, async-trait 0.1.92, cc 1.5.1, cobs 0.3.0,
  crc32fast 1.5.2, find-msvc-tools 0.1.14, gimli 0.33.0, hashbrown 0.16.1, hashbrown 0.17.1,
  heck 0.5.0, itertools 0.14.0, memfd 0.6.6, postcard 1.1.3, semver 1.0.28, shlex 2.0.1,
  smallvec 1.16.2, syn 2.0.119, windows-link 0.2.1, windows-sys 0.61.2
- `Apache-2.0 OR MIT` (using `Apache-2.0`) —
  equivalent 1.0.2, indexmap 2.14.2, object 0.39.1, rustc-hash 2.1.3
- `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` (using `Apache-2.0`) —
  wasm-encoder 0.254.2, wasmparser 0.254.2, wasmprinter 0.254.2
- `Unlicense OR MIT` (using `MIT`) —
  termcolor 1.4.1, winapi-util 0.1.11
- `Apache-2.0 / MIT` (using `Apache-2.0`) —
  fnv 1.0.7
- `BSD-2-Clause OR MIT OR Apache-2.0` (using `Apache-2.0`) —
  mach2 0.6.0
- `Zlib` —
  foldhash 0.2.0

### Packages shared with the interpreter in the Wasmtime and SHA-256 trees (40)

- `MIT OR Apache-2.0` (using `Apache-2.0`) —
  bitflags 2.13.2, block-buffer 0.10.4, bumpalo 3.20.3, cfg-if 1.0.5, cpufeatures 0.2.17,
  crypto-common 0.1.7, digest 0.10.7, either 1.18.0, errno 0.3.14, leb128fmt 0.1.0, libc 0.2.189,
  log 0.4.34, once_cell 1.21.4, proc-macro2 1.0.107, quote 1.0.47, serde 1.0.229, serde_core 1.0.229,
  serde_derive 1.0.229, sha2 0.10.9, syn 3.0.6, thiserror 2.0.21, thiserror-impl 2.0.21,
  typenum 1.20.1, windows-sys 0.52.0, windows-targets 0.52.6, windows_aarch64_gnullvm 0.52.6,
  windows_aarch64_msvc 0.52.6, windows_i686_gnu 0.52.6, windows_i686_gnullvm 0.52.6,
  windows_i686_msvc 0.52.6, windows_x86_64_gnu 0.52.6, windows_x86_64_gnullvm 0.52.6,
  windows_x86_64_msvc 0.52.6
- `MIT` —
  generic-array 0.14.7, libm 0.2.16
- `(MIT OR Apache-2.0) AND Unicode-3.0` (using `Apache-2.0 AND Unicode-3.0`) —
  unicode-ident 1.0.26
- `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` (using `Apache-2.0`) —
  linux-raw-sys 0.12.1
- `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` (using `MIT`) —
  rustix 1.1.6
- `MIT/Apache-2.0` (using `Apache-2.0`) —
  version_check 0.9.5
- `Unlicense OR MIT` (using `MIT`) —
  memchr 2.8.3

### Other existing registry dependencies of the plug-in crate (52)

- `MIT OR Apache-2.0` (using `Apache-2.0`) —
  chrono 0.4.45, crossbeam-deque 0.8.8, crossbeam-epoch 0.9.21, crossbeam-utils 0.8.23,
  futures-core 0.3.34, futures-task 0.3.34, futures-util 0.3.34, getrandom 0.4.3, itoa 1.0.18,
  js-sys 0.3.106, md-5 0.10.6, ndarray 0.17.2, num-complex 0.4.6, num-integer 0.1.47,
  num-traits 0.2.19, rayon 1.12.0, rayon-core 1.13.0, rustversion 1.0.23, scopeguard 1.2.0,
  serde_json 1.0.154, simdutf8 0.1.5, tempfile 3.27.0, unicode-width 0.2.2, wasm-bindgen 0.2.129,
  wasm-bindgen-macro 0.2.129, wasm-bindgen-macro-support 0.2.129, wasm-bindgen-shared 0.2.129,
  web-time 1.1.0
- `MIT/Apache-2.0` (using `Apache-2.0`) —
  core_detect 1.0.0, matrixmultiply 0.3.11, rawpointer 0.2.1, wasmi 2.0.0, wasmi_collections 2.0.0,
  wasmi_core 2.0.0, wasmi_ir 2.0.0
- `Apache-2.0 OR MIT` (using `Apache-2.0`) —
  autocfg 1.5.1, fastrand 2.5.0, multiversion_no_op 1.0.0, pin-project-lite 0.2.17,
  portable-atomic 1.15.0, portable-atomic-util 0.2.8
- `Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT` (using `Apache-2.0`) —
  wasm-encoder 0.261.0, wasmparser 0.228.0, wast 261.0.0, wat 1.261.0
- `MIT` —
  slab 0.4.12, spin 0.9.9, zmij 1.0.23
- `(Apache-2.0 OR MIT) AND BSD-3-Clause` (using `Apache-2.0 AND BSD-3-Clause`) —
  encoding_rs 0.8.42
- `0BSD OR MIT OR Apache-2.0` (using `Apache-2.0`) —
  adler2 2.0.1
- `MIT OR Apache-2.0 OR LGPL-2.1-or-later` (using `Apache-2.0`) —
  r-efi 6.0.0
- `MIT OR Zlib OR Apache-2.0` (using `Apache-2.0`) —
  miniz_oxide 0.9.1

### Locked only, outside the enabled graph (5)

- `Apache-2.0 WITH LLVM-exception` —
  wasmtime-internal-fiber 48.0.12, wasmtime-internal-jit-debug 48.0.12
- `Apache-2.0 OR MIT` (using `Apache-2.0`) —
  addr2line 0.26.1
- `MIT OR Apache-2.0` (using `Apache-2.0`) —
  cpp_demangle 0.5.1
- `MIT/Apache-2.0` (using `Apache-2.0`) —
  rustc-demangle 0.1.28

## Windows file operations

[`winx` 0.36.5](https://crates.io/crates/winx/0.36.5) by Jakub Konka and Dan Gohman
is used under Apache-2.0 WITH LLVM-exception for directory cleanup by handle.
See [`NOTICE`](NOTICE) and [`LICENSE-APACHE`](LICENSE-APACHE).

## Unix file operations

[`rustix` 1.1.6](https://crates.io/crates/rustix/1.1.6) by Dan Gohman, Jakub Konka and contributors
is used under the MIT licence for directory-relative export cleanup. See [`NOTICE`](NOTICE).

## JPEG encoder

[`jpeg-encoder` 0.7.1](https://crates.io/crates/jpeg-encoder/0.7.1) by Volker Ströbel is
used through `craft-image-codecs` under the MIT and IJG licences. See [`NOTICE`](NOTICE)
for the copyright notices and terms. This software is based in part on the work of the Independent JPEG Group.

## Bundled dependency fonts

These fonts are embedded by the pinned egui dependency (epaint_default_fonts 0.37 at
`6d518fc799681571963842f95b55a6b68431b15a`); no font file is added to this repository.
egui-icons is always embedded, `default_fonts` adds Ubuntu Light and Hack, and
`monochrome_emoji_fonts` adds Noto Emoji and emoji-icon-font. The complete copyright notices
and licence texts are in [`NOTICE`](NOTICE).

| Asset | Author | Source | Licence |
|---|---|---|---|
| `epaint_default_fonts/fonts/egui-icons.ttf` | John Slegers (emoji-icon-font) | https://github.com/storytold/egui/blob/6d518fc799681571963842f95b55a6b68431b15a/crates/epaint_default_fonts/fonts/egui-icons.txt; original https://github.com/jslegers/emoji-icon-font | MIT (complete copyright and permission text in `NOTICE`) |
| `epaint_default_fonts/fonts/emoji-icon-font.ttf` | John Slegers | https://github.com/storytold/egui/blob/6d518fc799681571963842f95b55a6b68431b15a/crates/epaint_default_fonts/fonts/emoji-icon-font-mit-license.txt; original https://github.com/jslegers/emoji-icon-font | MIT (complete copyright and permission text in `NOTICE`) |
| `epaint_default_fonts/fonts/NotoEmoji-Regular.ttf` | Google Inc. (The Noto Project Authors) | https://github.com/storytold/egui/blob/6d518fc799681571963842f95b55a6b68431b15a/crates/epaint_default_fonts/fonts/OFL.txt | OFL-1.1 (complete text in `NOTICE`) |
| `epaint_default_fonts/fonts/Ubuntu-Light.ttf` | Canonical Ltd. and Dalton Maag | https://github.com/storytold/egui/blob/6d518fc799681571963842f95b55a6b68431b15a/crates/epaint_default_fonts/fonts/UFL.txt | Ubuntu Font Licence 1.0 (complete text in `NOTICE`) |
| `epaint_default_fonts/fonts/Hack-Regular.ttf` | Source Foundry Authors; Bitstream Inc. | https://github.com/storytold/egui/blob/6d518fc799681571963842f95b55a6b68431b15a/crates/epaint_default_fonts/fonts/Hack-Regular.txt; original https://github.com/source-foundry/Hack | MIT AND Bitstream-Vera (complete texts in `NOTICE`) |

## Asset files

| Asset | Author | Source | Licence |
|---|---|---|---|
| `assets/fonts/Inter-Regular.ttf` | The Inter Project Authors | https://github.com/rsms/inter | OFL-1.1 (`assets/fonts/OFL-Inter.txt`) |
| `assets/fonts/Inter-Medium.ttf` | The Inter Project Authors | https://github.com/rsms/inter | OFL-1.1 (`assets/fonts/OFL-Inter.txt`) |
| `assets/fonts/Inter-SemiBold.ttf` | The Inter Project Authors | https://github.com/rsms/inter | OFL-1.1 (`assets/fonts/OFL-Inter.txt`) |
| `assets/fonts/Inter-Bold.ttf` | The Inter Project Authors | https://github.com/rsms/inter | OFL-1.1 (`assets/fonts/OFL-Inter.txt`) |
| `assets/fonts/Inter-Italic.ttf` | The Inter Project Authors | https://github.com/rsms/inter | OFL-1.1 (`assets/fonts/OFL-Inter.txt`) |
| `assets/fonts/NotoSerif-Regular.ttf` | The Noto Project Authors | https://github.com/notofonts/latin-greek-cyrillic | OFL-1.1 (`assets/fonts/OFL-NotoSerif.txt`) |
| `assets/fonts/NotoSansSymbols2-Regular.ttf` | The Noto Project Authors | https://github.com/notofonts/symbols | OFL-1.1 (`assets/fonts/OFL-NotoSansSymbols2.txt`) |
| `assets/fonts/JetBrainsMono-Regular.ttf` | The JetBrains Mono Project Authors | https://github.com/JetBrains/JetBrainsMono | OFL-1.1 (`assets/fonts/OFL-JetBrainsMono.txt`) |
| `apps/effectcraft-web/web/favicon.svg` | EffectCraft contributors | Original work: web app icon, a copy of `assets/app-icon/effectcraft-small.svg` (the unicorn app icon) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `packaging/macos/dmg/background.svg` | @XusBadia | Original work: macOS DMG Finder window background, derived from the EffectCraft app icon (`assets/app-icon/effectcraft.svg`); rendered to a TIFF by `packaging/macos/package.sh` at package time | MIT OR Apache-2.0 (`LICENSE-MIT`, `LICENSE-APACHE`) |
| `assets/app-icon/effectcraft-1024.png` | EffectCraft contributors | Original work: effectCraft app icon, 1024 px (owner's ArtCraft unicorn drawing, vectorised) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `assets/app-icon/effectcraft-macos-512.png` | EffectCraft contributors | Original work: effectCraft runtime Dock icon (macOS) (owner's ArtCraft unicorn drawing, vectorised) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `assets/app-icon/effectcraft-small.svg` | EffectCraft contributors | Original work: effectCraft app icon, light vector (owner's ArtCraft unicorn drawing, vectorised) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `assets/app-icon/effectcraft.icns` | EffectCraft contributors | Original work: effectCraft macOS app icon (owner's ArtCraft unicorn drawing, vectorised) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `assets/app-icon/effectcraft-nightly.png` | EffectCraft contributors | Original work: Nightly derivative of the effectCraft app icon (256 px, deep background) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `assets/app-icon/effectcraft-nightly-1024.png` | EffectCraft contributors | Original work: Nightly derivative of the effectCraft app icon (padded macOS 1024 px, deep background) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `assets/app-icon/effectcraft-nightly-macos-512.png` | EffectCraft contributors | Original work: Nightly derivative of the effectCraft app icon (padded macOS 512 px, deep background) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `assets/app-icon/effectcraft-nightly.ico` | EffectCraft contributors | Original work: Nightly derivative of the effectCraft app icon (Windows 16-256 px, deep background) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `assets/app-icon/effectcraft-nightly.icns` | EffectCraft contributors | Original work: Nightly derivative of the effectCraft app icon (macOS bundle, deep background) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `assets/app-icon/effectcraft.ico` | EffectCraft contributors | Original work: effectCraft Windows app icon (owner's ArtCraft unicorn drawing, vectorised) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `assets/app-icon/effectcraft.svg` | EffectCraft contributors | Original work: effectCraft app icon, master vector (owner's ArtCraft unicorn drawing, vectorised) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `assets/app-icon/hicolor/128x128/apps/ai.storyteller.effectcraft.png` | EffectCraft contributors | Original work: effectCraft app icon, Linux hicolor 128x128 (owner's ArtCraft unicorn drawing, vectorised) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `assets/app-icon/hicolor/16x16/apps/ai.storyteller.effectcraft.png` | EffectCraft contributors | Original work: effectCraft app icon, Linux hicolor 16x16 (owner's ArtCraft unicorn drawing, vectorised) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `assets/app-icon/hicolor/24x24/apps/ai.storyteller.effectcraft.png` | EffectCraft contributors | Original work: effectCraft app icon, Linux hicolor 24x24 (owner's ArtCraft unicorn drawing, vectorised) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `assets/app-icon/hicolor/256x256/apps/ai.storyteller.effectcraft.png` | EffectCraft contributors | Original work: effectCraft app icon, Linux hicolor 256x256 (owner's ArtCraft unicorn drawing, vectorised) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `assets/app-icon/hicolor/32x32/apps/ai.storyteller.effectcraft.png` | EffectCraft contributors | Original work: effectCraft app icon, Linux hicolor 32x32 (owner's ArtCraft unicorn drawing, vectorised) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `assets/app-icon/hicolor/48x48/apps/ai.storyteller.effectcraft.png` | EffectCraft contributors | Original work: effectCraft app icon, Linux hicolor 48x48 (owner's ArtCraft unicorn drawing, vectorised) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `assets/app-icon/hicolor/512x512/apps/ai.storyteller.effectcraft.png` | EffectCraft contributors | Original work: effectCraft app icon, Linux hicolor 512x512 (owner's ArtCraft unicorn drawing, vectorised) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `assets/app-icon/hicolor/64x64/apps/ai.storyteller.effectcraft.png` | EffectCraft contributors | Original work: effectCraft app icon, Linux hicolor 64x64 (owner's ArtCraft unicorn drawing, vectorised) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `assets/app-icon/hicolor/scalable/apps/ai.storyteller.effectcraft.svg` | EffectCraft contributors | Original work: effectCraft app icon, Linux hicolor scalable (owner's ArtCraft unicorn drawing, vectorised) | MIT OR Apache-2.0 (`assets/app-icon/LICENSE.txt`) |
| `crates/lottie/tests/fixtures/bouncing-ball.json` | EffectCraft contributors | Original work: hand-written Lottie test fixture (bouncing ball, eased position keys) | MIT OR Apache-2.0 |
| `crates/lottie/tests/fixtures/shapes-gradient.json` | EffectCraft contributors | Original work: hand-written Lottie test fixture (star, rectangle, gradient fill, dashed stroke, trim paths) | MIT OR Apache-2.0 |
| `crates/lottie/tests/fixtures/precomp-matte-text.json` | EffectCraft contributors | Original work: hand-written Lottie test fixture (precomp, track matte, parented text) | MIT OR Apache-2.0 |
| `crates/lottie/tests/fixtures/legacy-masks.json` | EffectCraft contributors | Original work: hand-written Lottie test fixture (legacy keyframes, masks) | MIT OR Apache-2.0 |
| `crates/svg/tests/fixtures/basic-shapes.svg` | EffectCraft contributors | Original work: hand-written SVG test fixture (basic shapes, groups, transforms) | MIT OR Apache-2.0 |
| `crates/svg/tests/fixtures/paths-gradients.svg` | EffectCraft contributors | Original work: hand-written SVG test fixture (path data, gradients, CSS, use) | MIT OR Apache-2.0 |
| `crates/model/tests/fixtures/quad.gltf` | EffectCraft contributors | Original work: glTF 2.0 test fixture (textured quad, node hierarchy, translation animation; data URIs) | MIT OR Apache-2.0 |
| `crates/model/tests/fixtures/quad.glb` | EffectCraft contributors | Original work: binary glTF test fixture (the same quad with its texture in the BIN chunk) | MIT OR Apache-2.0 |
| `crates/model/tests/fixtures/cube.obj` | EffectCraft contributors | Original work: Wavefront OBJ test fixture (unit cube, two materials) | MIT OR Apache-2.0 |
| `crates/model/tests/fixtures/cube.mtl` | EffectCraft contributors | Original work: MTL test fixture (materials of cube.obj) | MIT OR Apache-2.0 |

Three small After Effects test projects of `crates/aep` are in this repository: `crates/aep/tests/fixtures/synthetic.aep` (original work, made with After Effects 2026 from own data, working space None, the embedded colour profile removed; MIT OR Apache-2.0, with its `.attribution` sidecar), `crates/aep/tests/fixtures/ai-mask-3099.aep` (original work, made with After Effects 2026 from four hand-written one-page PDFs named `.ai`, footage paths and host name neutralised, the embedded colour profiles replaced by stubs made with `crates/aep/examples/stubicc.rs`; MIT OR Apache-2.0, with its `.attribution` sidecar) and `crates/aep/tests/fixtures/text-synthetic.aep` (original work, made with After Effects 2026 by script from own data, working space None, no colour profile embedded, nothing changed after the save; MIT OR Apache-2.0, with its `.attribution` sidecar). The other After Effects test projects of `crates/aep` are not in this repository. They are original work of an EffectCraft contributor, generated with After Effects 2026 as own test data (MIT OR Apache-2.0, each file with its `.attribution` sidecar); they are in [storytold/effectcraft-corpus](https://github.com/storytold/effectcraft-corpus) with their sidecars, fetched by `cargo xtask aep-corpus` (commit-pinned, SHA-256-verified), and the tests read them only from the folder named by `EFFECTCRAFT_AEP_FIXTURES` (opt-in). Their embedded colour profiles are replaced by stubs made with `crates/aep/examples/stubicc.rs` (a header and a description, no colour data), so no vendor profile data is in them.

## Screenshots

Screenshots of EffectCraft itself, rendered headlessly, showing only procedurally generated demo content.

| Asset | Author | Source | Licence |
|---|---|---|---|
| `docs/images/effectcraft-hero.png` | EffectCraft contributors | Original work: screenshot of EffectCraft (EffectCraft main window) | MIT OR Apache-2.0 |
| `docs/images/effectcraft-3d.png` | EffectCraft contributors | Original work: screenshot of EffectCraft (EffectCraft Classic 3D) | MIT OR Apache-2.0 |
| `docs/images/effectcraft-graph-editor.png` | EffectCraft contributors | Original work: screenshot of EffectCraft (EffectCraft Graph Editor) | MIT OR Apache-2.0 |
| `docs/images/effectcraft-effects.png` | EffectCraft contributors | Original work: screenshot of EffectCraft (EffectCraft effects) | MIT OR Apache-2.0 |
| `docs/images/effectcraft-render-queue.png` | EffectCraft contributors | Original work: screenshot of EffectCraft (EffectCraft Render Queue panel with the demo compositions queued for H.264 and ProRes export) | MIT OR Apache-2.0 |

## Code-drawn assets (original work, MIT OR Apache-2.0)

- UI icons drawn in code: `crates/ui-egui/src/icons.rs`, including the original filled favorite star (2026-10-11, EffectCraft contributors).
- Procedural demo content (solids, shapes, gradients, text animations): `crates/engine/src/demo.rs`.
- Built-in project templates (Lower Third, Title Card, Logo Reveal, Kinetic Type, Social Square, Vertical Story,
  Slideshow, 3D Text Orbit) built from engine commands, and their thumbnails rendered by our own renderer:
  `crates/engine/src/templates.rs`.
- Text animator presets (Typewriter, Typewriter with Blinking Cursor, Fade Up Characters, Bounce In Words, Tracking In, Scramble, Blur In, Jitter,
  Drop In Lines): `crates/engine/presets/text_animators.json` (sidecar `.attribution`).
- Transition animation presets (23: wipes, clock and fan reveals, blinds, dissolves, card flips, CC wipes, fades):
  `crates/engine/presets/transitions.json` (sidecar `.attribution`).
- Backgrounds animation presets (23: drifting gradients, fog, cloud and smoke, plasma and magma, cells and crystals, scrolling grids
  and checks, pulse rings, bokeh, light sweep): `crates/engine/presets/backgrounds.json` (sidecar `.attribution`).
- Behaviors animation presets (22: wiggle, shake, float, orbit, bounce, drift, pendulum, spin, pulse, heartbeat, blink, strobe, flicker):
  `crates/engine/presets/behaviors.json` (sidecar `.attribution`).
- Sample scripts (File ▸ Scripts) and ScriptUI panel: `crates/engine/scripts/Rename Layers.jsx`,
  `crates/engine/scripts/Sort Layers by In Point.jsx`, `crates/engine/scripts/Create Null at Selected Layers.jsx`,
  `crates/engine/scripts/Render Queue Batch.jsx`, `crates/engine/scripts/ScriptUI Panels/Layer Tools.jsx`
  (sidecars `.attribution`).
- Bundled extension (ScriptUI panel) with its twelve built-in ease presets:
  `extensions/scriptui-panels/Ease Presets.jsx` (sidecar `.attribution`).
- Example effect plug-in: `examples/plugins/posterize-bands` (WebAssembly ABI 1).

## Trained models (optional downloads, not bundled)

The repository and the installers contain no model weights. These models are downloaded only when
a user asks (Settings ▸ Roto Brush, Settings ▸ Face Tracking, or the `roto.model.*` /
`face.model.*` commands), unmodified from their authors' official location, checked against a
pinned SHA-256 and stored in the user's `models` folder with a `<file>.NOTICE.txt` naming their
authors, licence and source. EffectCraft runs them with its own Rust implementation and is not
affiliated with or endorsed by their authors.

| Model | Authors | Source | Licence |
|---|---|---|---|
| MobileSAM (`mobile_sam.pt`) | Chaoning Zhang et al., building on Meta AI's Segment Anything and Microsoft's TinyViT | https://github.com/ChaoningZhang/MobileSAM | Apache-2.0 |
| MediaPipe Face Landmarker (`face_landmarker.task`: BlazeFace short-range detector, Face Mesh V2, blendshapes) | Google LLC | https://developers.google.com/edge/mediapipe/solutions/vision/face_landmarker (model cards: https://storage.googleapis.com/mediapipe-assets/MediaPipe%20BlazeFace%20Model%20Card%20(Short%20Range).pdf, https://storage.googleapis.com/mediapipe-assets/Model%20Card%20MediaPipe%20Face%20Mesh%20V2.pdf) | Apache-2.0 |

## Formats and parameters from other open-source projects

Written in Rust for EffectCraft; no code is copied. They follow published specifications and
configuration from these Apache-2.0 projects:

- `crates/segment/src/tflite.rs` reads TensorFlow Lite files using the field layout of TensorFlow
  Lite's `schema.fbs` (The TensorFlow Authors, https://github.com/tensorflow/tensorflow,
  Apache-2.0).
- `crates/segment/src/mediapipe.rs` follows MediaPipe's published face landmarker graph: the SSD
  anchor layout, detection decoding, crop sizes and the face-mesh point indices it uses (Google
  LLC, https://github.com/google-ai-edge/mediapipe, Apache-2.0).
- `crates/segment/src/mobilesam.rs` follows the MobileSAM, TinyViT and Segment Anything
  architectures and their Apache-2.0 reference code.

## Frozen matte regression fixture

| Asset | Author | Source | Licence |
|---|---|---|---|
| `crates/engine/src/tests/fixtures/analysed-0.24.ecproj` | arnav-hiwarkar | Original work, synthetic project keyed by EffectCraft 0.24.1 | MIT OR Apache-2.0 |
| `crates/engine/src/tests/fixtures/object-matte-0.22.ecproj` | lisn0 | Original work, synthetic project saved by EffectCraft 0.22.0 | MIT OR Apache-2.0 |
| `crates/engine/src/tests/fixtures/tracked-0.22.ecproj` | arnav-hiwarkar | Original work, synthetic project saved by EffectCraft 0.22.0 | MIT OR Apache-2.0 |

## First-party brand marks

The ArtCraft name, wordmark and logos are trademarks of the ArtCraft Team. They are not open source and are not
covered by the project licence; they may be used only unmodified and only as part of this repository and EffectCraft,
under [`docs/brand/LICENSE-brand.txt`](docs/brand/LICENSE-brand.txt). Forks and modified versions must remove them
(AGENTS.md §1.8).

| File | Author | Source | Licence |
|---|---|---|---|
| `docs/brand/artcraft-logo-white.png` | ArtCraft Team | Original work: first-party ArtCraft brand mark (ArtCraft wordmark, light ink for dark backgrounds) | ArtCraft brand terms, not open source (`docs/brand/LICENSE-brand.txt`) |
| `docs/brand/artcraft-logo-white.svg` | ArtCraft Team | Original work: first-party ArtCraft brand mark (ArtCraft wordmark, light ink for dark backgrounds) | ArtCraft brand terms, not open source (`docs/brand/LICENSE-brand.txt`) |
| `docs/brand/artcraft-logo.png` | ArtCraft Team | Original work: first-party ArtCraft brand mark (ArtCraft wordmark (symbol + "ARTCRAFT"), dark ink for light backgrounds) | ArtCraft brand terms, not open source (`docs/brand/LICENSE-brand.txt`) |
| `docs/brand/artcraft-logo.svg` | ArtCraft Team | Original work: first-party ArtCraft brand mark (ArtCraft wordmark (symbol + "ARTCRAFT"), dark ink for light backgrounds) | ArtCraft brand terms, not open source (`docs/brand/LICENSE-brand.txt`) |
| `docs/brand/artcraft-mark-black.png` | ArtCraft Team | Original work: first-party ArtCraft brand mark (ArtCraft symbol ("A" mark), black) | ArtCraft brand terms, not open source (`docs/brand/LICENSE-brand.txt`) |
| `docs/brand/artcraft-mark-black.svg` | ArtCraft Team | Original work: first-party ArtCraft brand mark (ArtCraft symbol ("A" mark), black) | ArtCraft brand terms, not open source (`docs/brand/LICENSE-brand.txt`) |
| `docs/brand/artcraft-mark.png` | ArtCraft Team | Original work: first-party ArtCraft brand mark (ArtCraft symbol ("A" mark), blue) | ArtCraft brand terms, not open source (`docs/brand/LICENSE-brand.txt`) |
| `docs/brand/artcraft-mark.svg` | ArtCraft Team | Original work: first-party ArtCraft brand mark (ArtCraft symbol ("A" mark), blue) | ArtCraft brand terms, not open source (`docs/brand/LICENSE-brand.txt`) |

- Appearance theme previews, drawn procedurally from original shapes: `crates/ui-egui/src/panels/settings.rs` (original work, MIT OR Apache-2.0).

## Synthetic test audio

| Asset | Author | Source | Licence |
|---|---|---|---|
| `crates/media/tests/fixtures/pce61-ffmpeg.aac-fixture` | Dylan M. Taylor | Original sine waves; reproducible recipe in `crates/media/tests/fixtures/README.md` | MIT OR Apache-2.0 |
| `crates/media/tests/fixtures/monochrome-av1.mkv` | Terra854 | Original grayscale ramps from `crates/media/tests/fixtures/generate-monochrome-av1.sh` | MIT OR Apache-2.0 |

## Native footage recovery

The native recovery reader uses [libc](https://github.com/rust-lang/libc) on Unix.
On Windows it checks file identity with [winapi-util](https://github.com/BurntSushi/winapi-util) (MIT).
Confined automation opens files through [cap-std and cap-primitives](https://github.com/bytecodealliance/cap-std).
Their dependencies include [ambient-authority](https://github.com/sunfishcode/ambient-authority),
[fs-set-times](https://github.com/bytecodealliance/fs-set-times), [io-extras](https://github.com/sunfishcode/io-extras),
[io-lifetimes](https://github.com/sunfishcode/io-lifetimes), [ipnet](https://github.com/krisprice/ipnet),
[maybe-owned](https://github.com/rustonaut/maybe-owned) and [rustix-linux-procfs](https://github.com/sunfishcode/rustix-linux-procfs).
These crates are used under Apache-2.0. On Windows, [winx](https://github.com/sunfishcode/winx) uses
Apache-2.0 WITH LLVM-exception. See [NOTICE](NOTICE) and [LICENSE-APACHE](LICENSE-APACHE).

## Audio output

Every desktop build uses [Storytold’s CPAL 0.18.2 fork](https://github.com/storytold/cpal/tree/46a1628163deed5c3304e042897cf061df6e6ab1) (Apache-2.0) for audio output. Only the FreeBSD build also uses the [pulseaudio 0.3.2 client](https://crates.io/crates/pulseaudio/0.3.2) (MIT), which the fork's FreeBSD backend needs. The licences of both are in `NOTICE`.

## JPEG encoding

FilmCraft's still reader, which EffectCraft builds in, uses craft-libs' `craft-image-codecs`, which builds in [jpeg-encoder 0.7.1](https://crates.io/crates/jpeg-encoder/0.7.1) ((MIT OR Apache-2.0) AND IJG), unmodified. Its IJG-derived parts are based in part on the work of the Independent JPEG Group; the licence texts are in `NOTICE`.
