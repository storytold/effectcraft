# Settings, keyboard shortcuts, auto-save and crash recovery

## Settings (Preferences)

EffectCraft ▸ Settings (macOS) or Edit ▸ Preferences (Windows/Linux), `Cmd+Alt+;`. The dialog has
After Effects 2026's pages (General, Startup & Repair, Project, Composition, Previews, Appearance,
Grids & Guides, Labels, Type, Import, Export, Audio, Disk, Memory & CPU, Video, 3D, Scripting &
Expressions) with OK, Cancel, Previous and Next. Older page names still open the right page
(`prefs.open {"page": "Auto-Save"}` opens Project, `Media & Disk Cache` opens Disk, `Memory &
Performance` opens Memory & CPU).

The model is `effectcraft_engine::prefs::Prefs`: serde, versioned (`version`), addressed by dotted
keys (`general.undoLevels`, `autoSave.intervalMinutes`, `labels.3.name`). It is stored as
`prefs.json` through the session's `ConfigStore` (the desktop app uses the platform config
directory: `~/Library/Application Support/EffectCraft` on macOS, `%APPDATA%\EffectCraft` on
Windows, `$XDG_CONFIG_HOME/effectcraft` on Linux, or `EffectCraftData` beside the executable when a
`portable.txt` sits there, as in the Windows portable zip; the web app keeps it in browser storage: the
Origin Private File System, or IndexedDB where OPFS can't write, see [web.md](web.md)). Loading migrates older layouts, keeps unknown keys (from newer versions) and
falls back to defaults for values that don't parse.

Commands (CLI, MCP, control channel):

| Command | Parameters |
|---|---|
| `prefs.get` | `{key?}` (omit for everything) |
| `prefs.set` | `{key, value}` or `{values: {key: value}}` |
| `prefs.reset` | `{page?}` (omit for everything) |
| `prefs.open` | `{page?}` opens the Settings dialog |
| `prefs.pages` | the page schema: every row, its key, type, range and whether it is wired |

### Settings that change behaviour

