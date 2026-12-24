# MCP conventions

Run `effectcraft-cli mcp`: it reaches the open EffectCraft window while the ArtCraft Launcher's
Settings › AI agents switch lets agents use EffectCraft, runs headless while it doesn't, and
follows the closed-app choice while it does and EffectCraft is closed
([agents.md](agents.md#agents-in-the-open-window)). `--headless` always runs headless, and
`--when-closed launch|headless|error` chooses what happens while EffectCraft is closed.
`effectcraft-cli mcp --bridge 9877` (deprecated) still drives a desktop app started with
`--control 9877`.

`agent_folders` (no arguments) names the folders the session's file commands may use:
`read_folder` and `write_folder`, or `unrestricted: true` for the deprecated `--bridge` started
without automation roots.

## Confining file access

`--automation-read-root DIR` and `--automation-write-root DIR` (as in PhotoCraft; read roots are
repeatable, and several write roots need `--headless`, since plain `mcp` takes one) confine what the agent can reach: files are read only under a read or write root and
written only under a write root; with no write root nothing is written. A session without a window
is always confined, as in every Craft app: a direction without a root (or, on plain `mcp`, without
an agent folder) grants nothing, so `mcp --headless` without roots opens and saves no file. Every engine command
(`execute_command`, `command_run`, each `batch` step) is checked before it runs: its file
parameters must be absolute paths inside the roots (symbolic links resolved, no `..`), and so must
any other absolute path in its parameters. Save, Increment and Save and rendering the Render
Queue are checked against the files they write (the open project's, the queued outputs);
`renderQueue.add`, `render.preRender` and `file.createProxy` without an output file need a saved
project, since an unsaved one's default output would go to the home folder (#2479). In a headless
session the footage a project names, and what an imported file pulls in, is read only inside the
roots too: footage outside them shows as missing (#2131). Importing a folder, or a still's
sequence, takes only the files that are inside the roots with symbolic links resolved. A headless
session leaves the others out, and doesn't follow a link once it leads away from the roots (a
link may spell its target through a root as it was given or as it resolves, in the same case).
Over the bridge, where the desktop app lists the folder, a command that would take such a file is
refused: an import, a timeline's import, setting a proxy and File Info. Replace Footage and the
commands that read footage again (`file.reloadFootage`, `footage.reloadChanged`,
`footage.check`) are refused outright there: run them in a `--headless` session. The timeline
import also runs on its own, not in a batch.
`prefs.set` can't turn on Automatically Reload Footage ▸ All Footage there. The app's own
automatic reload and its check after opening a project are not checked. Those refusals rest on
a listing `mcp` makes just before it forwards the command; the app lists the folder again when it
runs it, and nothing ties the two together, so a link another process adds or points elsewhere in
between is not caught. A Post-Render Action (import, Import & Replace Usage, Set Proxy: queued by
`render.preRender`, `file.createProxy` or `renderQueue.setOutputModule`) imports the rendered
file's run from the output folder when the render ends. Starting the render
(`renderQueue.render`) is refused while that folder holds a link that leads outside the write
roots, but a link added during the render is not caught either. Scripts
(`run_script`, `file.runScript`…), Execute File, Reveal in Finder, `$N` references to file paths
in a batch, and the bridge's UI-driving tools (`ui_click`, `ui_key`, `ui_type`, `ui_drag`,
`ui_set`, `script_ui`, `control`) are refused while confined. Only the deprecated `--bridge`
without roots leaves file access to the app it drives.

When you supply automation roots and MCP reaches a desktop window (including via `--bridge`),
the window cannot enforce those extra roots on footage paths it discovers itself, nor on
the recovery file of a render that replaces a file: it keeps that inside its own agent
folders, if it has any.
Use `--headless` to open, import or revert a project, or to check, relink, replace or
reload footage. Remove `--bridge PORT` if present. The bridge refuses these commands
even inside a batch. Importing an EffectCraft or After Effects project checks its
references, so a single project in a mixed `file.import` request blocks the whole
request. You can still import ordinary footage separately.

Save desktop edits first. A new headless session works on a separate copy of the
project state and enforces only its launch roots. It does not inherit the desktop's
agent folders. For plain MCP, compare both policies and grant only the access
allowed by both, checking reads and writes separately. A write root also permits
reads. Open the saved project there and use `file.saveAs` with a new, unused path
under an allowed write root. Later desktop edits will not merge into that copy.

Check import losses and missing media before reopening the copy on the desktop.
Saving preserves media references, even ones the headless session could not read.
The copy carries no automation roots, and the desktop can probe those files with
your account's permissions. Remove or relink untrusted references while confined.
If you cannot verify them, keep the copy in the confined session.

A root the system will not open as a folder (on Unix, a writable, searchable folder
that cannot be listed; on any system, a root that is a file) still starts the session
and accepts ordinary reads and saves. Sequence renders require a folder check, and
picture recovery needs a directory handle. If the system denies that handle at
startup, recovery through that root is refused: grant the folder again in a new
session after restoring access to enable recovery.

These core tools follow the same conventions as FilmCraft #28. Call `tools/list` for
the full catalog exposed by your current session, including any bridge-only tools:

| Tool | Arguments | Result |
| --- | --- | --- |
| `command_list` | `filter?`, `enabled_only?`, `schemas?`, `compact?` | Command catalog |
| `command_run` | `id`, `params?` | Engine command result |
| `command_batch` | `steps: [{id, params?}]`, `stop_on_error?` | `completed`, `failed`, per-step `results` |
| `doc_inspect` | none | Project overview and active composition |
| `render_preview` | `comp?`, `time?` or `times?`, `columns?`, `labels?`, `max_side?`, `transparent?` | PNG and frame information; with `times`, one contact-sheet PNG and its layout (`columns`, `rows`, `cellWidth`, `cellHeight`, `width`, `height`) |

`command_batch` stops at the first error by default; false continues. Each edit has its
own undo step. The existing `batch` tool retains its atomic undo grouping and result references.
`list_commands`, `execute_command`, and `batch` remain available to existing workflows.
See [agents.md](agents.md) for usage examples and the tool reference.
Each tool has a title and read-only, destructive, idempotent and
open-world hints. Tools with an optional output path are conservatively annotated as file writers.

Unknown top-level tool argument keys return JSON-RPC `-32602` naming the key and accepted
arguments. EffectCraft already rejects unknown engine command parameters; that behaviour is
preserved. Tool failures (including escaped panics) return `isError: true`, and so does any JSON
result with a `failed` count above zero (a `command_batch` / `batch` with a failed step, a
render whose queue items did not all finish), even though the other steps or items succeeded:
read `results` / `items` for the details. Malformed JSON
returns `-32700` with a null id and the session keeps serving. The MCP backend owns its session
without a mutex; the engine's render-job mutexes already recover poisoned locks.

Resources `effectcraft://document` and `effectcraft://commands` return JSON matching
`doc_inspect` and `command_list`. Clients declaring MCP 2026-07-28 in per-request `_meta`
receive `resultType: complete` and list/read cache hints; document reads are never cached.

```json
{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"command_run","arguments":{"id":"comp.new","params":{"width":640,"height":360}}}}
{"jsonrpc":"2.0","id":2,"method":"resources/read","params":{"uri":"effectcraft://document"}}
```

## Two outputs on one file

Two outputs of one job that write the same file (two items with one Output To, a duplicated item,
output modules or segments that meet) refuse the whole `renderQueue.render` before anything is
written: the reply is `isError: true`, naming both items, and the queue is left as it was.
Sequences clash only on the frames both write. Skip Existing Files leaves earlier frames alone
only when the exporter can check the final destination; browser/memory sinks and storage-overflow
renders still report collisions. Preflight checks every configured overflow destination, since free
space can change during a render. A new item's default output name is numbered (`Main.mp4`,
`Main_1.mp4`) when another item of the queue writes it.

## Footage that cannot be read

A render of a composition whose footage is missing, or that the session may not read (outside
`--automation-read-root`), would otherwise write a file without that footage and report success.
`renderQueue.render` over MCP and the CLI (`exec`, `run`, `render`) therefore fails such an item
before anything is written, naming the files, and renders the rest of the queue. It checks the
footage the item's composition uses, nested compositions included, as the render reads it (a
proxy where Proxy Use selects it, the original for the sound of an output with audio, an
instance's replacement media in place of the footage it replaces, every frame of an image
sequence).

