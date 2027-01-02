# Driving EffectCraft from agents

Everything in EffectCraft is an engine command with a stable id and JSON params. Menus, shortcuts,
panel gestures, the CLI, the control channel and MCP all go through the same commands, so anything a
user can do, an agent can do too. There are three ways in:

Render-queue outputs cannot replace footage, proxies or the project file. See
[render source protection](file-format-parity.md#render-source-protection) for aliases, default names and sequence
limits. This guard does not change ordinary-file overwrite defaults or add another confirmation API.

| Interface | Best for | Needs a window |
|---|---|---|
| **MCP** (`effectcraft-cli mcp`) | Claude Code and other MCP clients | the open window while the ArtCraft Launcher lets agents use EffectCraft, otherwise headless |
| **CLI** (`effectcraft-cli exec/get/set/...`) | one-shot scripting and CI; JSON output with `--json` | no |
| **Control channel** (`effectcraft --control 9877`) | driving and seeing the live UI; see [control-protocol.md](control-protocol.md) | yes |

While the desktop app is open, a `.ecproj` saved by another process (CLI, headless MCP, an editor)
is detected by the project watcher (1 s while the window is in front, 5 s otherwise) and reloaded
into the running session once it is clean and idle. Unsaved GUI work is never discarded: the change
is held and the status line asks for File ▸ Revert. Prefer the open window (below) for agent edits
so they apply directly to the live session instead of going through a file round-trip.

## Agents in the open window

The ArtCraft Launcher has one switch for every Craft app: **Settings › AI agents › Let AI agents
use Craft apps**. Turning it on registers the suite once in your MCP clients (Claude Desktop,
Claude Code, Cursor, LM Studio). EffectCraft writes no client configuration of its own. While the
switch names EffectCraft (behind the suite's `AI-MCP` flag):

- **The open window serves agents.** It listens on `127.0.0.1` with a per-launch token and
  publishes where in its settings folder (`agent-connection.json`, which holds the port, the
  process id and the token file, but no secret). When the switch turns off, it stops at once and
  removes the file. A file left behind by a crash is removed at the next start. This is the shared
  `craft_automation::agents::AgentLink`; see [control-protocol.md](control-protocol.md#agents-channel).
- **Plain `effectcraft-cli mcp` finds it** on every tool call, so the client's configuration holds no
  port and no token, and EffectCraft may start, quit or change port while the client stays
  connected. The CLI checks that the window holds the token before it sends anything (challenge
  handshake). While agents aren't let in, the session runs headless. While they are and EffectCraft
  is closed, the closed-app choice below decides. A session that went headless stays headless.
- **When EffectCraft is closed**, Settings › AI Agents decides:
  - start EffectCraft and wait (the default);
  - use a session without a window, with the agent folders;
  - report "EffectCraft isn't running: open it, then try again."

  `--when-closed launch|headless|error` overrides the setting for one session, and `--headless`
  never uses the window. So do `--autosave` and the project options (`--project`, `--demo`,
  `--empty`).
- **Agent folders.** Agent requests open files only from the agent folders and save only into
  them, in the window too: the Automation Read and Write Folders on the Agents page, or
  `Documents/ArtCraft/Agents/EffectCraft` (created when first used) when they are empty. The checks
  are the same as for `--automation-read-root` / `--automation-write-root` (see
  [MCP conventions](mcp.md#confining-file-access)). They cover each command an agent runs, and the
  commands its queued keys and clicks run until they have been applied. A screenshot or frame
  without a file comes back inline. A project an agent opens reads its footage only inside the
  agent folders, as a headless session does: footage outside them shows as missing until the person
  opens a project themselves. A folder that can't be used means no file access, never
  unrestricted access, and the Agents page says why. The `agent_folders` tool names the folders the
  session really uses. Agents can't change the agent settings; only the person can.
  `--automation-read-root` / `--automation-write-root` on plain `mcp` bind calls to the window too:
  they must pass both those and the window's agent folders.
- **Settings › AI Agents** (shown with the `AI-MCP` flag) has the launcher's state, the port agents
  connect on, Control Port, the two folders and the closed-app choice. These settings are saved as
  you change them, in `agents.json` in the settings folder, where `effectcraft-cli mcp` reads them.
  Browse… doesn't open a folder picker on this page yet: type the path.

What the person does in the window is never confined. `--control` (below) is separate: it keeps
its own channel for the whole run, and the Agents page then says the launch options manage the
connection.

## MCP setup

Build once with `cargo build --release -p effectcraft-cli`, then register the server. For Claude
Code, add a `.mcp.json` at the project root:

```json
{
  "mcpServers": {
    "effectcraft": {
      "command": "/path/to/effectcraft/target/release/effectcraft-cli",
      "args": ["mcp"]
    }
  }
}
```

This repository ships a ready-made [`.mcp.json`](../.mcp.json): `effectcraft` (headless, demo
project loaded) and `effectcraft-app` (bridged to a desktop app started with `--control 9877`). Both
run through `cargo run --release`, so the first start compiles; run
`cargo build --release -p effectcraft-cli` once beforehand to avoid an MCP startup timeout.

You can also register it from the command line:
`claude mcp add effectcraft -- /path/to/target/release/effectcraft-cli mcp`. Other clients (Claude
Desktop, Cursor and the like) take the same `command` and `args`.

- **Headless** (`["mcp"]`): an in-process session with no window. Add `"--demo"` or
  `"--project", "file.ecproj"` to start with content. Startup is instant. It renders on the CPU
  unless you add `"--gpu"` (`["mcp", "--gpu"]`), which attaches the GPU compositor on a device of
  its own; if no adapter is usable the server says why and exits. `get_project`'s `renderer`
  (`render.backend`) reports `active` (`gpu` / `cpu`) and, on the CPU, `why`.
- **Bridge** (`["mcp", "--bridge", "9877"]`, deprecated): drives a running `effectcraft --control 9877`,
  so you see every change live. Bridge mode adds `screenshot` and the `ui_*` tools. It signs in with
  the token the app keeps for that port ([control-protocol.md](control-protocol.md#authentication)),
  so run it as the same user as the app. Plain `mcp`
  reaches the open window by itself (see above); `mcp --bridge` prints a deprecation line and will be
  removed in a later release.

After a broken connection, the bridge retries explicitly read-only control queries once.
Engine commands, UI edits and unknown methods whose transmission or reply fails report an
unknown outcome: the app may already have applied them. Inspect the app before explicitly
retrying. A later call reconnects; timeouts and malformed replies are never automatically resent.

### From an installed release

The release packages ship `effectcraft-cli` alongside the desktop app, so no build is needed:

| Install | CLI |
|---|---|
| Windows (MSI) | `%LOCALAPPDATA%\Programs\ArtCraft\EffectCraft\effectcraft-cli.exe` by default (`C:\Program Files\ArtCraft\EffectCraft\effectcraft-cli.exe` for an all-users install, under `Program Files (x86)` instead for the 32-bit build, or wherever you installed it otherwise), not on `PATH` |
| Linux (deb, rpm) | `/usr/bin/effectcraft-cli` |
| macOS | `EffectCraft.app/Contents/MacOS/effectcraft-cli` inside the app, or the separate `effectcraft-cli-<version>-macos-<arch>.zip` release asset |

```sh
# Windows (PowerShell), default install folder
claude mcp add effectcraft -- "$env:LOCALAPPDATA\Programs\ArtCraft\EffectCraft\effectcraft-cli.exe" mcp
# Linux, or macOS with the CLI unzipped onto PATH
claude mcp add effectcraft -- effectcraft-cli mcp
```

The server speaks JSON-RPC 2.0 over stdio, one message per line, and supports MCP protocol versions
2025-06-18, 2025-03-26 and 2024-11-05 (`initialize`, `ping`, `tools/list`, `tools/call`).

### Keeping headless work across restarts

Start `effectcraft-cli mcp --autosave` (MCP args `["mcp", "--autosave"]`) to preserve
unsaved headless work. Each tool call that changes a dirty project writes a checkpoint before
its reply is sent, so even killing the server after that reply leaves the work on disk. EOF
and transport errors also flush outstanding changes. Queries do not rotate the saved versions.
A failed checkpoint adds a warning to the tool reply; the edit remains in memory and the next
call retries. Use `save_project {path}` to a writable location before disconnecting if warned.

Each server has its own folder under `<config directory>/EffectCraft Auto-Save/MCP/` (or
`<custom Auto-Save folder>/MCP/`). A session given `--automation-write-root` keeps it under
`<first write root>/EffectCraft Auto-Save/MCP/` instead, so it writes nothing outside its roots;
with only `--automation-read-root`, `--autosave` is refused. The maximum-version setting applies
within that folder.
`--autosave` enables these checkpoints regardless of the desktop's Auto-Save toggle and interval;
it reads settings without writing desktop preferences, shortcuts or crash-recovery state.
`EFFECTCRAFT_CONFIG_DIR` overrides the platform config directory. Session folders are retained
for recovery; remove old folders once their work is saved elsewhere.

`initialize` instructions and `_meta.effectcraftAutoSave` list the current folder and up to five
previous dirty sessions; `get_project.autosave` also reports the latest checkpoint and errors.
Recover explicitly with `open_project {"path":"<checkpoint .ecproj>"}`, then
`save_project {"path":"Recovered.ecproj"}`. Prior sessions may still be running and are never
opened automatically. Replacing a dirty project with `open_project` or `file.newProject` discards
it intentionally; save it first. The metadata describes the current project in each session.

Without `--autosave`, headless work is in memory until explicitly saved. The flag is headless
only; a bridged desktop app owns its auto-saves. An edit interrupted before its reply is received
may be absent from the last checkpoint.

See [MCP conventions](mcp.md) for core tools, resources, strict arguments, and render progress/cancellation.

### Tools

| Tool | What it does |
|---|---|
| `list_commands {filter?, enabled_only?, schemas?, compact?}` | Discover command ids, their param docs (and, with `schemas`, a JSON Schema each), and whether each can run now; `compact` lists only ids and labels (and overrides `schemas`). |
| `describe_command {command \| id}` | One command in full: label, menu, shortcut, params doc, JSON `schema`, enabled / `why`. |
| `execute_command {command \| id, params?}` | Run any command (undoable). Unknown parameter keys are rejected with the accepted list. |
| `get_state` | Editor state (active comp, time, selections, tool) plus `app`: version, command and effect counts, export formats, parity summary. |
| `run_script {code, name?}` | Run JavaScript with the After Effects-style scripting object model (`app.project`, `comp.layers.addText(…)`, `layer.property("ADBE Transform Group").property("ADBE Position").setValueAtTime(…)`…). Returns `{ok, result, output, error: {message, line, column}}`; edits are undoable. |
| `get_project` / `get_comp {comp?}` | Project items, comp settings and layers. |
| `get_layer {layer, comp?, time?, depth?, flat?}` | A layer's property tree (`depth` limits how many group levels expand). Every node has a `path`. |
| `get_property {layer, path, comp?, time?}` | A leaf property's value at a time, keyframes and expression; a popup (enum) property adds `options` (`[{value, label}]`, zero-based values, also in `get_layer`). Group paths (for example `geometryOptions`) contain children: inspect them with `get_layer`, then query a leaf such as `geometryOptions/extrusionDepth`. |
| `set_property {layer, path, value?, time?, timeBase?, expression?, comp?}` | Sets a static value. With `time` it sets a keyframe (`timeBase: "comp"` for comp seconds); with `expression` it sets an expression. |
| `add_keyframe {layer, path, time+value \| keys:[...], timeBase?, interpolation?, comp?}` | Adds keys (layer seconds, or comp seconds with `timeBase: "comp"`), then optionally applies linear/bezier/hold/easyEase. |
| `list_effects {filter?, compact?}` | Effect ids, names, categories, GPU / 32-bpc support and parameters; `compact` lists only ids, names and categories. |
| `list_fonts {query?, variable?, rescan?}` | Font families text layers can use, bundled and installed, with their styles, origin, whether each is a variable font and own-language name; `variable` lists only variable fonts; `rescan` picks up fonts installed since launch. |
| `add_effect {layer, effect, values?, comp?}` | Apply an effect and set its parameters in one call and one undo step (a failing value leaves nothing applied); returns the instance path (`effects/#n`) and its parameter paths. |
| `render_frame {comp?, time? \| times?, columns?, labels?, max_side?, path?, inline?, transparent?}` | Returns a PNG image of a frame; `transparent: true` keeps the alpha (as an RGB + Alpha render writes it) instead of compositing over the comp background. `times` (1 to 64 comp seconds, not with `time`) returns one contact-sheet PNG instead, the frames tiled row by row in the order given: `columns` sets the grid width (default near-square), `max_side` applies to each cell (default 320; a sheet is at most 7680 pixels on a side), `labels` (default true) draws each cell's time. The metadata gives `comp`, `times`, `columns`, `rows`, `cellWidth`, `cellHeight`, `width` and `height`. `path` writes the sheet in a headless session; bridged, a sheet comes back inline only. |
| `open_project {path \| demo \| new}` / `save_project {path?}` | Open and save files. |
| `undo {steps?, expect?}` / `redo {steps?, expect?}` | History. `steps` (default 1) are taken as one engine command (`edit.undo` / `edit.redo` with `steps`), so no edit by the window or another controller can fall between two of them; the answer is `{steps, undoStack}`, `steps` being how many were done (fewer than asked when the history runs out). `expect` is a state id from `history`: the call refuses, changing nothing, when that state is not the current one (see History below). |
| `history {goto?, expect?}` | The branching undo history (History panel): every state with its index, id, label, branch depth and whether it's current; `goto` (an index or id) jumps to any state, on any branch, without losing the others; `expect` (a state id) makes the jump refuse, changing nothing, unless that state is the current one. |
| `script_ui {action?, window?, widget?, value?, result?}` | Drive ScriptUI windows that scripts opened: `list` (default) the open windows, `get` a window's control tree, `click` a button / checkbox / radio button, `set` text, a slider or a list item, `close` a window (`result`: what a dialog's `show()` returns, default 2 = Cancel). |
| `batch {steps: [{command, params}], label?, atomic?}` | Several commands in one call and one undo step (`engine.batch`); `"$N.key"` in a param is step N's result (`"$1.layer"`). A failing step rolls the batch back and names the step. |
| *(window)* `screenshot {panel?, id?, max_side?, path?}`, `ui_inspect`, `ui_elements {prefix?}`, `ui_click`, `ui_drag`, `ui_key`, `ui_type`, `ui_set`, `control {method, params}` | Look at and operate the live window. |
| `command_list` | List commands (same arguments as `list_commands`). |
| `command_run {id, params?}` | Run a command. |
| `command_batch {steps, stop_on_error?}` | Run commands in order with per-step results; each edit has its own undo step. |
| `doc_inspect` | Project overview and active composition. |
| `agent_folders` | The folders this session's file commands may open from (`read_folder`) and save to (`write_folder`), or `unrestricted: true` for the deprecated `--bridge` started without automation roots. In the open window, the window answers from the agent folders it uses. |
| `render_preview` | Render a PNG without writing a file (`comp`, `time`, `max_side`, `transparent`), or a contact sheet of several times (`times`, `columns`, `labels`, as `render_frame`). |

Layers are referenced by id (from `get_comp`), `"@id"`, `"#n"` (1-based place from the top) or name.
A bare number is an id when a layer of the comp has it, and otherwise the 1-based place it spells, so an
id that was kept after its layer was deleted can land on another layer. For an id held across calls send
`"@id"` instead: it is that id and nothing else, and the call is refused when no layer has it. The same
`"@uid"` form names an effect (`effect`, `effects`), a mask (`mask`) or a text animator (`animator`) by
its uid; their bare numbers are read as a uid first, then as a 1-based place. A layer, effect, mask or
animator whose name is `@` followed by digits is reached by its id or place, not by that name. An
`"@id"` whose digits are past `u64` names nothing and is refused too; for `liquify.stroke` and
`liquify.clear`, an explicit `effect` that is not a uid or such an id is refused, and the last Liquify
effect is the default only when `effect` is omitted. Comps are
referenced by id or name, and default to the active comp. An id may also be sent as a string (`"98"`):
an all-digit string that matches no name is taken as the id. Property paths come from `get_layer`, for
example `transform/position`, `transform/opacity`, `effects/#1/blurriness` or `@57` (by uid). Times
are in seconds. Keyframe times are layer time, which equals comp time unless the layer is offset or
stretched.

Use MCP `execute_command` for engine commands `prop.set`, `prop.addKey`, `keys.set` and
`keys.select` with `timeBase: "layer" | "comp"`; omitted means `layer`. The convenience tools
`set_property` and `add_keyframe` take the same `timeBase` (layer time when omitted). The input base applies to
both `keys.set.time` and `newTime`, and to every `keys.select.keys[].time`.
Omitted `prop.set` or `prop.addKey` times use the target comp's CTI. By default, supplied write times snap
to its nearest comp frame before conversion to stored layer time, including stretched or
reversed layers. For subframe keys, use `execute_command` with `prop.addKey` and
`snapToFrame: false`. With that option and an explicit `timeBase`, the command also returns the
zero-based `index` of the inserted or replaced key. Existing `keys.set` neighbor constraints and
roving adjustment still apply.

Explicit bases add timing metadata to mutation replies; `keys.select` reports timing in
`keys[]` for the resulting selection. Returned key `time` and `layerTime` are layer seconds;
`compTime` is comp seconds. Omitted-base `prop.set`, `prop.addKey` and `keys.select` retain
their existing JSON value/count replies even outside the active range. Timing metadata
carries outside-range warnings; the existing objects from `keys.set` and `prop.get.keys[]`
also report both bases and warnings. `prop.get.time` is comp seconds. Separated Position
`prop.set` retains per-axis replies; for these commands, `path` or `prop` identifies a property, not a group.

On a stretched layer, `compTime` and a script's `keyTime(i)` are approximate when no comp
tick maps to the stored layer tick. Adjacent keys can then share a comp time. To edit one
key, pass its `layerTime` as `time` to `keys.set` with `timeBase: "layer"`. In a script,
use `setValueAtKey(i, value)` with the key's one-based index.

Set offsets with `layer.timing {layer, start: 10.5}`; `in`, `out` and `delta` also use comp seconds; `inDelta` / `outDelta` trim each layer from its own in/out point.
For an unstretched layer starting at 10.5 s in a 30 fps comp,
`prop.addKey {layer: "A", path: "transform/opacity", time: 15.3,
timeBase: "comp", value: 0}` writes a key at comp 15.3 s (layer 4.8 s), matching
`prop.get {layer: "A", path: "transform/opacity", time: 15.3}`.

Command params are checked against each command's `params` doc. An unknown key, such as
`layer.select {"index": 2}`, returns an error that lists the accepted keys (here `layers, add, toggle, keepProperties`)
instead of being ignored.

A key a command reads as a whole number (a count, an index, a frame or a uid such as `prop`) takes `2` and `2.0`
alike, so a client that writes every number as a double works. A number written with a decimal point is accepted
up to 9007199254740991 (2^53 - 1); a larger id, such as a uid, must be written as an integer (without `.0`), because a
double can no longer tell it from its neighbours. A value the key cannot read, such as
`2.5` for a count, `-1` for a count that cannot be negative, `"2"` or `true`, is refused with an
error that names the command and the key, and nothing changes. Layer, comp and other references keep their own rules. `merge` takes text; a number is
refused the same way.

### A typical session

1. `execute_command {"command":"comp.new","params":{"name":"Intro","width":1920,"height":1080,"frameRate":30,"duration":4}}`
2. `execute_command {"command":"layer.newText","params":{"text":"Hello","size":160,"fill":"#ffffff"}}` returns `{"layer": 2}`.
3. `add_keyframe {"layer":2,"path":"transform/position","keys":[{"time":0,"value":[-300,540]},{"time":1.5,"value":[960,540]}],"interpolation":"easyEase"}`
4. `execute_command {"command":"effect.apply","params":{"layer":2,"effect":"Gaussian Blur"}}`, then `set_property {"layer":2,"path":"effects/#1/blurriness","value":8}`
5. `render_frame {"time":1.0}` lets you look at the result, and `save_project {"path":"intro.ecproj"}` saves it.

### Cookbook

Short recipes; every step is one tool call.

| Goal | Calls |
|---|---|
| Orient yourself | `get_state` → `get_project` → `get_comp {}` |
| Find the right command | `list_commands {"filter":"mask"}` → `describe_command {"command":"mask.new"}` (params + JSON Schema) |
| Title card | `execute_command comp.new {...}` → `execute_command layer.newText {"text":"Hi","size":120}` → `render_frame {"time":0}` |
| Animate | `add_keyframe {"layer":2,"path":"transform/scale","keys":[{"time":0,"value":[0,0]},{"time":0.5,"value":[100,100]}],"interpolation":"easyEase"}` |
| Effect with settings | `list_effects {"filter":"glow"}` → `add_effect {"layer":2,"effect":"Glow","values":{"threshold":40,"radius":30}}` → `set_property {"layer":2,"path":"effects/#1/intensity","value":2}` |
| Key a green screen | `add_effect {"layer":2,"effect":"Keylight (1.2)"}` → `execute_command effect.pickColor {"layer":2,"effect":1,"param":"screenColour","x":20,"y":20,"average":true}` (a screen pixel, layer space; samples the effect's input) → `set_property {"layer":2,"path":"effects/#1/screenMatte/clipBlack","value":10}` → `render_frame {"transparent":true}` |
| Key objects by Cryptomatte | `add_effect {"layer":2,"effect":"Cryptomatte"}` → `execute_command effect.pickCryptomatte {"layer":2,"effect":1,"x":120,"y":80}` (the ID under that layer pixel replaces the Selection; `"mode":"add"` / `"remove"` edit it; `effect.cryptomatteAt` with the same point only reports the name) → `render_frame` |
| Drive with an expression | `set_property {"layer":2,"path":"transform/rotation","expression":"time*90"}` |
| Inspect a layer | `get_layer {"layer":2,"flat":true}` (every property with its `path`, value, key count) |
| Check the result | `render_frame {"time":1.5,"max_side":640}`; in bridge mode `screenshot {"panel":"Timeline"}` |
| Undo a mistake | `undo {}`, or `history {}` then `history {"goto": n}` |
| Missing media after opening | `execute_command footage.check {"wait":true}` → `{checked, missing, probed}` (and `errors`: files that are there but can't be read); then `file.findMissing {"what":"footage"}` |
| Save | `save_project {"path":"out.ecproj"}` |

The desktop app checks footage in the background after every open (a "Checking footage" job in
the Progress panel, `jobs.list`); headless sessions run `footage.check` when they want it.

### Pitfalls

Things that tripped up a long agent-driven session (a multi-scene 3D piece built entirely over MCP).

- **Layer time vs comp time.** `add_keyframe` and `set_property` with `time` take layer time;
  `get_property` and `render_frame` take comp time. Those tools and the engine keyframe commands
  default to layer time; pass `timeBase: "comp"` to supply comp seconds on offset or
  stretched layers. In `run_script`, `setValueAtTime`, `setValuesAtTimes` and `addKey` keep
  subframe times in comp seconds, the same time base that `keyTime` returns. Without an
  explicit engine time base, subtract the layer's start time before keying an unstretched layer
  ([#257](https://github.com/storytold/effectcraft/issues/257)).
- **Moving a layer in time.** `execute_command layer.timing {"layers":["Scene 2"],"start":5.1}` sets
  the start time in comp seconds and moves the in and out points with it.
- **Loops in scripts.** `run_script` can call any engine command with `app.run(id, params)`, for
  example `app.run("layer.new3dPrimitive", {kind: "cube", position: [x, y, z]})` inside a loop. A
  script that throws keeps the edits it already made: wrap it in `app.beginUndoGroup()` /
  `app.endUndoGroup()` so one `undo {}` removes them all. (`batch` rolls back on its own.)
- **Save early in headless mode.** Without `--autosave` the headless server keeps the project in
  memory only, so a server restart loses unsaved work: start it with `mcp --autosave` (see above)
  or call `save_project {"path": …}` after each milestone.
- **Environment light.** `layer.newLight` also accepts `"kind":"Environment"`: an equirectangular
  image that metallic surfaces reflect. Set its `lightOptions/source` to a footage, comp or solid
  layer by layer id; with no source it uses the comp's Environment Layer (`layer.environment`),
  or a default studio environment — bright above and toward the initial camera, dark below and
  behind, at a dim 0.3 mean level — of the light's colour × intensity when there is none; either
  way the light brightens the scene. A selected Source or Environment Layer that fails to
  render — a deleted layer, missing footage — lights nothing instead: the light never silently
  falls back to the studio default. It has `castsShadows`/`shadowDarkness`/`shadowDiffusion`
  like the other lights: Cast Shadows shades the scene from the image's dominant bright region
  (the default environment's key, or a source image's brightest area; an image without a
  sufficiently strong dominant direction has none — a uniform one, or opposing bright regions
  that cancel — so it casts no shadow) — the region weighted by the light's colour, so a
  coloured light shadows from the regions it actually lights (opposing red and blue regions
  cancel to a white light, but a red light's shadow comes from the red one) — occluding only
  that key's share of the light, so the
  shadow stays partial like After Effects' area-light shadows, and soft by default (a penumbra
  of at least 8 pixels or four map texels, plus Shadow Diffusion). It only lights
  Advanced 3D comps, so creating one (or changing a light's type to Environment) switches a
  Classic 3D comp to Advanced 3D
  ([#261](https://github.com/storytold/effectcraft/issues/261),
  [#2436](https://github.com/storytold/effectcraft/issues/2436)).

### Cookbook (from end-to-end QA)

The scenarios in `crates/automation/tests/it/` and `apps/effectcraft-cli/tests/it/qa_template.rs`
build real projects through these interfaces; they are worked examples of everything below.

* **Name things when you create them**: `layer.newText`, `layer.newShape`, `layer.newSolid`,
  `layer.newNull`, `layer.newCamera` and `layer.newLight` take `name`, so later calls can say
  `"layer": "Title"`. A reference that matches no layer is an error, never a silent no-op.
* **Nested comps**: `comp.settings {preserveFrameRate, preserveResolution}` (Composition Settings ▸
  Advanced); `comp.info` / `get_comp` report both. A precomp layer shows nothing outside its
  nested comp's span.
* **Viewer Resolution** belongs to each comp and is saved with the project, as in After Effects:
  `view.res.full|half|third|quarter|auto {comp?}` or `view.res.custom {factor: 1..40, comp?}`
  (headless too; no undo step, the project becomes modified). `comp.info` reports `resolution`
  and `resolutionFactor` (`null` for Auto).
* **Several footage items at once**: `file.newCompFromSelection {single, dimensionsFrom, duration,
  sequence, overlap, overlapDuration, transition, addToRenderQueue}` is one undo step (select the
  items first: `project.select`).
* **Where an item is used**: `project.usedIn {item?}` → `{item, count, comps: [{id, name, layers}]}`
  counts the layers, in every comp, whose source the item is (direct uses only, as the Project
  panel's "Name ▾, used 3 times" header; its ▾ lists the comps and opens the one picked).
* **Locked layers** are left alone: `edit.clear`, `layer.arrange`, `layer.transform` and
  `layer.centerAnchor` skip them and fail when every target is locked ("… is locked"); Select
  All and `layer.selectNext` / `selectPrevious` step over them. Unlock with
  `layer.setSwitch {"layers": [...], "switch": "lock", "value": false}` or `layer.unlockAll`.
* **Un-precompose**: `layer.unprecompose {layer?, force?, dryRun?}` (Layer ▸ Un-precompose) expands the
  selected pre-comp layer into copies of its composition's layers at its place (order, keyframes,
  effects, masks, parenting, mattes, markers kept; timing moved by the layer's Start and trimmed to
  what it showed; Position minus Anchor Point added to the unparented ones). One undo step; the
  nested comp stays in the project; the nested comp's frame no longer clips what its layers draw
  outside it. Only a **locked** pre-comp layer is refused (with or without `force`), changing
  nothing. Everything that would change the picture or drop something is a warning: the pre-comp
  layer has a parent or matte, effects, masks, layer styles, a non-default Scale / Rotation /
  Opacity, an animated transform, time remap or stretch, a blending mode, Video or Audio off, Solo
  or Guide on, the 3D / collapse / adjustment switch or Preserve Transparency, or is used by another
  layer (parent, matte or a layer property), or an expression of another layer names it (by name in
  quotes or as `layer(<index>)`; listed per property, the expression is left as written and will
  no longer find it); or the nested comp holds a camera, light, adjustment,
  3D, collapsing or soloed layer, or a layer with a blending mode or Preserve Transparency, preserves
  a frame rate other than the comp's, has a motion-blur shutter other than the comp's (with motion
  blur layers), or has an unparented layer with a Position expression while the pre-comp layer's
  Position differs from its Anchor Point (the move is added to stored values only). Without
  `force` such a call is an error listing every reason and nothing changes; `dryRun: true` returns
  `{dryRun, warnings}` without changing anything. With `force: true` it unpacks anyway and returns
  `{layers, warnings}`: what the pre-comp layer itself carried (effects, masks, styles, transform
  beyond Position, time remap, blending mode, switches, its parent and matte) is dropped, and other
  layers' parent, track matte and layer-property links to it are removed. The menu shows the
  reasons and asks (Unpack Anyway / Cancel, `dialog.unprecompose.force` /
  `dialog.unprecompose.cancel`); a layer without reasons unpacks without asking.
* **Quick Set Anchor**: `layer.quickSetAnchor {point: topLeft|top|topRight|left|center|right|bottomLeft|bottom|bottomRight, layers?}`
  (Layer ▸ Transform ▸ Quick Set Anchor) moves the Anchor Point of 2D layers to that point of their
  content and shifts Position and its keys so the layers don't move, in one undo step. 3D and
  locked layers, and layers whose Anchor Point, Scale or Rotation is keyed or has an expression,
  are skipped (an error when none is left); returns `{layers}`.
* **Solid Settings**: `layer.settings {layer, name?, color?, width?, height?, pixelAspect?,
  affectAll?}` edits a solid or adjustment layer's solid (and renames the layer and the solid).
  A solid shared by several layers (duplicates share theirs) changes for all of them unless
  `affectAll: false`, which gives this layer its own copy; the reply names it (`{layer, solid}`).
  Cameras and lights take their own settings through the same command.
* **Use the paths replies give you**: `effect.apply` returns `{effects: [uid], paths:
  ["effects/#2"]}`; `layer.addShapeItem {kind, group?: uid|path}` returns `{uid, path}` (e.g.
  `contents/group/contents/gfill`), ready for `set_property`. `@uid` works as a whole path.
* **One call, one undo step**: `batch {"steps":[{"command":"layer.newShape","params":{"kind":"ellipse","name":"Ring"}},{"command":"layer.addShapeItem","params":{"layer":"$1.layer","kind":"trim"}},{"command":"prop.addKey","params":{"layer":"$1.layer","path":"transform/opacity","time":0,"value":0}}]}`
  (a string param that is exactly `"$N"` or `"$N.key"` is replaced; `$2.path` is the trim's path).
* **Expressions**: `set_property`/`get_property` replies carry `evaluated` (what renders) next to
  `value` (the keyframed value) and `expressionError` when the expression fails. An expression with
  a syntax error is kept but disabled, so it renders `value` and reports the syntax error.
* **Keyframes like a person**: `keys.select {keys, toggle: true}` (Shift+click), `keys.selectEqual`
  / `selectPrevious` / `selectFollowing`, `keys.move {delta, merge}` (steps sharing a merge key are
  one drag: each applies to the keys as they were before it, so a key passed over survives) and
  `keys.transform {…, merge, fromStart: true}` (values are the whole transform since the drag
  started). **Quick Offset** (Ctrl/Cmd+Alt drag in the Timeline): `layer.quickOffset {delta,
  layers?}` and `keys.quickOffset {delta}` stagger the selected layers, or each layer's selected
  keys together, in selection order: the first stays, the last moves by `delta` (comp seconds) and
  the ones between by equal steps, onto subframes; `merge` + `fromStart: true` make `delta` the whole
  drag. Keys of locked layers can't be selected. Copy / paste: `keys.copy`, then `keys.paste`
  at the current time (keys copied from several layers go to as many selected layers in order).
  Whole effects: `effect.copy`, then `effect.paste {layers}` places the earliest copied effect
  key at the destination comp's current time, preserving the offsets between all copied
  effects and parameters, including on offset or time-stretched layers.
  `time.nextKey` / `time.previousKey` / `keys.selectAll` take `visible: [{layer, prop}]` to act
  only on those properties (the Timeline passes its revealed ones, as J / K and Ctrl+Alt+A do).
* **Easing with Keyframe Velocity**: select keys by path, `keys.select {"keys":[{"layer":"Ring","path":"contents/trim/end","time":0}]}`,
  then `keys.velocity {"outSpeed":0,"outInfluence":33.33}`.
  `keys.delete`, `keys.velocity` and `keys.interpolation` also take the keys themselves, in
  `keys.select`'s form, and the composition they are in: `keys.delete {"comp":"Intro","keys":[{"layer":"Ring","path":"contents/trim/end","time":0}]}`
  acts on those keys of that composition (the active one when `comp` is left out) and leaves the
  active composition and every key selection as they were, except that a deleted key is no longer selected. A key
  entry gives `time` (snapped to the nearest stored key, read in `timeBase`) or `index` (the 0-based place of the stored key in its
  property, with no time conversion; both is refused). A key
  that matches nothing refuses the whole call. `keys.select` only selects in the active composition and refuses a
  `comp` that names another.
* **Gradients**: `set_property {"path":"contents/gfill/colors","value":["#0080ff","#ffff00"]}` or
  `{"colors":[[0,"#0080ff"],[1,[1,1,0]]],"opacities":[[0,1],[1,0.5]]}`.
* **Projects**: `file.import` takes `.ecproj` / `.ecprojx` and After Effects projects (`.aep`, `.aepx`)
  too, each into a folder named after it (`projects` in the result). An After Effects project that
  would lose parts is refused (an `errors` entry, nothing imported): `file.importAep {"path": …,
  "dryRun": true}` lists the losses, `"allowLosses": true` imports the rest.
* **Image sequences**: `file.import {"paths":["/r/shot_0001.png"], "sequence": true}` imports the
  file's whole numbered run as one item (several picked frames: that range; a folder: each run in
  it, also without `sequence`). Without `"sequence": true` a picked or dropped numbered file imports
  as one still, as in After Effects; `"alphabetical": true`: Force Alphabetical Order, the files
  play one after another) at `frameRate` or 30 fps (Settings ▸ Import). A gap in the numbering holds
  the previous frame, as in After Effects. `file.interpretFootage {"items":[id], "frameRate":12,
  "startTimecode":1001}` conforms them and sets Override Start (the item and layers that ran to its end get the new
  length). See [footage.md](footage.md).
* **Colour of footage**: `file.interpretFootage {"items":[id], "preserveRgb":true}` is Interpret
  Footage ▸ Preserve RGB: the file's values unconverted (float EXRs stay linear), for a
  per-layer OCIO conversion or data passes. `"toneMapHdr"` is Tone Map HDR to SDR: Rec. 2100 HLG
  footage (phone HDR video; on when it imports, and when `colorProfile` moves other footage to
  `rec2100hlg` without it) shown as an SDR display shows it.
* **OCIO effects**: with Configuration ▸ Custom, `configFile` is a `.ocio` path or the config's
  text; `effect.warning {layer, effect}` says what Effect Controls warns about (a config it
  can't read, a colour space it lacks, transforms that pass colours through) or `null`.
* **Multi-layer OpenEXR**: the footage shows the main picture as After Effects does (the
  unprefixed `R`, `G`, `B` (`A`) of the first part with them, else `Y` as grey; a file of named
  layers only, such as Blender's `ViewLayer.Combined.R`, is black). `layer.channels {layer}`
  lists a footage layer's EXR layers and
  channels (`{"layers":[{"name":"diffuse","rgba":["diffuse.R","diffuse.G","diffuse.B",""]}]}`);
  EXtractoR shows them when its `red` / `green` / `blue` / `alpha` are set to those names
  (`prop.set {"path":"effects/#1/red","value":"depth.Z"}`). Effect Controls offers them as popups.
* **Masks**: `layer.addMask {layer, shape: rect|ellipse|rounded, rect, roundness}` first, then
  `layer.mask.set {field: feather|expansion|opacity, value}`. A Rounded Rectangle mask's corner
  radius (`roundness`, layer pixels) is set when it's added and changed later with
  `mask.setRoundness {layer, mask, roundness}` (0 = square corners); it only reshapes a rectangular mask.
* **Renders**: `renderQueue.add {comp, format: h264|prores|webm|png…, channels: rgba,
  proresProfile: 4444, output}` then `renderQueue.render {"wait": true}` (an item whose footage is
  missing or outside the read roots fails unless `allowMissing: true`, see [mcp.md](mcp.md)). For an asynchronous
  render, poll `renderQueue.progress {}` for frame counts, percentage, rate and ETA. A finished
  job returns its most recent item's outcome in `lastItem`; before the first render this is null.
  Check a render by
  importing it (`file.import`, `file.newCompFromSelection`) and `render_frame {transparent: true}`
  for its alpha (ProRes 4444 and WebM VP9 alpha both read back as straight alpha).
  OpenEXR sequences (`format: exr`) are scan-line files, linear and premultiplied, and take
  `exrCompression: none|rle|zips|zip|piz|pxr24|b44|b44a|dwaa|dwab` (default `zip`, 16-line
  blocks; `zips` is ZIP one scan line per block, the "Zip (1 scanline)" many compositing
  pipelines default to) and `exrBitDepth: half|float` (default `float`); `renderQueue.formats`
  lists them.
  PXR24 on float, B44 / B44A on half and DWAA / DWAB are lossy (in the tests every linear sample
  stays within 0.03 + 6 % of its value); B44 / B44A store 32-bit float uncompressed. Half rounds each sample to the nearest half float and holds it to ±65 504.
  **A render never writes one file twice either:** when two outputs of the job (two items, a
  `renderQueue.duplicate` copy, output modules, segments) name the same file, the whole render is
  refused before anything is written, naming both items. Sequences clash only on frames both
  write. A later item with Skip Existing Files leaves the earlier one's frames alone only when
  the exporter can check the final destination. Browser/memory sinks and storage-overflow renders still report collisions.
  Preflight compares every configured overflow destination, since available space can change during a render. Default
  names are numbered like footage collisions when another queue item writes them
  (`renderQueue.add`, `render.preRender`, `comp.saveFrameAs {queue}`, `file.createProxy`: a second
  `Main` renders to `Main_1.mp4`); a name you give is kept, and `renderQueue.duplicate` copies the
  output as it is, so change one with `renderQueue.setOutput` or turn it off.
* **Other files written to a path you give** follow the same footage rule, with no flag and no
  prompt: `comp.saveFrameAs` (also `…Psd`, `…Exr`), `file.exportLottie`, `file.saveCopy`,
  `file.saveCopyAsXml`, `file.collectFiles` (every copy and the collected project; nothing is
  written if one would land on a file the project reads), `file.exportTimeline` (and the movies it
  pre-renders), `essential.exportTemplate`, `anim.savePreset`, `view.exportGuides`,
  `shortcuts.export`, the control channel's `render.frame` / `ui.screenshot` with a `path`, the
  MCP `render_frame` tool and `effectcraft-cli render-frame --out`. Footage (every frame of a
  sequence), a proxy and the project file are refused with the reason and left untouched.
  `file.checkOutput {path}` says beforehand (`{blocked, source, reason}`). Not covered: Save /
  Save As / Increment and Save / auto-save (they write the project's own file), script `File`
  writes (a script may rewrite a data file it also imports), and files the app extracts for
  itself (template media, vector images).
* **Essential Graphics**: controls can be addressed by name (`essential.set {"layer":"#1",
  "control":"Title","value":"John Smith"}`); a command that targets an explicit `comp` runs even
  when the active comp would disable it (`essential.exportTemplate {"comp":"Lower Third", …}`).
  A template instance also has an identity (`instance`, a number) that the engine never gives to
  another instance in the process: `essential.importTemplate`, `layer.addItem`, `comp.info` (per
  layer) and `essential.instance` answer it, and `essential.set`, `essential.pushToComp`,
  `essential.revert` and `essential.instance` accept it in place of `comp` and `layer`. Composition
  and layer ids are given out again (after an undo, or in another project), so a script that keeps
  an instance across edits should keep this number. A call whose `instance` names an instance that
  is gone (a new, opened, reverted or closed project; an undo or history jump that removed it; its
  layer deleted) is refused with `instance N no longer exists: ...` and changes nothing; a redo or
  history jump that brings the same instance back makes the number valid again. Identities are not
  saved: a project that is opened gives its instances new ones. `instance` together with a `layer`
  that is another layer is refused.
  The CLI also renders an exported template directly:
  `effectcraft-cli render --template lt.ectemplate --values values.json --out 'title_[#####].png'`.
  `values.json` is an object such as `{"Title":"John Smith","Bar Color":"#00c080","Bar Opacity":50}`;
  names follow `essential.set`, including its case-insensitive matching. A Media Replacement
  control takes a footage file path (`{"Clip":"/in/clipB.mp4"}`, or `{"path": …}`), which is
  imported and set as the control's `item`. Values override one
  imported instance; the template file and its source controls keep their defaults. Omit
  `--values` to render those defaults, or use the same options with `render-frame` for a PNG.
  Values must fit in 1 MiB. Invalid JSON, unknown controls and invalid values fail before rendering.
  Template mode cannot be combined with `--project`, `--demo`, `--bridge`, `--queue` or `--comp`.
* **Swatches** (#3362; commands only, there is no panel yet): a **palette** is a named group of
  swatches with its own **themes** (`Light`, `Dark`, a sponsor's colours; the first is the base). A
  **swatch** is a named colour with its own colour space (`srgb` unless `space` says otherwise);
  `swatch.edit` with `theme` and `themeColor` gives it another colour in one theme, and a theme
  without one shows the swatch's own colour. `swatch.setTheme` shows a palette in one theme, and
  each palette switches on its own. A **link** ties a colour property (`swatch.link {layer, path,
  swatch}`) or a solid (`item`) to a swatch. After every edit the swatch's colour is written into
  the linked value in the same undo step (converted into the working space when the project is
  colour managed), so the renderer, scripts, Essential Graphics and exports all read an ordinary
  colour. Scripts see it as the property's `value`. **Writing unlinks:** `prop.set`, `setValue`,
  Solid Settings, a new keyframe or an expression on a linked colour drops the link and keeps what
  was written. A colour with keyframes or an expression can't be linked: remove them first. Animation presets keep colours, not
  links. **Deleting** a swatch (`swatch.delete`) or a
  palette (`swatch.deletePalette`) unlinks what used it and keeps the colour it showed;
  `swatch.delete {replaceWith}` links it to another swatch instead. Deleting a theme does not
  unlink: a palette that showed it goes back to its base, and what links to it follows. Deleting
  a base theme makes the next theme the base. Ids: `swatch.list`, `newPalette`, `editPalette`, `deletePalette`,
  `new`, `edit`, `delete`, `newTheme`, `editTheme`, `deleteTheme`, `setTheme`, `link`, `unlink`,
  `usage` (what links to a swatch) and `adopt` (links the colours and solids that already match a
  swatch, red, green, blue and alpha; `dryRun` only counts). Colours are `[r, g, b(, a)]` in 0 to
  1 (or beyond, for wide-gamut colours) or `#rrggbb` / `#rrggbbaa`. Import Project and template
  import merge the incoming swatches by key, then by palette, name and colours, rename a clash
  and report `merged`, `added`, `renamed` and `skipped` under `swatches`; template export carries
  the swatches its comps use. A project holds at most 10 000 swatches and 10 000 palettes, and a
  palette 256 themes.
* **History**: Levels of Undo defaults to 32 (`prefs.set {"key":"general.undoLevels","value":99}`);
  `history` lists branches and `history {"goto": id}` jumps between them. A state's id (`s` and
  hexadecimal digits) is never given to another state of the session, not after the history
  dropped the state (undo levels, Purge ▸ Undo) and not after New or Open Project; a state keeps
  its id across undo, redo and jumps, and ids do not carry over to a reopened project. When
  another controller may act on the same session, name the state you expect to leave:
  `undo {"expect": id}`, `redo {"expect": id}` and `history {"goto": …, "expect": id}` (engine
  commands `edit.undo`, `edit.redo`, `edit.history`, `edit.history.goto`) refuse with a bad-params
  error naming both ids, changing nothing, when `id` is not the current state. `steps` checks it
  once, against the state before the first step, and `undo` / `redo` run all their steps inside
  that one command (one `engine.execute`, also over the GUI bridge), so the guard covers the whole
  call: it either takes every step it can or refuses before the first; there is no partial result
  from a mismatch. Without enough history the steps stop early and the answer's `steps` counts
  those done. A wrong `expect` is refused even when there is nothing to undo or redo. An edit
  that folds into the previous step (the same `merge` key, as in a drag) adds no undo step but
  gives the current state a new id, so an id read before it is stale. A command that changes
  nothing (a value set to what it already is) records no undo step. `get_state` reports `dirty`
  (unsaved changes); it follows undo, so undoing back to the saved state clears it.
* **Unsaved changes**: commands run through MCP / `engine.execute` never ask to save. In the
  desktop app, `ui.menu.invoke` of a command that closes a modified project (`file.open`,
  `file.newProject`, `file.closeProject`, `file.revert`…) and the window's close button show the
  Save / Don't Save / Cancel prompt (`ui_click` on `dialog.unsaved.save` / `dontSave` / `cancel`;
  `dialog.unsaved.revert` for Revert); the control channel's `app.quit {"force": true}` skips it.

### Effect positions

Effect points, Puppet pins (`puppet.addPin`, `puppet.recordPin`), Paint, Liquify and Roto Brush
strokes, `effect.pickColor` and `effect.pickCryptomatte` are in **effect space**: layer pixels
from the top-left of the layer's effect bounds. For footage, solids and precomps that is the layer's own pixel grid. Shape
and text layers have comp-sized bounds centred on their content's origin, so in a `w` × `h` comp
the point `[w / 2, h / 2]` is that origin (a new effect's default point). `prop.get` / `prop.set`
read and write these values as they are.

### Motion tracking

Trackers live on the tracked layer (`Motion Trackers ▸ Tracker n ▸ Track Point n`) and are driven
with `track.*` commands. `track.analyze` runs in the background in the app (poll `track.status`);
pass `"wait": true` to block until it finishes, which is what the CLI and headless MCP want.

1. `execute_command {"command":"track.motion","params":{"layer":"clip.mov"}}` creates a Transform
   tracker (Motion Target: the layer above). Use `track.stabilize` for Stabilize, or `track.new` with
   `kind` `transform|stabilize|affine|perspective|raw` and `rotation`/`scale`.
2. `execute_command {"command":"track.setPoint","params":{"point":1,"center":[812,440],"featureSize":[40,40],"searchSize":[96,96]}}`
3. `execute_command {"command":"track.analyze","params":{"direction":"forward","wait":true}}` keys Feature
   Center, Confidence and Attach Point on every frame from the current time to the layer's end.
4. `execute_command {"command":"track.apply","params":{"dimensions":"xy"}}` keys the target's Position
   (and Rotation/Scale), the layer's own Anchor Point and Position for Stabilize, or a Corner Pin
   effect for `affine`/`perspective` tracks. `track.options` sets the channel, blur/enhance,
   adapt-feature and "If Confidence is Below" behaviour; `track.status` reports the track points.

```sh
effectcraft-cli run clip.ecproj track.motion '{"layer":"#2"}' \
  track.setPoint '{"point":1,"center":[812,440]}' \
  track.analyze '{"wait":true}' track.apply '{}' --save
```

### Mask tracking and Mask Interpolation

`track.mask` follows the pixels inside a mask and keys its Mask Path on every frame (vertices and
tangents move with the fitted motion). `method` is `position`, `positionScale`,
`positionScaleRotation` (the default, also kept as the Tracker panel's Method), `positionScaleRotationSkew`,
`perspective`, `faceOutline` (Face Tracking (Outline Only): the mask, drawn around a face, becomes
the face outline on every frame) or `faceDetailed` (Face Tracking (Detailed Features): also keys a
Face Track Points effect with one point per landmark — eyebrows, eyes, pupils, nose tip,
nostrils, mouth corners and lips, chin, jaw); `direction` is `forward|backward|frameForward|frameBackward` from the current
time (or `start` / `end` in seconds). Like `track.analyze` it runs in the background in the app
(progress in `track.status` under `mask`, `track.stop` cancels and keeps what was tracked) and is
one undo step; `"wait": true` blocks. `track.extractFaceMeasurements {layer?}` (Extract & Copy Face
Measurements) keys a Face Measurements effect from the Face Track Points (head position, scale and
orientation X/Y/Z, eye openness, eyebrow distance from eye, mouth openness, width and offset), puts
those keys on the keyframe clipboard and returns them per frame plus a tab-separated `clipboard`
text.

Face tracking's trained model works like Roto Brush's (below): `face.models` lists the built-in
tracker and MediaPipe Face Landmarker with its authors and licence; `face.model.download {id}` /
`face.model.install {path, id?}` install it (verified); `face.model.select {id:
classical|mediapipe-face}` chooses it; `face.model.remove {id}` deletes it. Downloads and loading
run in the background; `"wait": true` waits for the requested operation (or returns its error).
Download/install do not change the selected model. After installing, use
`face.model.select {id, wait:true}` to select and load it before tracking. `track.mask` with a
face method returns `faceModel`, the engine it tries first (the classical one when the model finds
no face in the mask).

```sh
effectcraft-cli run clip.ecproj face.model.download '{"id":"mediapipe-face","wait":true}' face.model.select '{"id":"mediapipe-face","wait":true}' \
  track.mask '{"layer":"#1","mask":1,"method":"faceDetailed","direction":"forward","wait":true}' --save
```

`mask.interpolate` (Window ▸ Mask Interpolation ▸ Apply) adds in-between Mask Path keys between
each pair of selected Mask Path keys (or the existing keys at `times`, in seconds), giving both
ends the same vertex count with a matched correspondence. Options: `keyframeRate` (number or
`"auto"` = the comp rate), `keyframeFields`, `linearVertexPaths`, `bendingResistance`, `quality`,
`addVertices` (number or `false`) with `addVerticesUnit` `pixels|total|percent`, `matchingMethod`
`auto|curve|polyline`, `oneToOne`, `firstVerticesMatch`. `mask.interpolationOptions` sets the
panel's defaults.

```sh
effectcraft-cli exec track.mask '{"layer":"#2","mask":1,"method":"perspective","wait":true}' clip.ecproj --save
effectcraft-cli exec mask.interpolate '{"layer":"#2","mask":"Mask 1","times":[0,2],"addVertices":10}' clip.ecproj --save --json
```

### Warp Stabilizer

Effect ▸ Distort ▸ Warp Stabilizer (`effect.apply {"effect":"Warp Stabilizer"}`), Animation ▸ Warp
Stabilizer VFX and the Tracker panel's button (`track.warpStabilizer`, which applies the effect and
starts analysing) stabilize a layer. `warp.analyze {layer?, effect?, wait?}` analyses every frame
between the layer's In and Out points in the background ("Analyzing in background (step 1 of 2)",
then "Stabilizing..."; `warp.status` reports `progress`, `banner`, whether the effect is
`analyzed`, and the current frame's `warp` matrix, `autoScale` and `crop`); `warp.cancel` stops it
without writing anything. The analysis is stored in the effect (saved with the project) and is
one undo step; trimming, slipping, time-remapping or replacing the layer's source, editing its
masks, the effects above the Warp Stabilizer or, on a precomp layer, the precomp's contents
clears it and the app re-analyses automatically (headless: run `warp.analyze` again). Settings are ordinary
properties under the instance's groups, e.g. `effects/#1/stabilization/result` (0 Smooth Motion,
1 No Motion), `effects/#1/stabilization/smoothness`, `effects/#1/stabilization/method`,
`effects/#1/borders/framing` (0 Stabilize Only … 3 Stabilize, Synthesize Edges),
`effects/#1/borders/autoScale/maximumScale`, `effects/#1/advanced/showTrackPoints`. Method 3
(Subspace Warp, the default) bends a mesh per frame to the smoothed feature trajectories, so
scenes with depth stabilise where one perspective transform cannot;
`effects/#1/advanced/rollingShutterRipple` (0 Automatic Reduction, 1 Enhanced Reduction: a finer,
softer mesh) tunes it.

```sh
effectcraft-cli run shaky.ecproj track.warpStabilizer '{"layer":"#1","wait":true}' \
  prop.set '{"layer":"#1","path":"effects/#1/stabilization/result","value":1}' --save
effectcraft-cli exec warp.analyze '{"layer":"#1","wait":true}' shaky.ecproj --save --json
effectcraft-cli exec warp.status '{"layer":"#1"}' shaky.ecproj --json
```

### 3D Camera Tracker

Animation ▸ Track Camera and the Tracker panel's button (`track.camera {layer?, shotType?:
fixed|variable|specify, aov?, solveMethod?: auto|typical|flat|tripod, detailed?, lensDistortion?,
undistort?, wait?}`) apply
Effect ▸ Perspective ▸ 3D Camera Tracker (or reuse the layer's) and analyse it in the background:
"Analyzing in background (step 1 of 2)" tracks features, "Solving camera" solves.
`camera.analyze {layer?, effect?, wait?}` re-runs it, `camera.cancel` stops it without writing
anything. `camera.solveStatus` reports `progress`/`banner`, `analyzed`, `solved` (every frame
solved), `partial` with `solvedFrames` of `frames` (the camera is interpolated on the other frames,
and `camera.exportBlender` refuses such a solve), `methodUsed`,
`averageError` (pixels), `focalLength`, `horizontalAngleOfView`, the current frame's `camera`
(position, orientation, zoom), `groundPlane` and the solved `lensDistortion` (`k1`, `k2`, normalised by
half the frame diagonal) when Solve Lens Distortion (`effects/#1/advanced/lensDistortion`, also on
with Detailed Analysis) is on; `effects/#1/advanced/undistort` renders the footage undistorted so
the solved camera's 3D layers line up. `camera.points {time?}` lists the solved points
visible now with their `id`, `comp` position, `depth`, `world` position and `error`.

Select points with `camera.selectPoints {points, add?, toggle?}` (the viewer's click / Shift-click /
marquee), then the right-click menu's commands: `camera.setGroundPlane {points?}` (Set Ground Plane
and Origin), `camera.createFromSolve {kind: text|solid|null|shadowCatcher, points? | target:
{center, normal, size?}, multiple?}` (Create Text / Solid / Null / Shadow Catcher, Camera and Light,
Create Multiple …), `camera.deletePoints {points?, wait?}` (re-solves; with Auto-delete Points
Across Time the same feature's other tracks go too) and `camera.create` (the Create Camera button).
Each edit is one undo step; the first create adds the one-node "3D Tracker Camera" keyed on every frame.

`camera.exportBlender {path: ".py", layer?, effect?, sensorWidth?: 36, unitScale?: 0.01,
startFrame?: 1, includePoints?: true}` exports the solve as an executable Blender scene script:
baked camera/lens/focus, synced video background, points and ground. See
[Blender camera export](blender-camera-export.md) for framing, assumptions and limitations.
Changing the layer's frames, masks, the effects above the tracker or a precomp's contents
clears the analysis; changing `effects/#1/shotType`,
`effects/#1/horizontalAngleOfView`, `effects/#1/advanced/solveMethod` re-solves the stored tracks.

```sh
effectcraft-cli run shot.ecproj track.camera '{"layer":"#1","wait":true}' \
  camera.points '{}' --json
effectcraft-cli run shot.ecproj camera.createFromSolve '{"kind":"solid","points":[12,40,77]}' --save
```

### Roto Brush & Refine Edge

The Roto Brush tool (Alt+W cycles Roto Brush / Refine Edge) paints in the Layer panel; agents use
`roto.stroke {layer, kind: fg|bg|refine|refineErase, points: [[x, y], …], frame?, radius?}`
(effect space, layer frames). The first foreground stroke applies the Roto Brush & Refine Edge
effect and sets the base frame with a span of 20 frames each side. `roto.propagate {layer,
direction?: forward|backward|both, to?, wait?}` segments the span (in the background unless
`wait`); strokes on any other frame correct it and propagation restarts from there.
`roto.span {start?, end?}`, `roto.freeze {wait?}` / `roto.unfreeze`, `roto.clearStrokes {frame?,
kind?}`, `roto.cancel` and `roto.options {diameter?, refineDiameter?, view?: alphaBoundary|alpha|
alphaOverlay|none}` complete the set; every edit is one undo step. If trimming the layer or
shortening the comp leaves strokes outside the layer, `roto.span` returns an error without
changing the strokes: restore the timing or remove those strokes with `roto.clearStrokes` first.
`roto.status {layer, frame?,
matte?, compute?, compareTo?}` reports the base frame, span, computed and stroked frames, frozen
state, job progress and, for a frame, the matte's area, centroid, RLE matte and IoU against a
reference. Matte settings are ordinary properties (`effects/#1/rotoBrushMatte/searchRadius`,
`effects/#1/refineEdgeMatte/decontaminateEdgeColors`, …).

Trained model (Roto Brush 2.0 / 3.0):
- `roto.models` lists the built-in engine and every registered model, with its authors,
  licence, size, app download URL (empty for install-only models), checkpoint `source` and `sourceFile`,
  SHA-256 and whether it is installed, selected and active.
- `roto.model.download {id}` fetches and verifies weights when the registry provides an app download URL;
  `roto.model.install {path, id?}` installs a file you already have. SAM 2 is Install from File only until
  a storytold-controlled mirror is available; its size and SHA-256 are verified before installation.
- `roto.model.select {id: classical|mobilesam|sam2.1-hiera-tiny|sam2.1-hiera-small|sam2.1-hiera-base-plus|sam2.1-hiera-large}` chooses which one Roto Brush uses (SAM 2 also tracks the object through the clip, see [roto-brush-sam2.md](roto-brush-sam2.md); `roto.status` then reports `source` and per-frame `tracker.frames` with `confidence` and `occluded`). Loading runs
  in the background. `"wait": true` waits for the requested operation; download/install load the model
  only if it is already selected. They do not activate an unselected model: after installation, use
  `roto.model.select {id, wait:true}` to select and load it. Unrelated model work can return a retryable
  busy error rather than reporting that a waiting selection has finished.
- `roto.propagate` never falls back to the classic engine silently: a chosen model that is not installed, or failed
  to load, is an error, and without `"wait": true` so is a model still loading. `roto.status` reports `model`
  (`selected`, `installed`, `active`, `loading`, `error`) and a `notice` while the chosen model is not the one in use.
  Tracked frames are saved in the project with the instance (`tracker.saved` names their model): they apply while the
  strokes and span are unchanged, whichever model Settings choose (`notice` says when that differs), and a new
  Propagate replaces them.
- `roto.model.remove {id}` deletes the installed weights.
- The `version` property (`effects/#1/version`: 0 = 1.0, 1 = 2.0, 2 = 3.0) picks between the
  classic engine (1.0) and the chosen model (2.0, 3.0).

```sh
effectcraft-cli run clip.ecproj roto.model.install '{"path":"mobile_sam.pt"}' roto.model.select '{"id":"mobilesam","wait":true}' \
  roto.stroke '{"layer":"#1","points":[[300,200],[360,230]],"radius":10}' roto.propagate '{"layer":"#1","wait":true}' --save
```

```sh
effectcraft-cli run clip.ecproj roto.stroke '{"layer":"#1","points":[[300,200],[360,230]],"radius":10}' \
  roto.stroke '{"layer":"#1","kind":"bg","points":[[40,40],[600,40]],"radius":12}' \
  roto.propagate '{"layer":"#1","wait":true}' roto.freeze '{"layer":"#1","wait":true}' --save
```

### Object Matte

The Object Matte tool (third in the Alt+W slot) works in the Composition viewer: click an object,
or drag a box around it; Shift adds another Object Matte instead of re-prompting the layer's.
Agents use `objectMatte.apply {layer, point: [x, y], box?: [x0, y0, x1, y1], frame?, track?,
before?, after?, effect?}` (layer pixels, layer frames; `effect` re-prompts that instance), one
undo step each. With a trained model installed (Settings ▸ Roto Brush) the box is the model's box
prompt. `objectMatte.propagate {layer, effect?, direction?, wait?}` tracks the matte over the
frames around the reference frame in the background (`roto.cancel` stops it; edits to the prompt
or the layer's frames queue it again), `objectMatte.freeze {wait?}` / `objectMatte.unfreeze`
store or drop the final mattes, and `objectMatte.status {layer, effect?}` reports the job's
progress, the frozen state, the tracked frames and which are computed. With the disk cache on (Settings ▸
Media & Disk Cache), computed Object Matte and Roto Brush segmentations are also kept there, keyed
by what they are made of, so reopening a project reuses them.

```sh
effectcraft-cli run clip.ecproj objectMatte.apply '{"layer":"#1","point":[320,200],"box":[250,120,400,300]}' \
  objectMatte.propagate '{"layer":"#1","wait":true}' objectMatte.freeze '{"layer":"#1","wait":true}' --save
```

### Text: styles and editing

Source Text holds character style runs and per-paragraph settings. CR (`\r`), LF (`\n`) and
CRLF (`\r\n`) each make a paragraph break; the original string and character indices are
preserved. This also applies to scripted `TextDocument` values and `sourceRectAtTime()` bounds.
`layer.setText` changes the whole layer, or only characters `range: [start, end]` (character
indices): character attributes
(`font`, `size`, `fill`, `tracking`, `kerning: metrics|optical|<1/1000 em>`, `tsume`,
`baseline: superscript|subscript`, `allCaps`…) split the text into runs; paragraph attributes
(`justify`, `indentLeft`, `indentFirst`, `spaceBefore`, `direction`, `composer`,
`hangingPunctuation`…) apply to the paragraphs the range touches. Editing mirrors the Type tool:

1. `layer.newText {"text":"", "box":[100,100,600,300], "edit":true}` makes paragraph text and
   starts editing (`position` instead of `box` makes point text; `vertical: true` vertical type).
2. `text.insert {"text":"Hello world"}` types at the caret (replacing the selection);
   `text.setSelection {"start":6,"end":11}` selects "world"; `text.moveCaret {"to":"wordLeft",
   "extend":true}` moves like the arrow keys; `text.delete {"word":true}` is Alt+Backspace;
   `text.deleteSurrounding {"before":1,"after":2,"bytes":true}` deletes the characters around the
   selection without deleting it (what an input method's replacement asks for: the selection stays
   for the commit that follows; a byte count ending inside a character leaves that character).
   With `comp` and `layer`, `text.insert`, `text.delete`, `text.fontFeatures` and the two
   `edit.pasteText…` commands work on a text layer of a composition that is not active, without
   starting an editor there: with no `range`, `text.insert` adds at the end of the text and
   `text.delete` deletes backward from it. The selection and caret exist only in the active
   composition, so `text.edit`, `text.setSelection`, `text.moveCaret` and `text.deleteSurrounding`
   refuse a `comp` that is not active; `comp.open` it first.
3. `layer.setText {"range":[6,11], "size":40, "fill":"#ff5500"}` styles the selection (the
   Character panel does the same); with an empty range it sets the style the next typed text takes.
4. `edit.copy`, `edit.paste`, `edit.pasteTextMatchFormatting` and `edit.pasteTextFormattingOnly`
   work on the selected text (`edit.pasteTextFormattingOnly` with a `layer` other than the edited
   one formats all of that layer's text instead); `text.endEdit` commits (an empty Type-tool layer is kept, as After Effects does).

Fonts: `text.fonts` (MCP `list_fonts`) lists every family a text layer can use, bundled and installed, with its
styles, origin (`bundled`, `system`, `user`), `variable` (it has variation axes) and own-language name
(`{"query":"gothic"}` filters by name, `{"variable":true}` keeps only variable fonts, like the font
menu's Variable Fonts filter; `{"rescan":true}` first picks up fonts installed since launch). Pass a listed `family` and
one of its `styles` to `layer.setText {"font", "style"}`. A variable font's named instances (`Light` …
`Black`) are styles of its family; a style or an instance's PostScript name (`"font": "Figtree-Black"`)
sets the instance's axis values, and `variations` set on the text override them axis by axis.
`text.fontFeatures` says which OpenType options a font draws with its own glyphs.
A tool with its own font library can hand it over without installing it: folders listed in
`EFFECTCRAFT_FONT_DIRS` (a path list, `:`-separated, `;` on Windows) are scanned like the system font folders.
On Linux and the BSDs the system font folders are `/usr/share/fonts`, `/usr/local/share/fonts`,
`~/.local/share/fonts`, `~/.fonts`, `$XDG_DATA_HOME/fonts`, `fonts` in each `$XDG_DATA_DIRS` folder,
every `<dir>` the fontconfig configuration names (`/etc/fonts/fonts.conf` with its includes,
`~/.config/fontconfig/fonts.conf`) and, in the Flatpak, the host's fonts under `/run/host`. The
Flatpak can't see other folders; grant one with
`flatpak override --user --filesystem=<dir>:ro --env=EFFECTCRAFT_FONT_DIRS=<dir> ai.storyteller.effectcraft`.

In expressions, `text.sourceText.style` / `getStyleAt(i, t)` read styles and the setters
(`setFontSize(v, start?, count?)`, `setFillColor`, `setText`, `setJustification`…) return a
styled document.

### Scripts and ScriptUI windows

Scripts that build ScriptUI windows publish them to the session; agents drive them like a user:

1. `scriptui.list` → `[{window, title, kind: dialog|palette|window|panel, script, modal, size}]`.
2. `scriptui.get {"window": id}` → the control tree (`type`, `name`, `text`, `value`, `checked`,
   `items`, `selection`, laid-out `bounds`, `handlers`…).
3. `scriptui.click {"widget": "ok"}` presses a button / toggles a checkbox / picks a radio button or
   tab; `scriptui.set {"widget": "#4", "value": "Shot_"}` types into edit text, moves a slider or
   picks a list item (index or text); `scriptui.close {"result": 2}` closes. Controls are addressed
   by id, `#id`, `properties.name` or text; `window` can be omitted when one window is open.
   `scriptui.mouse {"widget": "pad", "type": "mousedown", "x": 10, "y": 20}` sends a mouse event
   (`mousedown`, `mouseup`, `mousemove`, `mouseover`, `mouseout`, `click`; `x`/`y` relative to the
   control, `button`, `detail`, `shiftKey`…) to the script's `addEventListener` listeners. Each
   returns the handler run's `{ok, output, error}`.

A dialog's `show()` waits for the user: the `script.run` / `file.runScript` reply carries
`"waiting": true`, and the script continues (its final output arrives in the reply of the click
that closes the dialog). A script's file dialog (`File.openDialog`, `File.saveDialog`,
`Folder.selectDialog`, `openDlg` / `saveDlg` / `selectDlg`, as a Browse… button calls them) waits
the same way in the app, which shows it. `scriptui.fileDialogs` lists the dialogs scripts wait on
(`{id, host, kind: open|save|folder, prompt, exts, label, any, many, start, shown}`; `shown`: the
app has shown it) and `scriptui.fileDialog {"id": …, "paths": […]}` (or `null`: cancelled) answers
one. On Windows the system dialog blocks the app's window until a person closes it, so an agent
can't answer it there; on macOS and Linux it doesn't block. The script's windows refuse events
meanwhile, except `scriptui.close`, which cancels the file dialog first. Without the app (headless
runs), in the Script Console and in Shutdown scripts these return `null` at once. File ▸ Scripts: `file.scripts.list`, `file.runScript {"name": …}`,
`file.installScript` / `file.installScriptUIPanel {"path": …}`, `window.scriptPanel {"name": …}`,
`window.restoreScriptPanels` (the panels open when the app last quit), `file.runStartupScripts` and
`file.runShutdownScripts` (the scripts in `Scripts/Startup` and `Scripts/Shutdown`; the second closes
the project first). Scripts' `app.settings`:
`script.settings.get {"section": …, "key": …}` and `script.settings.save {…, "value": …}`.
Extension points and the bundled extensions: [plugins.md](plugins.md); publishing an effect plug-in
in the Plug-in Library: [publishing-plugins.md](publishing-plugins.md).

### Timeline: layer order, properties and shortcuts

* `layer.arrange {"layers": [...], "above": "Layer Name"}` moves layers to just above another
  one (what dragging Timeline rows does: the selected layers move together, one undo step);
  `to: front|forward|backward|back` and `index` still work.
* The reveal shortcuts are UI commands (`ui.menu.invoke` or the keys themselves): A Anchor Point,
  P Position, S Scale, R Rotation, T Opacity, M Mask Path, F Mask Feather, E Effects, L Audio
  Levels, U keyframed properties; pressed twice quickly AA Material Options, PP paint / Roto
  Brush / Puppet, SS selected properties, RR Time Remap, TT Mask Opacity, MM all mask
  properties, FF missing effects, EE Expressions, LL Waveform, UU everything changed from its
  default. Shift+key adds or removes a set; the same key again hides it; Ctrl/Cmd+` twirls the
  selected layers open or closed. With no layer selected they apply to every layer.
* A row control clicked on one of several selected layers applies to every selected layer, as in
  After Effects: the A/V switches (video, audio, solo, lock), the Switches column (shy, collapse,
  quality, fx, frame blending, motion blur, adjustment, 3D), the label swatch and the Modes column
  (blending mode, Preserve Transparency), one undo step, with the layers the switch doesn't apply
  to left out. A control on an unselected row changes that layer alone; Alt-clicking an A/V feature
  still sets the selected layers apart from the rest.
* `keys.toggleTransform {"layers"?: [...], "prop": "position"}` (Alt+Shift+A/P/S/R/T) adds or
  removes a keyframe at the current time on that Transform property of each layer, in one undo
  step (separated X/Y/Z Position; Orientation and X/Y/Z Rotation on 3D layers).
* Rename a layer with Enter (or double-click a name): the whole name is selected, Enter or a
  click elsewhere commits, Escape cancels; `layer.rename {layer, name}` does it directly.
  A text layer's name follows its text until it is renamed; renaming it to an empty name makes
  it follow the text again (After Effects). `layer.setText` and typing on canvas rename a text
  layer whose name still follows its text; `layer.newText {name}` and a name set by
  `layer.settings` or a script's `layer.name = …` (which runs `layer.rename`) stay, and an empty
  `layer.settings` name follows the text again too.
* Ctrl/Cmd-click on the current-time display (Timeline or Composition panel) toggles the Time
  Display Style between Timecode and Frames: `file.projectSettings {"timeDisplay": "frames"}`.
* `prop.pickWhip {layer, prop, target: {layer, prop, dimension?}}` links a property as its
  expression pick whip does; `dimension` picks one of the target's values (`position[0]`), as a
  drop on that value field does. `byIndex: true` (an Alt pick whip: Alt held as it drops) refers
  to an effect's properties by their index, `effect("Color Control")(1)`: it still reads a
  renamed property, but another one if properties are reordered.
* Every property row has a property pick whip in the Parent & Link column
  (`timeline.prop.<uid>.propertyPickWhip`; the expression row's is `timeline.prop.<uid>.pickWhip`).
  Dragged onto another property's name or value, in the Timeline or Effect Controls
  (`effectControls.prop.<uid>.value[.<d>]`), it runs `prop.pickWhip`: the reference replaces the
  property's expression, or is added as one, and the expression is enabled.
* Parent and Track Matte for several layers: on a selected layer's row, the Timeline's Parent
  menu and pick whip (`timeline.layer.<id>.parent`, `timeline.layer.<id>.pickWhip`) and its Track
  Matte menu and pick whip (`timeline.layer.<id>.trackMatte`,
  `timeline.layer.<id>.trackMattePickWhip`) set every selected layer's (on an unselected row,
  that layer's), in one undo step. Directly: `layer.setParent {layers, parent}` and
  `layer.setTrackMatte {layers, matte, kind}`, where `kind: "preserve"` keeps each layer's
  own matte mode.
* A property's menu (right-click its name; entries `timeline.prop.<uid>.menu.<entry>`): Reset
  (`prop.reset`: no expression, and the property's default value, an effect parameter's or a
  Transform property's; an animated property keeps its keyframes and gets the default as a
  keyframe at the current time), Edit Value… (`prop.set {layer, prop}` without `value`
  opens the value dialog), Separate Dimensions (Position: `prop.separateDimensions {layer,
  value}`), Add / Remove Expression (`prop.setExpression {layer, prop}`) and Add Property to
  Essential Graphics (`essential.addProperty`).

### History, puppet recording, plug-ins

* `edit.history.list` lists every undo state as a tree (undoing then editing keeps the undone
  states as a branch); `edit.history.goto {"index": n}` (or `id`, or `steps`) jumps to any of
  them. MCP: the `history` tool. A listed id names that state for the whole session; `edit.undo`,
  `edit.redo`, `edit.history` and `edit.history.goto` take an optional `expect` (the id of the
  state the caller thinks is current) and refuse, changing nothing, when it is not.
* `puppet.recordPin {"layer": "#1", "pin": "Puppet Pin 1", "samples": [[t, x, y]…]}` records a
  drag (t = seconds since it began, effect space) into Position keys at the comp frame rate from the
  current time; `puppet.recordOptions {speed, smoothing, useDraftDeformation, showMesh}`.
* `puppet.selectPins {"layer": "#1", "pins": ["Puppet Pin 1"], "add"?, "toggle"?}` selects pins
  like the viewer's click / Shift-click (`pins: []` deselects); Edit ▸ Clear (Delete) then removes
  the selected pins, not their layer (`puppet.removePin {pins?}`). Advanced and Bend pins turn by
  their ring and scale by its square in the viewer (Shift: 15° / 5 % steps; automation ids
  `viewer.puppetPin.<uid>.rotate` / `.scale`), or `puppet.setPin {rotation, scale}`. A drag
  outside the art (or Alt-drag) marquee-selects pins; Edit ▸ Select All with a pin selected selects
  every pin of that kind; `puppet.recordPin {..., "pins": [...]}` records several pins moving
  together (⌘/Ctrl-drag one of several selected pins).
* Rigging pins: `paths.pointsFollowNulls {"layer": "#1", "pins"?: [...]}` gives each Position /
  Advanced pin a null that drives it (parent the nulls to each other to build limbs);
  `paths.nullsFollowPoints {..., "pins": [...]}` makes nulls that ride on pins (parent props to
  them). Without `pins` they use the selected pins, or every pin of a layer with no path.
* Follow-through (hair, cloth, tails): `puppet.follow {"leader": "Puppet Pin 1", "pins": [...],
  "delay": 0.1, "amount": 100, "cascade": true}` makes the pins trail the leader's motion (the
  k-th nearest by k × delay with `cascade`) through Position expressions; without `leader` /
  `pins` the first selected pin leads the other selected pins.
* `effect.plugins.load {"path": "x.wasm"}` / `effect.plugins.list`: WebAssembly effect plug-ins
  ([plugins.md](plugins.md)), then `effect.apply` by id like a built-in.

## CLI

Each invocation runs a headless engine with no window. It opens the demo project unless you pass
`--project F.ecproj`, a positional `*.ecproj` or `--empty`. Add `--json` for one compact JSON document
on stdout. Errors print `{"error": ...}` and exit with status 1; usage errors, such as an unknown
option, exit with status 2 before anything runs.

For a local `render`, `render-frame` or `bench` with `--gpu`, set `CRAFT_GPU_TRACE_MS=500` to
sample image transfers every half second. The interval in milliseconds is clamped to 50 to 60000.
Each sample is a `CRAFT_GPU ` prefix followed by JSON on stderr. The last sample has `final: true`.
Stdout and `--json` output stay unchanged.

`gpuTransfers` reports cumulative totals across compositor contexts in this CLI process.
`uploadedBytes` counts RGBA32F images submitted by the compositor's image uploader.
`readbackBytes` counts successful texture and packed YUV420 reads. `readbackByFormat`
partitions that payload. `readbackPaddingBytes` and `readbackFailures` are separate.
`syncReadbackNs` and `asyncReadbackNs` sum elapsed time from requesting the map until the
packed rows are available, including queue waits. Concurrent requests can overlap.
These counters exclude non-image buffers and pending requests. GPU execution time
and physical bus traffic require separate measurements.

```sh
effectcraft-cli info --json
effectcraft-cli commands --filter keys
effectcraft-cli exec --list --schemas --json                     # every command with its params JSON Schema
effectcraft-cli exec comp.new --params '{"name":"Main","width":1280,"height":720}' --empty --save-as main.ecproj
effectcraft-cli exec layer.newSolid '{"color":"#3366ff"}' main.ecproj --save
effectcraft-cli props Main '#1' --project main.ecproj           # flat property list with paths
effectcraft-cli set Main '#1' transform/opacity 40 main.ecproj --save
effectcraft-cli set Main '#1' transform/position '[100,360]' --time 0 main.ecproj --save
effectcraft-cli get Main '#1' transform/position --time 0.5 main.ecproj --json
effectcraft-cli run main.ecproj comp.open '{"comp":"Main"}' time.set '{"time":1}' --json
effectcraft-cli render-frame main.ecproj --time 1 --max-side 640 --out f.png --json
effectcraft-cli exec layer.newNull --bridge 9877                 # same commands, against the live app
effectcraft-cli exec file.exportLottie '{"comp":"Main","path":"main.json","includeExpressions":true}' main.ecproj --json
effectcraft-cli exec file.importLottie '{"path":"anim.json"}' main.ecproj --save
effectcraft-cli render main.ecproj --comp Main --out main.mov --format prores --progress   # progress lines on stderr for a program that reads them
effectcraft-cli render main.ecproj --comp Main --out 'main_[#####].exr' --exr-compression piz --exr-depth half   # half-float PIZ OpenEXR frames
EFFECTCRAFT_HELPERS=1 effectcraft-cli render main.ecproj --comp Main --out main.mov   # starts the external effect helpers first
effectcraft-cli render main.ecproj --comp Main --out main.mov --allow-missing-effects   # renders although an effect is not installed
```

Runs that save over the project they opened (`--save`, or `--save-as` the same file) take turns, so
parallel scripts don't lose edits. Each holds an OS lock on `.<name>.lock` next to the project from
before it reads the file until it exits; the next one says so on stderr, waits, and then edits what
the first one saved. A crash releases the lock, and the empty file left behind is harmless. Only these
CLI runs take the lock: the desktop app, `mcp`, and a `file.save` step in a run without `--save`
don't. OS locks can also be unreliable over network shares and synced folders. If the lock can't be
taken, the run warns on stderr and saves anyway.

`render` exits 1 when a queued composition, or a composition nested in it, uses an enabled effect that is
not installed, naming it, instead of leaving it out of the picture. Effects that are turned off, on layers whose
Effects switch is off (after the render item's Effects setting, All On or All Off, is applied), or on layers that are
never inside their composition's time are not reported, and neither are effects in compositions that are not
rendered. Effects from an external effect helper need `EFFECTCRAFT_HELPERS=1` so the helpers are started first
(`docs/external-helpers.md`). An effect that an After Effects import could not convert counts as not installed when the
import kept it as a placeholder. `render` needs `--allow-missing-effects` only when it reports such a placeholder (one
in an unrendered composition does not); an effect the import did not keep at all (see the import report) is not
reported by `render`. `--allow-missing-effects` renders anyway and warns on stderr.
Only `render` checks this; `render-frame`, `exec renderQueue.render` and `mcp` do not.

A long `run` doesn't fit on a command line (Windows caps it at 32 767 characters, Linux one
argument at 128 KiB). `run --args-file F` reads the same `<id> <json>` arguments one per line;
`run --commands FILE` reads steps as a JSON array of `{"command": ID, "params": {…}}` objects, or one
such object per line (JSON Lines), and `--commands -` reads them from standard input. `--commands`
may be repeated; its steps run after the positional pairs and `--args-file`. A malformed step is a
usage error naming its index (from 0, as in the results) before anything runs, and the error of a step
that fails ends with `(step N)`:

```sh
effectcraft-cli run --commands steps.json --empty --save-as main.ecproj
generate-steps | effectcraft-cli run main.ecproj --commands - --save --json
```

Scripts written against After Effects' documented scripting API run with `script`:

```sh
effectcraft-cli script build.jsx --save-as main.ecproj     # empty project unless one is given
effectcraft-cli script --eval 'app.project.item(1).numLayers' main.ecproj --json
effectcraft-cli script tweak.jsx --bridge 9877              # against the live app
```

`writeLn`/`$.writeln`/`alert` output is printed, then the value of the last expression. A script
error exits with status 1 and `file:line:col: message`. Scripts may read files only in the
project's folder and what the user picks in the script's own file dialogs, and may not write
files or use the network unless the user turns on Preferences ▸ Scripting & Expressions ▸ Allow
Scripts to Write Files and Access Network.

`file.exportLottie` returns `{path, bytes, warnings}`: the warnings list every feature Lottie
cannot express (most effects, cameras and lights, layer styles, audio, video footage…), so an
agent can check what a player will not show. A `.lottie` path writes a dotLottie archive.
`file.importLottie` returns `{comp, items, warnings}` and opens the new composition.

`file.importAep {path, allowLosses?, dryRun?, applySettings?}` imports an After Effects project (`.aep` or `.aepx`) into a folder named after the file and returns `{folder, comps, items, report}`. The report counts what arrived and lists, per category, what did not (effects outside the importer's table, undecoded text or style settings, simplified keyframes…); without `allowLosses` an import that would lose anything is refused and changes nothing, and `dryRun` returns just the report ([aep-import.md](aep-import.md)).

`file.exportAep {path, allowLosses?, dryRun?}` writes the project as an After Effects project and returns `{path, bytes, report}`. The report counts what was written and lists, per category, what was not; without `allowLosses` an export that would lose anything is refused and writes nothing, and `dryRun` returns just the report ([aep-export.md](aep-export.md)).

Premiere Pro interop goes through timeline interchange (MCP: the `execute_command` tool; control channel: `engine.execute`
with the same ids):

```sh
effectcraft-cli exec file.importTimeline '{"path":"edit.xml"}' main.ecproj --save      # FCP7 XML / .fcpxml / .otio / .edl / .aaf / .omf
effectcraft-cli exec file.exportTimeline '{"comp":"Main","path":"Main.xml"}' main.ecproj --json
effectcraft-cli exec file.exportTimeline '{"comp":"Main","path":"Main.otio","prerender":"none"}' main.ecproj
```

`file.importTimeline` returns `{format, folder, comps, allComps, items, missing, warnings}`
(`missing` lists media imported as placeholders). `file.exportTimeline` writes Final Cut Pro XML
(`.xml`, which Premiere Pro opens with File ▸ Import) unless `format` or the extension says
`fcpxml`, `otio`, `edl`, `aaf` or `omf`; `prerender` (`unsupported` by default, `all`, `none`) controls which
layers are rendered to ProRes 4444 movies next to the document. OMF is audio-only and
skips all picture pre-renders. For video formats, by default a nested composition
with Essential Properties overrides needs its own movie if video is enabled and it
overlaps the exported interval through at least one visible instance. If every parent clip
trims it out or has video off, its sound can still export without a movie.
A nested composition that preserves its frame rate shows only its own frame samples.
Each editable movie covers the layer’s in–out span within its composition, including
frames outside the parent trims. Extending the clip cannot recover frames beyond the
composition bounds. When `hasTrimmedMedia` is true, check the entire movie before
sharing it. The completion message also flags those extra frames.
If it cannot be rendered, export fails. With `prerender: "none"`, the timeline uses the master values and reports a warning.
On desktop, each pre-render gets a fresh `EffectCraft-Media-*` folder beside the
timeline. Move those folders with the document. Older exports can also have loose movies
beside the timeline. Formats with absolute paths may require you to relink the movies.
On success, `prerendered` lists the movies for this export. A failed or cancelled
export can leave unpublished movies in these folders because other projects may
already refer to them. Check references before deleting any files. A parent movie
that replaces nested layers must capture every overridden instance visible at
the exported timeline’s frame times. If its frame rate misses even one of those
instances, export stops before creating any movies. The check follows trims,
solo switches and time remapping. The timeline scan and all movie scans
share a budget of one million frame and candidate layer checks per export.
Export stops if their combined count exceeds that budget.
Automation needs write access to the document and its containing folder.

In the browser, a timeline with pre-renders downloads as one ZIP after all required
movies succeed. Extract the files together. Keep the original source media separately.
The ZIP includes the timeline and its pre-rendered movies only. Keep the ZIP as
the saved copy. The command returns the offered download name in `archive`.
The browser reports `installedInTab: false` and explains why in `warnings`.
A tab cannot see every save made in another tab, so the export leaves the file
table untouched. `effectcraft.readFile` at an export path may return an older
file or no file. Read the extracted ZIP for the exported bytes. An existing timeline
at the same path stays intact when you download a new ZIP.
To use a movie in a saved project, import the extracted file.
The document and movies together can contain up to 256 MiB before packaging.
Each movie can use only the space left by earlier movies. If a write would
exceed that limit, encoding stops and the browser offers no partial ZIP.
For larger exports use the desktop app.

The completed export returns `{path, format, bytes, sequences, videoTracks,
audioTracks, clips, prerendered, hasTrimmedMedia, warnings, toast}`. Browser
exports with pre-renders also return `archive` and `installedInTab`. A background
export initially returns `{job, started}`. Native `.prproj` files are not read or written.

`<comp>` is an id or name, or `-` for the active comp. `<value>` is JSON (`50`, `[960,540]`,
`"#ff0000"`) or a bare string.

## Repro scripts

Every journaled command the app runs (menus, panels, shortcuts, agents, scripts) goes into the session's
command journal. A **repro script** is that journal as JSON lines, so a bug or crash becomes
something an agent can replay and a regression test becomes a data file.

```text
// comments: lines starting with // or #; blank lines are skipped
{"start": "new" | "demo" | {"project": "rel/or/abs.ecproj"}, "allow_errors": false}   optional, first line
{"command": "comp.new", "params": {"name": "Main", "frameRate": 30}}
{"command": "comp.settings", "params": {"frameRate": 0}, "expect_error": "frameRate"}
{"expect": {"query": "comp.info", "pointer": "/frameRate", "equals": 30}}
{"expect_no_error": true}
```

- `start`: the project to begin with (default `new`). A relative `project` path is relative to the
  script. Other header keys (`version`, `app`, `os`, `crash`, `note`) are for people.
- `command`: run like the app runs it. It must succeed, unless it has `expect_error` (`true`, or a
  text the error must contain) or the header says `allow_errors` (errors are reported but
  tolerated). A panic always fails the replay.
- `expect`: run a command, normally a query (`prop.get`, `comp.info`, `layer.tree`, `project.summary`),
  and compare the value at the JSON `pointer` of its result with `equals` (numbers within 1e-6).
  Without `equals` it only checks that the query succeeds.
- `expect_no_error`: the previous command succeeded.

Where scripts come from:

- `journal.export {path?}` returns `{script, steps}` (or writes `path`): the commands since the
  project was last replaced (`file.newProject`, `file.open`, `file.openDemoProject`). Queries and
  saves are not in it; commands a script or `file.runScript` ran are covered by that one step.
  A successful Revert starts a new replay boundary at the saved file it reopened.
- `help.exportRepro {path?}` saves the same for a bug report, by default to `Repros/` in the
  settings folder (macOS `~/Library/Application Support/EffectCraft/Repros`, next to `Logs/`).
  Confined automation must give an explicit path inside a write root; `journal.export {}`
  remains available because it only returns the script in memory.
- **Crash repros**: when the last-resort guard catches a panic in a command, the app writes
  `Repros/crash-<unix time>-<command>.jsonl` there automatically (the newest 20 are kept): the
  journal, then the command that panicked, with `"allow_errors": true` and the error in the header.
  The error the user or agent sees names the file. Headless sessions without a settings folder
  (the CLI, tests) don't write one.

Privacy: a repro holds command ids and parameters only, never project, image or media file
contents. Parameters can include file paths, layer and item names and text typed into text
layers, so read a repro before sharing it.

Replay one headless (a fully wired session, like the CLI's other subcommands):

```sh
effectcraft-cli replay crash.jsonl            # per-step ok/FAIL lines, then the first failure
effectcraft-cli replay crash.jsonl --json     # {ok, panicked, steps, first_failure, skipped}
effectcraft-cli replay crash.jsonl --keep-going
```

Replaying a repro runs its commands with your privileges and file access, including commands
that write files or run scripts. Read repros from untrusted sources before running them, or use
a disposable environment.

It exits with status 1 when a step fails, an expectation is not met or a command panics, and
stops at the first failure unless `--keep-going`. Steps that work on the user's files (`file.open`
of their project, imports) need those files; replace them with a `start` project or generated
content when you turn a report into a test. A repro only sees commands: UI state changed
without one (a hover, a half-finished drag) is not in it.

**Regression tests are data files.** A crash fix's regression test is the repro, trimmed to the
steps that matter, with an `expect_error` or `expect` line where the fix changed the outcome,
dropped into [`tests/repros/`](../tests/repros). `crates/host/tests/it/repros.rs` replays every
`*.jsonl` there and fails on any panic or unmet expectation
(`cargo nextest run -p effectcraft-host --test it -E 'test(/^repros::/)'`).

## Seeing the UI

To work on the UI, start the app with `cargo run -p effectcraft -- --control 9877` (add `--demo` to
open the demo project; without it the app starts with an empty project) and use MCP bridge
mode or the raw control channel. A good loop is: `ui_elements` to find an id, `ui_click` or `ui_drag`
to act, then `screenshot {"panel":"Timeline"}` to check the result. `render_frame` shows the
composition itself at any zoom.

### Effects & Presets

The native Effects & Presets panel's options menu includes **Copy Presets Folder Path**. It copies
the folder the panel scans: `EC_PRESETS_DIR` when set, otherwise `~/Documents/EffectCraft/Presets`
using `HOME` or `USERPROFILE`. Relative paths are resolved to an absolute path. The folder may
not exist yet; this action does not create it.
Over the live UI control channel, `ui.menu.invoke {"id":"effects.copyPresetsFolderPath"}` copies
the same path and returns `{path}`. The web app reports that it has no local presets folder.