- `general.language`: interface language (`system` / `en` / `ja` / `zh-hans` / `zh-hant` / `uk` / `es` / `pt-br` / `ka` / `sv`), Settings ▸ General ▸ Language; menu labels change immediately. `system` (Match System, the default) follows the operating system's interface language where EffectCraft has a translation and is English otherwise: a Simplified Chinese locale (`zh`, `zh-CN`, `zh_CN.UTF-8`, `zh-Hans-CN`, `zh-SG`) selects `zh-hans`, a Traditional one (`zh-TW`, `zh-HK`, `zh-Hant`, `zh_MO`) selects `zh-hant`, a Ukrainian one (`uk`, `uk-UA`, `uk_UA.UTF-8`) selects `uk`, a Spanish one (`es`, `es-ES`, `es_MX.UTF-8`) selects `es`, a Portuguese one (`pt`, `pt-BR`, `pt_PT.UTF-8`) selects `pt-br`, a Georgian one (`ka`, `ka-GE`, `ka_GE.UTF-8`) selects `ka`, a Swedish one (`sv`, `sv-SE`, `sv_SE.UTF-8`) selects `sv`; the browser build follows `?lang=` in the address, then the browser's languages (`navigator.languages`). Choose **Español** or **Português (Brasil)** for Spanish or Brazilian Portuguese menus (panels stay in English for now); choose **Українська** for Ukrainian menus and cataloged panel, dialog, button and tooltip text; Ukrainian uses the bundled UI fonts. Choose **Svenska** for Swedish menus, panels and effect names. Native Japanese, Simplified and Traditional Chinese UI uses installed system fonts; the web host must supply a Japanese font. The same setting picks the CJK fallback for the interface *and* the Han preference of the text engine, so the composition's own text is drawn with the same language's glyph forms (the text engine's preference is process-global); swapping the language reinstalls the fonts, so it applies without a restart. Two catalogs back the text: the menus are keyed by `(command, English label)` (`crates/ui-egui/src/i18n.rs`), and the rest of the interface - panels, dialogs, buttons, tooltips - is keyed by its English source string (`crates/ui-egui/src/i18n/ui.rs`, with rows for Japanese, Simplified and Traditional Chinese and Ukrainian), where a panel writes `tr("Rename")`, or `tr_args("Proxy Use: {}", &[&quality])` when the row carries a value. A row that is missing falls back to English, so a new string shows up untranslated rather than empty; the `missing_translations_report` test lists what each language lacks, and the tests in `ui.rs` fail on an unused row.
- `general.undoLevels`: Levels of Undo
- `general.pathPointSize`: Path Point and Handle Size
- `general.recentItems`: Recent Projects Shown
- `general.showToolTips`: Show Tool Tips
- `general.viewerWheelScrubbing`: Scrub Composition Frames with Mouse Wheel (off by default). On: an unmodified mouse wheel over the Composition viewer steps frames, and the smoothed tail of that notch does not zoom or pan. Ctrl/Cmd+wheel and a trackpad still zoom and pan.
- `general.createLayersAtCompStart`: Create Layers at Composition Start Time
- `general.fitNewLayersToWorkArea`: Fit New Layers to Work Area (off by default). On: new text, solid, shape, null and adjustment layers start at the work area start and end at its end, ahead of Create Layers at Composition Start Time. Footage and compositions keep their own length.
- `general.defaultSpatialLinear`: Default Spatial Interpolation to Linear
- `startup.showHomeOnLaunch`: Show Home Screen When Launching
- `startup.offerCrashRecovery`: Offer to Open the Latest Auto-Save After a Crash
- `startup.windowGraphics`: Window Graphics (`auto` / `gl`), what the desktop window draws with from the next launch. `auto` lets the platform pick (DirectX 12, Vulkan or Metal); `gl` uses OpenGL, with CPU compositing, for graphics drivers that crash with the others. A launch leaves a `launch-pending` marker in the settings folder until its window has been drawing for a few seconds (or the app quits normally before that); a launch that stops earlier (a graphics driver crashing as the window opens or as its surface is re-created) leaves the marker behind, and the next launch switches to `gl` and says so (not on macOS, which has no OpenGL backend). `WGPU_BACKEND` overrides both.
- `project.useTemplate`: New Project Loads Template
- `project.templatePath`: Template Project
- `project.compactProjectFiles`: Save Compact Project Files (default off). Off: File ▸ Save writes `.ecproj` files as indented JSON, one value per line, easy to read and diff in version control. On: compact JSON on one line, smaller and faster to save and open. Either opens the same; auto-saves, XML copies and template packages are not affected.
- `autoSave.enabled`: Automatically Save Projects
- `autoSave.intervalMinutes`: Save Every
- `autoSave.maxVersions`: Maximum Project Versions
- `autoSave.location`: Auto-Save Location
- `autoSave.folder`: Custom Location
- `autoSave.saveOnRenderStart`: Save When Starting Render Queue
- `composition.showRenderingProgress`: Show Rendering Progress in Info Panel and Flowchart
- `previews.adaptiveResolutionLimit`: Adaptive Resolution Limit (the lowest resolution Fast Previews ▸
  Adaptive Resolution drops to while you drag, and the lowest a playing preview steps down to)
- `previews.adaptivePlayback`: Lower Resolution When Playback Can't Keep Up. Off by default (without it a first play renders
  at the viewer's resolution at the rate frames arrive, and a looping preview plays its later loops
  from the cache in real time, as in After Effects; with it the play stays lowered). A
  preview at Resolution Auto that plays under 80 % of its frame rate (frames render slower than
  that, so it plays them at the rate they arrive rather than freezing between them) steps
  down a resolution (half the scale after two seconds, a quarter two seconds later if still slow,
  no lower than the Adaptive Resolution Limit) for the rest of that play; stopping goes back to the viewer's resolution, and Cache
  Frames When Idle fills it in. An explicit Resolution (the comp's or the Preview panel's) is
  kept as set
- `previews.cacheFramesWhenIdle`: Cache Frames When Idle (Composition ▸ Preview): after a second
  without input or edits, the viewer renders the work area into the RAM preview in the
  background, from the current time on, until it is cached or the budget is full. On by default,
  as in After Effects, so the first playback of a comp left alone for a second is already cached
- `previews.onlyCacheActiveComp`: Only Cache Active Composition (on by default): background
  caching and playback prefetch focus on the active composition, and passive viewers wait while
  it plays. Switching tabs keeps the frames already cached, drops the previous tab's queued
  non-urgent frames (background and look-ahead prefetch), and calls off its running non-urgent
  local renders, so an inactive tab no longer slows the active preview. Off: switching tabs lets
  already-queued frames finish rendering, keeps queued idle frames ahead of the playhead, and
  lets passive viewers keep updating during playback
- `previews.fastPreviews`: Fast Previews (Draft 3D, Faster Effects)
- `previews.freezePropertyValuesDuringPlayback`: Freeze Property Values During Playback. Off
  by default. Holds the Timeline, Properties, Effect Controls and Essential Graphics readouts during preview;
  active controls remain live, and stopping or editing the project refreshes them. The viewer,
  expressions used for rendering and engine commands keep their normal time. Project panel
  composition thumbnails automatically hold their last image during video preview and catch up
  after stopping, independently of this preference.