Preflight does not open and decode every file. It can still refuse a required vector image
when the session has already failed to decode that page or layer in ordinary mode. A layer
with Continuously Rasterize enabled can draw the original at a different size. A previous
ordinary decode error on the original or its fallback proxy does not prevent that draw.
The selected proxy, including a movie proxy, must still be present and permitted.
If the original is missing or failed to parse, a known fallback decode error stops
the export. Preflight applies a previous drawing limit only at the same known scale.
For nested, parented, 3D or animated transforms, it leaves the scale check to the
renderer. A document parse error alone still permits the ordinary fallback. During
a strict export, if a continuous vector draw and its fallback both fail, the item
fails and the exporter removes the partial files for that output module.

On Unix, strict exports must be able to open each output directory for reading
and lock it exclusively, even for new files. If another export holds the lock,
wait for it to finish. If the directory cannot be read or the filesystem does
not support locking, choose a readable destination that supports file locks.

On disk, strict exports reserve a private `.effectcraft-cleanup-*` directory in each
folder before creating its first new output. Frames in that folder share the
directory so cleanup need not create one after a disk fills up. If preparation
fails, the exporter stops before creating the new file. On Unix, cleanup uses
the open directory handle even if the directory moves. If it cannot take a
frame without replacing a recovery file, it leaves the frame and reports it.
On macOS and Linux, final cleanup moves an empty reservation to a fresh name
and verifies its identity again before removal. For shared output folders,
it prefers the system temporary folder on the same filesystem. On a separate
volume, one private directory per user can remain in the shared folder for
reuse. If cleanup cannot safely move a reservation, it leaves it in place.
If another entry took its name and cannot be put back, the warning gives
the full path where that entry was retained. On Windows, final cleanup
requests deletion through the original directory handle. A replacement
at the same path is left alone. A render that is killed leaves its empty
reservation behind. On macOS and Linux a later strict export to that folder
removes it once it is more than a week old, as until then it can belong to a
render on another computer. A running render renews it with each new file. On
Windows it stays; delete it when no render is running.
Strict exports stage replacements privately until rendering succeeds, then
write to the original files in place to preserve their permissions and ACLs.
Existing outputs must be readable and writable regular files, not symbolic links.
Allow temporary space for both the replacements and the original contents.
Each output module keeps both in one recovery file, `effectcraft-recovery-*`,
until it ends. A list beside it, with the same name and `.txt`, names the output
and has one line for each original in the file: byte offset, length and path.
An original and its line are on the disk before the exporter overwrites it, and
the new files are on the disk before it removes the recovery file. Windows and
some file systems cannot make sure that a file's name is on the disk too, so
after a power failure the recovery file can be missing there.
On macOS and Linux the file is in the folder above the output's,
so that its path stays valid if the output folder moves. It is in the output
folder itself if the one above is on another volume, cannot be written or
listed, or is outside the automation write roots, and always on Windows. If the
frame number is in the name of a folder, the folder around the numbered ones
counts as the output's. If no file can be made for it there or above, the file is
in the folder of the first replaced frame, where the next export does not look.
If the folder it is in is moved during the render, an
empty file and an empty list stay there.
Readers can see updates in progress. If publication fails or the queue detects
a stop through the end of the last file copy, the exporter tries to restore
earlier writes in that output module. A stop may take until the current copy
finishes. The exporter takes an exclusive file lock for each replacement and
again for each restore. If it cannot get the lock, it leaves that file alone
and reports the conflict. Before restoring a fully published file it also
checks that the contents still match what it wrote. Avoid editing destinations
during export. On Unix, applications that ignore file locks can still write
during a copy. The exporter reports each file it could not restore or remove.
If restoration fails, the recovery file and its list stay. The error gives the
path of the recovery file (only its name if its folder was moved meanwhile), and
the byte offset and length of the first few originals it could not restore. The
list has them all.

