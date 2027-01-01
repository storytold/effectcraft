# Quick Launcher

Quick Launcher is EffectCraft's built-in keyboard launcher for effects, plug-ins and animation
presets, with a full-resolution snapshot gallery. It is **Edit ▸ Quick Launcher…**, or
**Ctrl+Space** on Windows/Linux and **Cmd+Space** on macOS. Both the activation shortcut and
favorite shortcuts are changed in its settings screen.

On some systems Ctrl+Space or Cmd+Space is reserved by the desktop (for example an input-method
switcher or the macOS system search). If the chord does not reach EffectCraft, pick another one
in Quick Launcher Settings.

## Searching and applying

Select one or more layers and press the shortcut. The launcher opens in the middle of the window
with a search field and its tools. Type part of a name: results show the effects and presets
compatible with the selected layers. Results are grouped under **Effects** (blue dot, including
plug-ins) and **Presets** (red dot), with favorites first inside their group. The number of
results is configurable in the settings (default 14, minimum 5, maximum 50).

- Text animation presets are offered only when every selected layer is a text layer.
- Effects and plug-ins need layers with an effects stack (footage, solids, shapes, text, nulls).
- User `.ecpreset` files come from `$EC_PRESETS_DIR` or `~/Documents/EffectCraft/Presets`
  (a Nightly session uses its private profile's `Presets` folder instead, like Effects & Presets).

↑ and ↓ choose a result, Enter applies it and closes the launcher, and a click applies the row.
Clicking the star beside a result adds or removes it from Favorites. The effect name search also
accepts legacy names and initials (`gb` finds Gaussian Blur).

Without a selected layer the launcher hides the search field, shows the tools and reads
**No layer is selected.** The tool icons still capture the frame, open the gallery, save the frame
or open the settings.

The launcher has no title bar, minimize or close buttons. Escape or a click outside closes it.
The camera icon captures the current frame into the gallery and keeps the launcher open.

## Snapshots

The camera icon captures the composition's current frame at its **full composition resolution**
(for example 1920×1080 in a Full HD comp, regardless of the viewer's preview zoom or playback
resolution) as a PNG over the composition background. Captures are stored in the `Snapshots`
folder next to the settings, with an index remembering the project, composition, frame time,
dimensions and frame rate.

The gallery icon opens **Snapshots**:

- thumbnails on the left, the selected capture and its details on the right;
- **Export** copies the PNG to a path chosen in the save dialog (on hosts with an asynchronous
  file dialog the dialog opens without blocking the window);
- **Delete** removes the capture and its file (also the Delete key);
- **Copy** puts the capture on the system clipboard (also Ctrl/Cmd+C), in the same input turn
  as the click so Wayland's clipboard-origin requirement is met.

Without a layer selected, the launcher still captures the active composition's frame.

## Settings, favorites and shortcuts

The gear opens **Quick Launcher Settings**:

- **Results shown per search** sets how many results a search lists (5–50, default 14).
- **Activation shortcut** opens the shortcut builder for the key that opens the launcher.
- **Favorites and shortcuts** lists the favorites. **Set shortcut** opens the same builder for a
  favorite's direct shortcut, which applies it to the selected layers without opening the
  launcher.

The builder has selectable **Ctrl**, **Win** (shown as **Cmd** on macOS), **Alt** and **Shift**
buttons and a box for one letter or digit. A shortcut combines one or two modifiers with the key,
so it has two or three keys in total (`Ctrl+K` or `Ctrl+Shift+K`). **Save** refuses an empty or
incomplete combination, a shortcut already used by another command, the activation shortcut or
another favorite, and shows an "already in use" notice in the builder. On Windows/Linux, a
shortcut that includes **Win** uses the Windows/Super key and does not collide with a Ctrl
shortcut. Favorites can also be cleared from the builder.

Favorites are kept in `launcher.json` in the settings store and rank above other matches in
every search; with an empty search the launcher lists the favorites grouped by kind. Each change
merges against the current file, so sequential non-overlapping writes from sessions sharing a
settings folder preserve each other's different fields. Simultaneous writers that both read before
either writes are not serialized and can overwrite one another. A failed atomic batch restores
only the launcher fields it actually persisted.

## Commands

The engine commands below work from the GUI, the CLI and automation. `quickLauncher.copyCapture`
only queues the frontend clipboard event (the desktop app performs the copy); a headless session
discards it. `app.quickLauncher` with `favorite` is a frontend action too, so headless callers
should use `quickLauncher.apply {favorite}` to apply a favorite. `quickLauncher.openGallery` and
`quickLauncher.openSettings` similarly open frontend windows:

| Command | |
|---|---|
| `quickLauncher.search {query?, limit?, candidateLimit?, offset?}` | Ranked compatible results (`hits`), favorites first; an empty query lists favorites. `candidateLimit`/`offset` page ranked candidates (`candidates`); `hits` stays within `limit`. |
| `quickLauncher.apply {target? \| effect? \| textPreset? \| builtinPreset? \| userPreset? \| query? \| favorite?, layers?}` | Apply a result or favorite to the selected (or named) layers. |
| `quickLauncher.favorite {target? \| query?, value?}` | Add or remove a favorite. |
| `quickLauncher.setFavoriteShortcut {index, keys, expectedTarget?}` | Set or clear a favorite's direct shortcut (`Ctrl+Shift+9`, `Win+0`; empty clears); `expectedTarget` rejects a changed favorite at `index`. |
| `quickLauncher.setActivation {keys}` | Set the launcher's activation shortcut (`Ctrl+Space`, `Alt+Shift+0`, …). |
| `quickLauncher.setSettings {maxResults?, reset?}` | Set how many results searches show (5–50). |
| `quickLauncher.settings` | Favorites, activation shortcut, result count, gallery and presets folders. |
| `quickLauncher.capture {comp?, time?}` | Capture the full-resolution frame into the gallery. |
| `quickLauncher.gallery` | List captures, newest first. |
| `quickLauncher.exportCapture {name, path}` | Export a snapshot PNG. |
| `quickLauncher.copyCapture {name}` | Put a snapshot on the clipboard. |
| `quickLauncher.deleteCaptures {name \| names}` | Delete snapshots; idempotent for already-gone names and reports `deleted` / `alreadyGone`. |
| `app.quickLauncher {query?, favorite?}` | Open/toggle the frontend launcher or apply a favorite. |
| `quickLauncher.openGallery`, `quickLauncher.openSettings` | Open the frontend gallery/settings windows. |

While file access is confined (`--automation-read-root` / `--automation-write-root`), the gallery
commands (`quickLauncher.capture`, `.gallery`, `.exportCapture`, `.copyCapture`,
`.deleteCaptures`) are refused because the snapshot folder lives outside the agent's granted
folders. `quickLauncher.apply` checks a user preset path, whether given directly, serialized in
`target`, resolved from a query or replayed from a favorite, against the read roots. Search and
settings hide user presets and favorites outside those roots, and a shortcut for such a favorite
cannot be set or cleared; `app.quickLauncher` with `favorite` resolves the favorite before
applying so the same check applies. Confined bridge searches fetch all ranked candidates in one
call, filter by the caller's roots, then apply the caller's offset and limit. A confined headless session carries the same roots as a
command gate, so nested `engine.batch` steps resolve and authorize launcher selectors at each
step's execution boundary (and a failed atomic batch restores launcher settings). On a bridge/live
session, launcher commands are refused inside a confined batch — run them as direct commands —
because the desktop gate cannot filter their intermediate results or check this client's narrower
roots at each step. Nested headless batch search/settings results are filtered by the session gate.
Gallery commands that write or
delete snapshot files (`capture`, `exportCapture`, `deleteCaptures`) cannot run inside a batch: an
atomic rollback cannot undo those disk effects. Outside a batch, deletion validates all names first,
continues past names already gone (so a retry can finish the rest), and reports which deletions took
effect if another name fails.

The code lives in `crates/engine/src/launcher/`, `crates/engine/src/cmd/launcher.rs` and
`crates/ui-egui/src/panels/launcher.rs`.