- `appearance.appearanceMode`: Appearance Mode (`auto` / `dark` / `light`). `auto` (Sync with System) follows the operating system's light or dark appearance while the app runs: on Linux the desktop app reads the XDG desktop portal (`org.freedesktop.appearance` `color-scheme`) once and then listens for its `SettingChanged` signal on a worker thread, repainting only when the value changes (nothing polls); `gsettings` runs at most once at start-up, by absolute path, when the portal gives no answer. Elsewhere it uses what the window system reports. With no answer it shows the dark theme. New installs stay `dark`; Sync with System is opt-in. The Tools bar's appearance button (a monitor, sun or moon) cycles Sync with System, Light and Dark (`view.theme.toggle`, Next Appearance Mode).
- `appearance.darkTheme`: Dark Theme (`dark` / `darker`), shown in dark appearance
- `appearance.lightTheme`: Light Theme (`light`), shown in light appearance. Settings ▸ Appearance shows the mode above a light and a dark theme card, each with a preview of the EffectCraft window in that theme.
- `appearance.favoriteThemes`: a list of unique theme ids (`dark`, `darker`, `light`), empty by default. Hover a theme row to star it; saved favorites keep an accent-colored star. Right-click the appearance button for Appearance Settings and favorites grouped light first, then dark. Selecting a favorite fixes its appearance family and preserves the opposite family choice; left-click still cycles modes. Settings OK saves favorites and Cancel restores them. Unknown or duplicate ids are rejected by `prefs.set` and removed when loading old settings.
- `appearance.theme`: the single theme from before appearance modes, kept for older settings files and automation. A saved file with only `theme` loads as a fixed Dark or Light mode showing it; setting it (`prefs.set`, `ui.set {"theme": …}`, `view.theme.dark|darker|light`) selects that theme and fixes the mode to its family. While the mode is Dark or Light it mirrors the theme in use.
- `appearance.brightness`: Brightness
- `appearance.uiScale`: UI Scale, the size of the whole interface (any whole percentage from
  75 to 200, on top of the display's own scaling), dragged or typed; it applies as soon as it is
  dragged or entered
- `appearance.quickApplyAtPointer`: Open Quick Apply Near the Pointer. Off by default. When enabled,
  Edit ▸ Quick Apply opens a compact search bar just above the pointer. Type to see matches, use Up
  and Down to select, and press Enter to apply the selected result or Escape to close the bar.
- `appearance.useLabelColorForHandles`: Use Label Color for Layer Handles and Paths
- `grids.gridColor`: Color
- `grids.gridSpacing`: Gridline Every
- `grids.gridSubdivisions`: Subdivisions
- `grids.guideColor`: Color
- `grids.actionSafe`: Action-safe
- `grids.titleSafe`: Title-safe
- `import.stillFootage`: Still Footage
- `import.stillSeconds`: Still Duration
- `import.sequenceFps`: Sequence Footage
- `audio.outputDevice`: Default Output (device list from the desktop host)
- `audio.outputLeft`: Left (Audio Output Mapping)
- `audio.outputRight`: Right (Audio Output Mapping)
- `memory.renderThreads`: Render Threads (0 = All): the most threads that render the frames of a
  Render Queue job (also in the Render Queue panel). `0`, or a number at or above the threads the
  machine has, means no limit. The limit is a maximum: H.264, ProRes and uncompressed movies, and
  HEVC and AV1 MP4 movies with a target bitrate, already render most batches on half the threads
  (rounded up) while the other half encodes, so a higher limit changes little there. WebM movies,
  and some constant-quality HEVC and AV1 movies, render on every thread, so there any limit below
  All takes effect. A change while rendering applies from the next batch of frames (at most 16
  frames). The limit does not change how a compositor draws a frame,
  but a GPU project that measures which compositor is faster measures under the limit. It limits
  threads, not an exact share of the processor. What runs as part of rendering a frame is limited
  with it: encoding image sequences, reducing animated GIF frames to their palette, and converting
  frames to a video encoder's input. Video encoding, reading footage and the GPU use their own
  threads and are not limited, nor are one-off exports, previews and renders in a browser worker.
  If the system cannot start the threads of a limited pool, that batch renders without the limit
  and the log says so.
- `memory.gpuFramesInFlight`: GPU Frames Rendered at Once (`auto`, `1`, `2`, `3`): how many
  frames the Render Queue renders on the GPU at once. Auto measures the GPU memory after the
  job's first GPU frame and fits up to 3 frames into the GPU memory cap (by default a
  conservative 3 GiB on a discrete card, less when its memory is known, 2 GiB on an integrated
  one; `EFFECTCRAFT_GPU_MEMCAP_MB` sets it), keeping room for the upload cache to fill (the
  textures of uploaded layers: 1.5 GiB, or three eighths of the card's memory where it is
  known: on Linux with amdgpu, on Windows, and on NVIDIA cards through `nvidia-smi`; the
  default cap grows with it, never above
  three quarters of the card, and a cap above 0 set with `EFFECTCRAFT_GPU_MEMCAP_MB` can only
  lower the default budget: to at most the larger of half that cap and 1.5 GiB, so a smaller
  default, like the 768 MiB of a 2 GiB card, stays; `EFFECTCRAFT_GPU_UPLOAD_MB` sets the budget
  in whole MiB, 0 = default, and a budget set there is kept). It
  renders one frame at a time where the memory can't be measured (Metal, WebGPU, GL, or the
  cap turned off) and once frames have had to wait for memory. The render log names the count.
  `EFFECTCRAFT_GPU_INFLIGHT` overrides it. CPU renders have no such setting. A job on GPU
  Acceleration that renders on the CPU (it measured the CPU faster, or the GPU stopped) fits
  its CPU frames in flight into half the memory the system has free, at the size a GPU frame
  measured, from 1 to one per thread; the app log names the count. Other CPU renders (Software
  Rendering projects) keep one frame per thread in flight, so their memory grows with the core
  count. Set `EFFECTCRAFT_CPU_INFLIGHT` to a whole number of frames (at least 1) to cap the
  frames in flight of every Render Queue render and export, `effectcraft-cli render` included
  ([#1615](https://github.com/storytold/effectcraft/issues/1615)); previews don't read it. The
  CPU cap, set or fitted, also limits how many frames constant-quality exports encode in parallel.
  One exception: while a job on GPU Acceleration times both compositors on its first frames, it
  renders them under the cap but keeps them all (up to 12) until it has chosen. That timing
  picks the compositor that a job of 12 frames or more renders every frame on (the render log
  names it and why). `EFFECTCRAFT_RQ_RENDERER` set to `gpu` or `cpu` skips it and renders on
  that compositor; `auto` (the default) measures. A queue item's later output modules reuse its
  first one's choice, and Software Rendering projects always render on the CPU.
  ProRes and uncompressed QuickTime movies also encode up to 4 frames at once (fewer for large
  frames). Under a cap on CPU frames in flight, set or fitted, they do so only if the cap holds
  a whole render batch (one frame per thread, at least 2 and at most 16) plus one frame for each
  encoder; under a smaller cap they encode one frame at a time. Either way the encoding runs
  beside the next batch's render.
  When a job ends, the log target `effectcraft_export` gets one timing line, and the render log
  gets it as a `Timing:` line when its Log setting writes a log for that outcome (under the
  default Errors Only, failed jobs only; a failed job's line says how long it ran and what ran
  before it stopped): the wall time, the busy time of rendering, the encoder and writing the file
  (the stages overlap, so they are not a sum), the compositor chosen at the start and why (with
  the attached GPU adapter), how many frames fell back to the CPU when the GPU became unavailable
  later, the encoder and its settings, and frames per second ([#3713](https://github.com/storytold/effectcraft/issues/3713)).
  `effectcraft-cli render --json` returns it as `timing` and `timingSummary`.
- `threeD.defaultRenderer`: Default 3D Renderer
- `labels.N.name` / `labels.N.color`: the 16 label names and colours, used by the Label menu,
  the timeline, project panel, render queue and viewer handles
- `general.switchesAffectNestedComps`: a precomp layer's Quality (Draft / Wireframe) switch limits
  the layers of the nested comp, and a nested comp follows the Enable Motion Blur switch of the
  comp it is rendered in instead of its own (viewer, Render Queue, `render`)
- `general.preserveConstantVertexCount`: adding or deleting mask / shape path vertices at one
  keyframe does the same on every other keyframe (added vertices split the matching segment)
- `general.syncTimeRelatedItems`: moving the current time moves it in the comps nested in this
  one and in the comps that nest it (through the precomp layers' timing)
- `general.expressionPickWhipCompact`: off, the pick whip writes match names
  (`thisComp.layer("A")("transform")("opacity")`)
- `general.createSplitLayersAbove`: where Edit ▸ Split Layer puts the new layer (on by default,
  as in After Effects)
- `startup.showHomeOnOpenProject`: the Home screen comes up after File ▸ Open / Open Recent
- `composition.motionPath`, `composition.motionPathSeconds`, `composition.motionPathKeyframes`:
  how much of a position motion path the viewer draws (all, none, N seconds or N keyframes
  around the current time)
- `composition.moveEntireMotionPath` (off): dragging a layer with the Selection tool moves
  all its Position keys together. Dragging a visible path key still edits that key.
- `previews.showInternalWireframes`: outlines of the layers inside a selected collapsed precomp
- `previews.zoomQuality`: Faster = nearest-neighbour viewer scaling, More Accurate = averaged
  (bilinear, mipmapped) when the frame is shown below 100 %; magnified frames show their pixels as
  blocks in both modes, and the frame sits on the physical pixel grid, so 100 % is exact
- `previews.displayProfile`: the monitor's colour space for View ▸ Use Display Color Management
- `appearance.useLabelColorForTabs`: Composition / Timeline tabs show the comp's label colour,
  Effect Controls / Properties the layer's
- `appearance.cycleMaskColors`: new masks cycle through the mask colours (off: all the first)
- `appearance.inWindowMenuBarMac`: on macOS, draw the menu bar inside the window instead of the
  native menu bar
- `grids.gridStyle`, `grids.guideStyle`: lines, dashed lines or dots (grid, proportional grid,
  guides); `grids.proportionalHorizontal` / `grids.proportionalVertical`: View ▸ Show
  Proportional Grid divisions
- `type.textEngine`: South Asian and Middle Eastern shows the paragraph direction and the
  World-Ready composers in the Paragraph panel
- `type.fontPreview`: a "Sample" preview in each font of the Character panel's font menu
- `type.recentFonts`: how many recently used fonts head the font menu
- `type.fontNamesInEnglish`: off, fonts with a native-language family name show it
- `import.reportMissingFrames`: gaps in an image sequence's numbering are reported on import
  (they show as colour-bar placeholders, as in After Effects; see [footage.md](footage.md))
- `import.autoReloadFootage`: Automatically Reload Footage, `off`, `nonSequence` (the default, as
  in After Effects) or `all` (image sequences too). Every two seconds while its window is in
  front (every ten seconds while another app has the front), and as soon as the window comes back
  to the front, the desktop app compares each footage file's size and modification time with what
  they were, on a worker thread that only wakes the interface when something changed, and reloads
  what another app saved: a
  Photoshop file edited in PhotoCraft or Photoshop shows its new pixels without File ▸ Reload
  Footage. It is not an undo step and doesn't modify the project; a layer item stays on its layer
  (found again by name), and a file that can't be read yet (still being written) is tried again once it changes again.
  `footage.reloadChanged` runs the same check once (CLI, agents)
- `import.unlabeledAlpha`: alpha of TGA / TIFF / movie footage (Ask opens Interpret Footage;
  Guess takes premultiplied for movies, straight for stills)
- `import.dragImportAs`: layered files dropped on the window import as footage or a comp
- `import.systemFileDialog`: File ▸ Import ▸ File… and Multiple Files… open the system's file
  dialog, and numbered stills ask about the sequence options after the pick; off (the default),
  they open EffectCraft's import file browser with the options below the file list (desktop)
- `import.collapseSequences`: the import file browser's Collapse Sequences option, each run of
  numbered stills listed as one entry with its frame range (off at first, remembered from the browser)
- `export.defaultOutputFolder`: where relative Render Queue outputs go
- `export.segmentSequences`, `export.segmentSequenceFiles`: sequences split into numbered
  folders of N files; `export.segmentMovies`, `export.segmentMovieMb`: movies split into
  numbered files of about N MB (cut at the frame count the output's data rate gives)
- `export.appendBitsToName`: `Comp 1.png` → `Comp 1_8bpc.png`. The suffix follows the output module’s colour
  depth or, for audio-only files, its sample width. The render depth can differ.
  `renderQueue.formats` lists `bitDepths` across codecs and `webmBitDepths` for VP9 and AV1. Queue items
  report `renderBits` and `outputBits`, with a separate `outputBits` for each extra output.
  The reported `outputPath` and `logPath` include the suffix before any segment numbering.
  Turning the preference off restores the original name because the saved template stays unchanged.
  ProRes 422 uses 10-bit colour. The 4444 profiles use 12-bit colour, including when
  RGB + Alpha selects 4444 automatically. An 8 bpc render still has only 8 bits of source precision.
  PNG and TIFF default to 8 bits. Set `stillBitDepth` to `16` in `renderQueue.add`,
  `renderQueue.setOutputModule` or `render.addOutputModule` for 16-bit integer samples.
  Use a 16 or 32 bpc render to retain fine gradients.
- `audio.previewSampleRate`: the rate previews are mixed at (and the device is opened at, when
  it supports it)
- `disk.diskCacheEnabled`, `disk.diskCacheMaxGb`, `disk.diskCacheFolder`: the persistent disk
  cache of processed layers and frames (in the browser: frames in the Origin Private File System,
  at most half the origin's quota; the folder setting does not apply there). On the desktop the
  cache never fills its disk: it leaves 5% of the disk free, at least 2 GB and at most 10 GB, and
  is smaller than `disk.diskCacheMaxGb` when free space requires it. The Disk page shows the limit
  in effect in MB under Maximum Disk Cache Size, with a note naming the space kept free when free
  disk space lowers it (with less than 64 MB of room nothing is written, and frames and layers
  are not compressed for it). The Disk page also
  shows **Browser Storage** in the web app: usage and quota, persistent storage, Clear buttons
  (`storage.info` / `storage.persist` / `storage.clear`, see [web.md](web.md))
- `disk.mediaCacheFolder`: audio waveform summaries kept between sessions (`Peaks/`)
- `disk.conformedMediaFolder`: decoded (conformed) footage audio, written once per file and
  sample rate and read back instead of decoding again
- `disk.localizeFootage` (off by default), `disk.localizeMaxGb` (20), `disk.localizeFolder`,
  `disk.networkFootageLocations`: OpenEXR footage on network shares is copied, one file at a
  time on a background thread, to a local folder (by default beside the disk cache's folder),
  and read from the copy once it is complete and the source still has the size and modification
  time it had when copied. Network footage is UNC paths (`\\server\share\…`) and the locations
  listed in `disk.networkFootageLocations` (`;`-separated path prefixes, such as a drive letter
  mapped to a share: `P:\`). The copies take at most `disk.localizeMaxGb` and leave the disk
  cache's reserve free on their disk; earlier sessions' copies are adopted. The Disk page shows
  the local copies, what is queued and being copied, and the network locations
- `memory.ramReservedGb`: RAM Reserved for Other Applications, the one memory setting (After
  Effects has a setting of this name too). EffectCraft's big caches (processed layers, also those
  of exports and Render Queue runs, decoded footage frames, decoded OpenEXR planes, RAM preview
  frames, and the disk cache's write queue) share one budget: 80 % of the installed RAM left
  after the reserve. The command-line tool and its MCP server read the installed RAM once at start
  (with the default reserve: they don't read the app's settings). The other 20 % is room for
  EffectCraft's own working memory (decoders, render buffers, undo, GPU staging, the interface).
  With the default 6 GB reserved that is 8.0 GB on a 16 GB machine, 46.4 GB on 64 GB and 97.6 GB
  on 128 GB. The budget is at least 192 MB for all caches together; while the installed RAM is
  unknown (a sandbox, or the desktop before its first reading) it is 5 GB, in the browser 3.5 GB
  (with the RAM preview at most 3 GB there). No cache has a share of its own: when they
  hold more than the budget together, the memory accountant frees the least valuable data first,
  whichever cache holds it, down to 90 % of the budget. An item's value is what it would cost to
  make again (its measured render or decode time; when not measured, a typical 4 ms per MB for a
  layer, 8 ms for a preview frame, 2 ms for footage frames and planes) per byte, divided by
  `ln(seconds unused + 1) + 1`: a slow decay (about a fifth after a minute unused, a seventh after
  ten), so a costly frame unused for minutes still outlives a cheap one; a copy of data another
  cache holds (a queued disk write) is worth nothing, and a cache that had to make again what it
  let go of shortly before is protected for a while. The frames a playing RAM preview shows next
  go last: they may keep the caches over the budget by a tenth of it (at most 1 GB) while other
  items can go instead. Besides the bytes the caches count, the process's measured memory is
  watched (its resident size, read with each balance and at most every 250 ms): above 95 % of the
  installed RAM left after the reserve the caches give way by what it is over even within their
  budget (memory nobody counts: GPU staging, effect buffers, the allocator's fragmentation), at
  most once per reading unless it grows; above all of it also the preview frames that would
  play next. A frame or plane set is written to the disk cache only when making it again costs
  more than reading it back (the measured read rate, 10 ms per MB until reads are measured); a
  RAM eviction keeps the disk copy, and the disk cache drops its oldest entries first. At most
  256 movie and audio files are kept open, the least recently used closed beyond that (image
  sequences, OpenEXR included, keep no file open between decodes). In the browser the layer cache also stays within 512 MB and the footage frames within
  256 MB (see [web.md](web.md)). The Memory & CPU page shows what EffectCraft may use, of the
  installed RAM. Settings saved before this (version 4 and earlier) had Layer Cache, Footage
  Frame Cache and Preview (RAM) Cache budgets (`memory.layerCacheMb`, `memory.mediaCacheMb`,
  `memory.previewCacheMb`); they are dropped when the settings are read
- `memory.reduceCacheWhenLow`: the budget halves while the system is low on memory (less than
  10 % of the RAM, or less than 1 GB, available; checked every 30 s by the desktop app, on a
  background thread). It stays halved until twice that much is available again, so freeing the
  caches doesn't end the episode at once, and the toast saying so shows once per episode
- `video.enableOutput`, `video.device`, `video.outputDuringPlayback`, `video.mirrorOnMonitor`,
  `video.disableWhenBackground`: Video Preview, a second window (or full screen on the display
  it is on) showing the composition frame, Mercury Transmit-style
- `video.windowPosition`: where the Video Preview window last was (`[x, y]`, its outer top-left
  in points; empty until it is first shown), saved when it moves so it reopens, and goes full
  screen, on the same monitor
- `threeD.showReferenceAxes`: world X/Y/Z axes in the viewer corner of comps with 3D layers
- `threeD.extendedViewer`: 3D layers reaching beyond the comp frame are outlined on the
  pasteboard
- `threeD.realtimeShadows`: draft (Fast Previews) renders keep 3D shadows
- `scripting.allowScriptsWriteFiles` (off): the scripting file / network gate, including `File.execute()`.
- `scripting.warnExecutingFiles` (on): `File.execute()` asks before opening a file.
- `scripting.editorFontSize` (13 pt), `scripting.syntaxHighlighting` (on), `scripting.lineNumbers` (on),
  `scripting.autoComplete` (on, Tab accepts), `scripting.bracketMatching` (on), and `scripting.wordWrap` (off)
  control the Timeline's expression editor.
- `scripting.errorBanner` (on) shows an error message with the property, layer and composition names along the bottom of the Composition panel. Click the message to reveal the expression in the Timeline.
  Click the banner to reveal it.
- `roto.model` (Settings ▸ Roto Brush): the segmentation model Roto Brush 2.0 / 3.0 use,
  `classical` (built in) or `mobilesam` (once installed). The page lists every registered model
  with its authors, licence, size, source and status, with Download, Install from File… and
  Remove (`roto.models` / `roto.model.*`); weights live in the `models` folder next to the
  settings, each with a `.NOTICE.txt` naming its authors and licence
- `face.model` (Settings ▸ Face Tracking): the model face tracking uses, `classical` (built in) or
  `mediapipe-face` (once installed); the same page of models (`face.models` / `face.model.*`)

### Display-only settings

These rows are in the dialog for After Effects parity and are stored, but have no EffectCraft
behaviour to change. `prefs.pages` reports them with `"live": false`; a test keeps this list in
step with the schema.

- `general.useSystemColorPicker`: EffectCraft has one colour picker on every platform and the
  web; there is no pure-Rust way to open the system colour panels.
- `composition.hardwareAcceleratePanels`: the Composition, Layer and Footage panels are always
  drawn by the GPU (egui on wgpu).
- `scripting.enableJsDebugger` (off): the JavaScript engine has no step debugger; script errors report
  their file and line in the Script Console.

Effect Controls uses compact, fixed 20 pt parameter rows, as After Effects does: each group level is indented beneath its effect, sibling names and values align, and a gap separates effects. The timeline keeps its fixed 19 pt rows. Both follow the whole-interface UI Scale.

## Keyboard shortcuts

Edit ▸ Keyboard Shortcuts (`Cmd+Alt+'`) opens the shortcut editor: an on-screen keyboard showing
which keys are assigned for the held modifiers (purple: application-wide, green: panel-specific,
both: split), modifier toggles, a searchable list of every command (all engine commands, menu
entries with bound parameters, the scripts File ▸ Scripts lists and the frontend's tool / panel
commands), and a preset menu.

- **Presets.** "EffectCraft Default" is After Effects' default layout and is read-only; editing
  it creates a "Custom" copy. Custom presets store only their differences from the default and
  can be duplicated, renamed, deleted, exported and imported (JSON). The active preset is what
  the menus show and what the shortcut dispatcher runs.
- **Assigning.** Select a command, then press keys in the shortcut field (or type them), or
  click a key on the keyboard with the modifiers toggled. Conflicts with other commands in an
  overlapping scope are listed before you assign.
- **Scope.** A shortcut belongs to the application, to a panel (Project, Timeline, Composition,
  Render Queue…) or to a context (editing text, a paint tool or a camera tool active, a mask
  selected). One chord can be bound once per scope, and the narrowest active scope runs it: an
  active context, then the panel with the keyboard, then the application. The Timeline and the
  Composition panel share their shortcuts. A context's shortcuts work only while it is active;
  a panel's shortcut that nothing nearer claims still works from the other panels.
- **Conflicts.** Two commands of one scope on one chord are a conflict (`shortcuts.conflicts`
  lists them; the default preset has none). The same chord in two scopes is an override: both
  keep working, and `shortcuts.set` reports it with `overrides: true`.

Commands: `shortcuts.list {query?, keys?, assigned?}`, `shortcuts.set {command, params?, keys}`,
`shortcuts.reset {command?}`, `shortcuts.preset {op: select|new|duplicate|delete|rename, name?,
from?, newName?}`, `shortcuts.export {preset?, path?}`, `shortcuts.import {path? | preset?}`,
`shortcuts.conflicts`.

## Auto-save and crash recovery

- Every *n* minutes (Settings ▸ Project ▸ Auto-Save) a project with unsaved changes is written
  to an `EffectCraft Auto-Save` folder next to it (or the custom folder) as
  `<name> auto-save N.ecproj`. Slots rotate through 1…maximum versions, overwriting the oldest.
  Untitled projects go to the custom folder, or to `EffectCraft Auto-Save` in the config directory.
- Every project and auto-save write is atomic: a temporary file is written and flushed, then
  renamed over the target, so a crash mid-write leaves the previous file intact.
- On Linux and macOS a save keeps the file's mode. When a save replaces an existing file, the
  temporary file is readable by its owner only until it has that file's mode, so a private project
  is never written into a more open file; if the file system refuses the mode, the save goes on
  with the owner-only file. The new file also gets the old file's group when that is allowed; when it
  isn't, the old group's access bits are not copied, so another group never reads what only the old
  group could. A new file gets the usual default mode.
- A project save through a symbolic link replaces the file the link points to, with the temporary
  file next to that file, and the link stays. A link to a file that doesn't exist is an error, and
  nothing is written. A chain is followed up to the operating system's own limit (40 links on
  Linux, 32 on macOS and FreeBSD); a longer chain is an error. Settings, auto-saves and caches
  don't follow links. File ▸ Save refuses to write, and writes nothing, when the project's path
  now leads to another file than the one it was opened from or last saved to (a link pointed
  elsewhere, or put where the file was); File ▸ Save As to that path writes the file it now leads
  to. A link pointed elsewhere while the project is being written is an error that names the file
  the project went to, and the project stays unsaved. An export, Save a Copy or Collect Files is refused onto the project's path, the file it
  leads to, every link on the way, and the file it led to when the project was opened or last
  saved.
- A project opened, imported or used as the New Project template through a symbolic link takes its
  relative footage paths, and looks for footage moved with it, from the folder of the file the link
  points to, not the link's folder, so a save through the link keeps them pointing at the same
  files.
- The desktop app watches the open project file (1 s while the window is in front, 5 s otherwise).
  A save by another process reloads the project into the running session once it has no unsaved
  changes or active render; otherwise the status line asks for File ▸ Revert. Auto-save keeps
  writing its recovery copies while such a change is pending: they go to their own files, so a
  crash still has the local work and the external edit is never overwritten.
- While the app runs, `session.lock` in the config directory records the open project and its
  latest auto-save. A clean quit removes it. If it is still there at the next launch, the app
  offers to open the latest auto-save (Settings ▸ Startup & Repair can turn this off).
- File ▸ Open Recent lists recent projects (stored in the settings), File ▸ Revert reloads the
  saved project, File ▸ Increment and Save saves `Intro.ecproj` as `Intro 2.ecproj`.

Headless MCP clients can opt in with `effectcraft-cli mcp --autosave`. Unlike the desktop's
interval, this writes changed dirty projects before sending each tool reply, with separate
version slots per server under `EffectCraft Auto-Save/MCP/` (or the custom folder's `MCP/`).
It reads settings without sharing the desktop's writable settings store or `session.lock`.
See [headless recovery](agents.md#keeping-headless-work-across-restarts) for how to reopen a
checkpoint after a client restart.

Commands: `file.autoSave` (now), `file.recoveryInfo`, `file.openRecent {index? | path?}`,
`file.clearRecent`, `file.revert`, `file.incrementAndSave`.

## Logs

The desktop app writes its log records to standard error and to `Logs/effectcraft.log` in the
config directory. Each launch moves the previous log to `effectcraft.1.log` (and that one to
`effectcraft.2.log`), so the log of a run that crashed survives the next start; a log stops
growing at 16 MiB. A launch from the Dock, the Start menu or a launcher has no terminal, so
attach these files to a bug report. Help ▸ Reveal Logging File shows this run's log (or Help ▸
Enable Logging's `EffectCraft Log.txt` while that is on, which keeps every EffectCraft record
across launches).

By default the log has `info` records from EffectCraft and warnings and errors from everything
else. `RUST_LOG` replaces that with env_logger-style directives: `debug`,
`warn,effectcraft_render=trace`, `wgpu_core=info`. The control-channel token is never logged.
