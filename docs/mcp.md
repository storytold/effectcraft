# MCP conventions

## Setup

Clone the repository, then install the CLI once from its root:

```sh
cargo install --path apps/effectcraft-cli --locked
```

`cargo install` prints where it put `effectcraft-cli` (by default in Cargo's `bin` folder, such as
`~/.cargo/bin`). Alternatively, `cargo build --release -p effectcraft-cli` builds it as
`target/release/effectcraft-cli` without installing it, and the release packages ship it too
([agents.md](agents.md#from-an-installed-release) lists where).

You don't run the server in a terminal: your MCP client starts it and talks to it over stdio. Add
it to the client's MCP configuration with the absolute path of the binary as `command`, since a
client may not search `PATH`. There are two setups. Every `mcp` refuses to start without both
`--automation-read-root` and `--automation-write-root`, except `mcp --connect PORT`, which works
inside the open window's agent folders.

### In the open window

The agent works in the EffectCraft window you have open, and you see every change live. In
EffectCraft, open **Settings › AI Agents** and turn on **Let AI agents use this window** (off by default).
With the suite's `AI-MCP` flag on, that page doesn't show this setting: the ArtCraft Launcher's
**Settings › AI agents** switch lets agents in instead. In both modes Allow Agent Control (on by
default) must stay on, and EffectCraft must run without `--control`: a window started with it
keeps agents inside no folders, and `--connect` refuses it. Set **Control Port** on that page to a
fixed port (0 picks a free one at every start); the page shows it as "Agents can connect on
127.0.0.1:PORT". Then register `mcp --connect` with that port:

```json
{
  "mcpServers": {
    "effectcraft": {
      "command": "/absolute/path/to/effectcraft-cli",
      "args": ["mcp", "--connect", "9877"]
    }
  }
}
```

The server signs in with the window's token, which it reads from EffectCraft's settings folder, so
the configuration holds no token ([agents.md](agents.md#agents-in-the-open-window)). The agent opens
and saves files only in the agent folders of that page (`Documents/ArtCraft/Agents/EffectCraft`
while they are empty), which the window enforces; `--connect` needs no roots of its own, and roots
given with it bind the session too. It refuses to start when no EffectCraft window takes agents on
that port (agents aren't let in, the window runs on another port, or EffectCraft isn't open) or
when the app on that port keeps agents inside no folders, and says why.

Plain `mcp` with both roots also uses the open window while agents are let in, found on every tool
call, and otherwise runs without a window inside the roots; in the window a call must pass both
the roots and the window's agent folders ([agents.md](agents.md#agents-in-the-open-window)). A
session that has run without a window stays so: after letting agents in, save any work you want to
keep and restart the MCP server (in most clients, reconnect it) so that it finds the window.

### Without a window

The agent works in a session of its own that holds its project in memory. Create both root
folders first: the server refuses to start with a root that doesn't exist. Most clients take a
configuration like this one:

```json
{
  "mcpServers": {
    "effectcraft": {
      "command": "/absolute/path/to/effectcraft-cli",
      "args": ["mcp", "--headless",
               "--automation-read-root", "/path/to/inputs",
               "--automation-write-root", "/path/to/outputs"]
    }
  }
}
```

The session has no window and holds its project in memory. The agent reads files only under a read
or write root and writes only under a write root ([Confining file access](#confining-file-access)),
except the `--autosave` checkpoints below, which it writes and the agent may read. Add `--demo` or
`--project /absolute/path/file.ecproj` (inside a root) to start with content, and `--gpu` to render
on the GPU. `--autosave` keeps unsaved work in checkpoints in the auto-save folder's `MCP`
subfolder: `<settings folder>/EffectCraft Auto-Save/MCP/`, or `<custom Auto-Save folder>/MCP/`
when the preferences name an Auto-Save folder of their own. The server writes them there even
outside the write roots, and the agent may also read that folder to recover them ([agents.md](agents.md#keeping-headless-work-across-restarts)).
The arguments `mcp --bridge 9877` (deprecated), with both roots, drive a desktop app started with
`--control 9877`, inside the roots.

`agent_folders` (no arguments) names the folders the session's file commands may use:
`read_folder` and `write_folder`.

## Confining file access

`--automation-read-root DIR` and `--automation-write-root DIR` (as in PhotoCraft; both are
repeatable with `--headless`) confine what the agent can reach: files are read only under a read or write root and
written only under a write root. As in every Craft app, `mcp` refuses to start without both, so
every session is confined (`--autosave` checkpoints aside, see [Without a window](#without-a-window)).
The one exception is `mcp --connect PORT`: it works in the open window, where files are read and
written only in the agent folders of Settings › AI Agents (`Documents/ArtCraft/Agents/EffectCraft`
while they are empty), and starts only when the window keeps agents to them. In the window, roots
given on the command line bind calls too, so a call must pass both. Every engine command
(`execute_command`, `command_run`, each `batch` step) is checked before it runs: its file
parameters must be absolute paths inside the roots (symbolic links resolved, no `..`), and so must
any other absolute path in its parameters. Save, Increment and Save and rendering the Render
Queue are checked against the files they write (the open project's, the queued outputs);
`renderQueue.add`, `render.preRender` and `file.createProxy` without an output file need a saved
project, since an unsaved one's default output would go to the home folder (#2479). In a headless
session the footage a project names, and what an imported file pulls in, is read only inside the
roots too: footage outside them shows as missing (#2131). Scripts
(`run_script`, `file.runScript`…), Execute File, Reveal in Finder, `$N` references to file paths
in a batch, and the bridge's UI-driving tools (`ui_click`, `ui_key`, `ui_type`, `ui_drag`,
`ui_set`, `script_ui`, `control`) are refused while confined.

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
sequence). A file that is there but cannot be opened or decoded is not refused. `allowMissing`
must be true or false when given; MCP and the CLI treat a missing or `null` value as false, and a
batch step must write its `renderQueue.render` params out rather than take them from a `$N`
reference. `allowMissing: true` (`--allow-missing` for `render`) renders
the item anyway. A failed item stays failed: queue it again with `renderQueue.setRender
{"item": id, "render": true}`. The app's own Render button and scripts keep rendering with a
placeholder, as After Effects does. `render_frame` and `render_preview` still return the frame
with that footage left out.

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