If a render is killed or the power fails while it overwrites an original, the
output can be damaged, and the recovery file holds the original. The next strict
export to the same output then fails before it writes any output, with the same
details. It also does so with **Skip Existing Files**. If the killed render was
still running when the export began, the export fails after rendering, before it
replaces a file. An export with **Skip Existing Files** that finds every frame
there does not wait for a render that is still replacing them, and says nothing
if that one is killed later.

To restore the originals, copy each one to a file of its own. On macOS and Linux, for offset 1234 and length 5678
(`tail` counts from 1):

```sh
tail -c +1235 effectcraft-recovery-Ab12Cd | head -c 5678 > movie.mov
```

Verify the copies, then move or delete the recovery file and its list. After
that, exports to the output run again. No export removes a recovery file that
holds an original. The next strict export to the output does remove one that a
killed render left without an original. It leaves the file alone if its render
is still running, or if the file system has no file locks to tell by. An export
looks only in the folders where it could put a recovery file itself, so one
confined to write roots does not find a file outside them. On macOS and Linux it
finds only those of the same user. Exports that allow missing footage do not
look for these files.

Check every reported path, including any moved output folder. Before retrying
with **Skip Existing Files**, restore each damaged destination from its saved
copy or remove the damaged file so the exporter recreates it. Otherwise the
exporter can reuse a partial frame. First verify that the file belongs to this
export. If another file now occupies that path or you are unsure, leave it
alone and render to a new folder.
When cleanup finds a different file under an output name, it leaves that file
alone or puts it back and reports the original path as unverified. If it
cannot put the other file back, the error names its saved copy.

For jobs that deliver downloads, strict export holds all encoded files for one
segment in memory until rendering succeeds and the final stop check passes. An
output module without Segment Movie Files is one segment. In the browser, each
strict segment can contain up to 256 MiB of encoded media. If a segment exceeds
that limit, that segment fails without delivering media. Segments that finished
earlier stay in Render Downloads when a later segment fails or the render stops.
Try a shorter range, a smaller frame size or stronger compression.
A worker sends each completed segment in one message. For large sequences,
choose each ZIP part in [Render Downloads](web.md#render-downloads).
Retry packaging or download setup failures before leaving the page. A completed
render does not confirm that the browser saved the files. Stopping a worker
discards undelivered modules, but leaves completed downloads alone.
A failed or stopped render can still produce a diagnostic log. Existing regular
logs keep their permissions. If the exporter cannot write the log or reserve
its folder, it skips the log. Links are replaced without writing to their targets.

If two items share an output path, a strict render first excludes an item whose
continuous draw has an unknown scale and whose selected proxy has already failed
to decode. Give it a separate output path to try the draw. Duplicate destinations
among the remaining items still stop the queue before it writes any output.

`allowMissing` must be true or false when given. MCP and the CLI treat a missing or `null` value as false, and a
batch step must write its `renderQueue.render` params out rather than take them from a `$N`
reference. `allowMissing: true` (`--allow-missing` for `render`) renders
the item anyway. A failed item stays failed: queue it again with `renderQueue.setRender
{"item": id, "render": true}`. The app's own Render button and scripts keep rendering with a
placeholder, as After Effects does. `render_frame` and `render_preview` still return the frame
with that footage left out.

A strict render also fails when a movie needed for a visible picture cannot be
opened or decoded. This includes a selected movie proxy. It leaves the previous
output in place. Use `allowMissing` only if a missing picture is acceptable.

A strict render stages a replacement and does not write through links. It fails an item whose
existing output is a symbolic link, is not a regular file, or has other hard links, and leaves
that output as it was. Point the item's Output To at the real file, or remove the link. With
`allowMissing: true` the output is written as before.

## Progress and cancellation

Headless `command_run` / `execute_command` calls to `renderQueue.render` (unless `wait: false`)
run the existing background job while the MCP server keeps reading stdin. A
`params._meta.progressToken` string or number opts into `notifications/progress`, at most ten
per second, strictly increasing with a queue-item total. No token means no notifications.
`ping`, inspection and other requests are served while rendering. Closing stdin lets the
pending render finish and reply.

### Requests during a render

A render job owns a snapshot of the project taken when it started. While it runs:

- Every way of starting a second render is refused with `isError: true`: a blocking
  `renderQueue.render`, one with `wait: false`, or one inside a batch.
- Other commands, including edits, run normally and change the project. They do not affect the
  running job, which keeps rendering its snapshot; to render an edit, render again after the
  job ends. Queue items are matched by id when the job reports their status, so an item removed
  mid-render is left out of the reply and counted in `failed`.

Send `notifications/cancelled` with `params.requestId` to stop the matching request at the next
frame batch. No response is sent for that cancelled request. Unknown and completed ids are
ignored. The exporter records the exact files it opens, including storage overflow paths, and
removes those files on cancellation; it never scans for similarly named files. Finished earlier
queue items and skipped existing frames remain. Custom exporters implement the same cleanup
contract. A failed queue item gives `isError: true`.

Bridge calls, `wait: false`, batch tools and single-frame tools retain synchronous/polling
behaviour and do not report MCP progress or cancellation. `renderQueue.render {"wait": false}`
returns the ids being rendered at once. Poll `renderQueue.progress {}` for the current
output module's frame counts, percentage, frames per second and estimated seconds remaining
without fetching the full queue. Once the job finishes, the same command returns the latest item's
status and time in `lastItem`. Use `renderQueue.stop` to stop it. Use a direct blocking command call
for an MCP-cancellable render.
