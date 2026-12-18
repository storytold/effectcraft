//! EffectCraft headless CLI: one-shot agent commands, frame rendering and the MCP server.
//!
//! ```text
//! effectcraft-cli info                                        project + engine summary
//! effectcraft-cli commands [--filter TEXT] [--enabled]        list engine commands
//! effectcraft-cli exec <command-id> [--params JSON]           run one command
//! effectcraft-cli exec --list [--filter TEXT] [--schemas]     list engine commands (as `commands`)
//! effectcraft-cli run <id> <json> [<id> <json> …]             run several commands in order
//! effectcraft-cli run --args-file F                           the same, one argument per line of F
//! effectcraft-cli run --commands FILE|-                         steps {"command", "params"} from FILE or stdin
//! effectcraft-cli props <comp> <layer> [--flat] [--time S]    a layer's property tree (with paths)
//! effectcraft-cli get <comp> <layer> <path> [--time S]        read a property
//! effectcraft-cli set <comp> <layer> <path> <value> [--time S] [--expression E]
//! effectcraft-cli render-frame [--comp C] [--time S|--frame N] [--max-side PX|--scale K] [--out F.png] [--transparent]
//! effectcraft-cli render [--comp C] --out FILE [--format h264|hevc|av1|prores|webm|png|jpeg|tiff|exr|tga|gif|wav|aiff] [--start S] [--end S]
//!     [--work-area] [--fps N] [--resolution full|half|third|quarter|K] [--quality best|draft] [--channels rgb|rgba]
//!     [--jpeg-quality N] [--bitrate KBPS] [--prores proxy|lt|standard|hq|4444|4444xq] [--audio auto|on|off]
//!     [--profile main|main10] [--level auto|4.1] [--rate-control bitrate|quality] [--video-quality 1-100]
//!     [--keyint FRAMES] [--webm-codec vp9|av1] [--audio-bitrate KBPS] [--opus-app audio|voice]
//!     [--exr-compression none|rle|zips|zip|piz|pxr24|b44|b44a|dwaa|dwab] [--exr-depth half|float]
//!     (a relative --out is relative to the working directory; --queue outputs follow the project's own settings)
//!     [--allow-missing]  render an item whose footage is missing or unreadable anyway (it fails otherwise, exit 1)
//!     [--progress]  report queue progress on piped stderr up to four times a second, plus a final line on success:
//!     `progress <frames done> <frames total> <seconds elapsed> <seconds left, or - when unknown>`
//!     Counts frames once per output module across the queue. Elapsed time starts with the job.
//!     Item descriptions start with `render: `. Line breaks in descriptions and diagnostics become spaces.
//!     [--allow-missing-effects]  render although the project uses effects that are not installed (default: exit 1)
//! effectcraft-cli render --template T.ectemplate [--values V.json] --out FILE
//! effectcraft-cli render-frame --template T.ectemplate [--values V.json] [--time S] [--out F.png]
//! effectcraft-cli render F.ecproj --queue                    render the project's Render Queue
//! effectcraft-cli bench [--comp C] [--time S] [--scale K] [--n N] [--play N] [--gpu [--adv3d]]   render timings
//!     (--gpu: CPU vs GPU ms/frame for every comp at Full and Half)
//! effectcraft-cli bench --ops [--small] [--layers N] [--comps N] [--footage N]   everyday-operation timings
//!     on a large generated project (open, save, auto-save, undo/redo, timeline, Project panel)
//! effectcraft-cli bench --roto [--frames N] [--sam2 model.safetensors] [--mobilesam mobile_sam.pt] [--fixes] [--clip FRAMES --truth MASKS] [--json]   Roto Brush trackers on synthetic clips with known mattes
//!     (classical engine, MobileSAM and SAM 2.1 (any installed size) when installed; IoU, flicker, re-appearance, seconds per frame)
//! effectcraft-cli script FILE.jsx [F.ecproj] | --eval CODE    run an After Effects-style script
//! effectcraft-cli replay SCRIPT.jsonl [--keep-going]        replay a repro script (docs/agents.md)
//! effectcraft-cli mcp [--headless] [--when-closed launch|headless|error] [--autosave]   MCP server on stdio
//!
//! Project:  --project F.ecproj (or a positional *.ecproj) | --demo | --empty   (default: demo; mcp: empty)
//! Saving:   --save (back to --project) | --save-as F.ecproj
//! GPU:      --gpu renders on the GPU compositor (GPU Acceleration) when an adapter exists;
//!           the default is the CPU (Software Rendering)
//! Bridge:   --bridge PORT drives a running `effectcraft --control PORT` instead of a headless session,
//!           signed in with the token the app keeps for that port (`control/PORT.token` in the
//!           settings folder, or EFFECTCRAFT_CONTROL_TOKEN)
//!           (`mcp --bridge` is deprecated: plain `mcp` finds the open window by itself)
//! Output:   --json for one compact JSON document on stdout (errors: {"error": …}, exit 1)
//! ```
//!
//! `<comp>` is a comp id or name (`-` = the active comp); `<layer>` an id, `#n` or name; `<value>`
//! is JSON (`50`, `[960,540]`, `"#ff0000"`) or a bare string. See `docs/agents.md`.

#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::unimplemented, clippy::todo, clippy::unreachable)]

use std::io::Write;

mod project_lock;
mod template;

use effectcraft_automation::tools::{self, Reply};
use effectcraft_automation::{Backend, McpServer};
use serde_json::{Value, json};

/// `println!` that never panics: see [`write_line`].
macro_rules! say {
    ($($t:tt)*) => {
        write_line(format_args!($($t)*))
    };
}

/// `eprintln!` that never panics: a diagnostic that can't be written is dropped.
macro_rules! note {
    ($($t:tt)*) => {{
        let _ = writeln!(std::io::stderr(), $($t)*);
    }};
}

/// Why stdout stopped taking output, once it has.
static STDOUT_FAILED: std::sync::OnceLock<std::io::ErrorKind> = std::sync::OnceLock::new();

/// Write a line to stdout. Once that fails, later output is dropped but the command still
/// finishes its work (a `run … --save` sequence isn't cut short). A reader that closes stdout
/// early (`info --json | head`) has read what it wanted; any other failure is reported and makes
/// the exit status 1 ([`stdout_broken`]).
fn write_line(text: std::fmt::Arguments) {
    if STDOUT_FAILED.get().is_some() {
        return;
    }
    let r = {
        let mut out = std::io::stdout().lock();
        out.write_fmt(text).and_then(|()| out.write_all(b"\n"))
    };
    if let Err(e) = r {
        let _ = STDOUT_FAILED.set(e.kind());
        if e.kind() != std::io::ErrorKind::BrokenPipe {
            note!("effectcraft-cli: cannot write to stdout: {e}");
        }
    }
}

/// Whether stdout failed for a reason other than its reader closing it early.
fn stdout_broken() -> bool {
    STDOUT_FAILED.get().is_some_and(|k| *k != std::io::ErrorKind::BrokenPipe)
}

const USAGE: &str = "usage: effectcraft-cli <info|commands|exec|run|props|get|set|render-frame|render|script|replay|mcp> [args] [--json]
  info                                     project + engine summary
  commands [--filter TEXT] [--enabled]     list engine commands
  exec <command-id> [--params JSON]        run one engine command (exec --list: list them, as `commands`)
  run <id> <json> [<id> <json> ...]        run several commands in order
  run --args-file F                        the same, one argument per line of F (no command-line length limit)
  run --commands FILE|-                    steps from FILE, or standard input for -: a JSON array of
                                           {\"command\": ID, \"params\": {...}} (or \"id\" for \"command\"), or one
                                           such object per line (JSON Lines); at most 64 MiB and 100000 steps.
                                           Repeatable; run after the <id> <json> pairs and --args-file
  props <comp> <layer> [--flat] [--time S] a layer's property tree with paths
  get <comp> <layer> <path> [--time S]     read a property
  set <comp> <layer> <path> <value> [--time S] [--expression E]
  render-frame [--comp C] [--time S | --frame N] [--max-side PX | --scale K] [--out F.png] [--transparent]
  render [--comp C] --out FILE [--format F] [--start S] [--end S] [--work-area] [--fps N]
         [--resolution full|half|third|quarter|K] [--quality best|draft] [--channels rgb|rgba]
         [--jpeg-quality N] [--bitrate KBPS] [--prores PROFILE] [--audio auto|on|off]
         [--profile main|main10] [--level auto|4.1] [--rate-control bitrate|quality] [--video-quality N]
         [--keyint FRAMES] [--webm-codec vp9|av1] [--audio-bitrate KBPS] [--opus-app audio|voice]
         [--exr-compression C] [--exr-depth half|float] [--allow-missing] | --queue
                                           (formats h264|hevc|av1|prores|webm|png|jpeg|tiff|exr|tga|gif|wav|aiff;
                                           --profile..--keyint: HEVC / AV1, --audio-bitrate/--opus-app: WebM Opus;
                                           --exr-compression none|rle|zips|zip|piz|pxr24|b44|b44a|dwaa|dwab
                                           (default zip; pxr24 on float, b44/b44a on half and dwaa/dwab are lossy),
                                           --exr-depth (default float): OpenEXR)
                                           a relative --out is relative to the working directory
                                           --allow-missing: render an item whose footage is missing or unreadable
                                           anyway (it fails with exit 1 otherwise)
                                           --progress: progress lines on stderr when it is not a terminal
                                           (progress <frames done> <total> <seconds elapsed> <seconds left|->)
                                           Counts frames per output across the queue and seconds since job start.
                                           Prefixes item descriptions with `render: ` and replaces line breaks
                                           in descriptions and diagnostics with spaces.
                                           --allow-missing-effects: render although the project uses effects
                                           that are not installed (default: exit 1 naming them; EFFECTCRAFT_HELPERS=1
                                           starts the external effect helpers first)
                                           render/render-frame warn on stderr about failing expressions
                                           they hit, in any comp they render (render: on any rendered frame); the exit code stays 0
  render/render-frame --template T.ectemplate [--values V.json]   render one template instance
  bench [--comp C] [--time S] [--scale K] [--n N] [--play N] [--gpu [--adv3d]]   per-layer/effect render timings;
                                           --play N renders N consecutive frames with/without the layer cache;
                                           --gpu compares CPU and GPU ms/frame for every comp at Full and Half
  bench --ops [--small] [--layers N] [--comps N] [--footage N]
                                           everyday operations on a large generated project: startup, open,
                                           save, auto-save, edits + undo/redo, timeline, Project panel
  bench --roto [--frames N] [--sam2 FILE] [--mobilesam FILE] [--fixes] [--clip FRAMES_DIR --truth MASKS_DIR] [--json]
                                           Roto Brush trackers on synthetic clips with known mattes: movement,
                                           lighting change, occlusion, leaving and re-entering the frame
  script FILE.jsx [F.ecproj] | --eval CODE run JavaScript with the After Effects-style object model
                                           (app.project, comps, layers, properties…); prints writeLn
                                           output and the result; errors exit 1 with file:line:col;
                                           failing expressions it leaves in the project are warned about
  replay SCRIPT.jsonl [--keep-going]       replay a repro script headless (journal.export, crash repros):
                                           per-step ok/error and the first failure; exits 1 when a step
                                           fails, an expectation is not met or a command panics
  mcp [--headless] [--when-closed launch|headless|error]
                                           MCP server (JSON-RPC over stdio): the open EffectCraft window while the
                                           ArtCraft Launcher's Settings > AI agents switch lets agents use it, else
                                           a session without a window; when EffectCraft is closed, the choice in
                                           Settings > AI Agents (or --when-closed); --headless never uses the window
      [--autosave]                         headless only: preserves unsaved headless work
      [--automation-read-root DIR] [--automation-write-root DIR]
                                           the agent's file access: reads under a read or write root,
                                           writes under a write root (repeatable; one write root unless
                                           --headless); without a root, that direction is denied in a
                                           session without a window; scripts are refused
      [--bridge PORT]                      deprecated: drives `effectcraft --control PORT`
options: --project F.ecproj | --demo | --empty   --save | --save-as F   --bridge PORT   --json   --gpu
<comp>: id or name, '-' = active comp; <layer>: id, '#n' or name; <value>: JSON or bare string";

/// Options that take a value.
const VALUED: &[&str] = &[
    "--n",
    "--clip",
    "--truth",
    "--frames",
    "--sam2",
    "--mobilesam",
    "--play",
    "--layers",
    "--comps",
    "--footage",
    "--params",
    "--project",
    "--bridge",
    "--save-as",
    "--filter",
    "--time",
    "--frame",
    "--comp",
    "--max-side",
    "--scale",
    "--out",
    "--expression",
    "--depth",
    "--eval",
    "--args-file",
    "--commands",
    // render
    "--template",
    "--values",
    "--format",
    "--start",
    "--end",
    "--fps",
    "--resolution",
    "--quality",
    "--channels",
    "--jpeg-quality",
    "--bitrate",
    "--prores",
    "--audio",
    "--profile",
    "--level",
    "--rate-control",
    "--video-quality",
    "--keyint",
    "--webm-codec",
    "--audio-bitrate",
    "--opus-app",
    "--exr-compression",
    "--exr-depth",
    // mcp
    "--automation-read-root",
    "--automation-write-root",
    "--when-closed",
];

/// Options without a value. Any other `--option` is a usage error.
const FLAGS: &[&str] = &[
    "--json",
    "--fixes",
    "--save",
    "--demo",
    "--empty",
    "--gpu",
    "--list",
    "--schemas",
    "--enabled",
    "--flat",
    "--transparent",
    "--work-area",
    "--queue",
    "--allow-missing",
    "--ops",
    "--roto",
    "--small",
    "--adv3d",
    "--autosave",
    "--headless",
    "--keep-going",
    "--progress",
    "--allow-missing-effects",
];

struct Args {
    pos: Vec<String>,
    opts: Vec<(String, Option<String>)>,
    /// `--project F` or a positional `*.ecproj`.
    project: Option<String>,
}

impl Args {
    fn parse(raw: Vec<String>) -> Result<Args, String> {
        let (mut pos, mut opts, mut unknown) = (vec![], vec![], vec![]);
        let mut it = raw.into_iter();
        while let Some(a) = it.next() {
            if a.starts_with("--") && a.len() > 2 {
                let (k, inline) = match a.split_once('=') {
                    Some((k, v)) => (k.to_string(), Some(v.to_string())),
                    None => (a, None),
                };
                if VALUED.contains(&k.as_str()) {
                    let v = inline.or_else(|| it.next()).ok_or_else(|| format!("{k} needs a value"))?;
                    opts.push((k, Some(v)));
                } else if !FLAGS.contains(&k.as_str()) {
                    unknown.push(format!("`{k}`"));
                } else if inline.is_some() {
                    return Err(format!("{k} takes no value"));
                } else {
                    opts.push((k, None));
                }
            } else {
                pos.push(a);
            }
        }
        // Before anything runs: a misspelt option must not run the command with defaults, or
        // leave its value behind as a positional (`--saveas x.ecproj` opening x.ecproj).
        if !unknown.is_empty() {
            let s = if unknown.len() == 1 { "" } else { "s" };
            return Err(format!("unknown option{s} {}", unknown.join(", ")));
        }
        let mut a = Args { pos, opts, project: None };
        a.project = match a.opt("--project") {
            Some(p) => Some(p.to_string()),
            None => a.pos.iter().position(|x| x.ends_with(".ecproj")).map(|i| a.pos.remove(i)),
        };
        Ok(a)
    }
    fn flag(&self, k: &str) -> bool {
        self.opts.iter().any(|(o, _)| o == k)
    }
    /// Every value of a repeatable option, in order.
    fn opts(&self, k: &str) -> Vec<&str> {
        self.opts.iter().filter(|(o, _)| o == k).filter_map(|(_, v)| v.as_deref()).collect()
    }
    fn opt(&self, k: &str) -> Option<&str> {
        self.opts.iter().rev().find(|(o, _)| o == k).and_then(|(_, v)| v.as_deref())
    }
    fn num(&self, k: &str) -> Result<Option<f64>, String> {
        self.opt(k).map(|v| v.parse::<f64>().map_err(|_| format!("{k}: not a number: {v}"))).transpose()
    }
}

/// A comp/layer reference: number → id, `-` → none (active), else a name / `#n`.
fn reference(s: &str) -> Option<Value> {
    match s {
        "-" | "" => None,
        _ => Some(s.parse::<u64>().map(Value::from).unwrap_or_else(|_| json!(s))),
    }
}

/// JSON if it parses, else the bare string.
fn value_arg(s: &str) -> Value {
    serde_json::from_str(s).unwrap_or_else(|_| json!(s))
}

/// The command line as text. `std::env::args` panics on an argument that is not Unicode (a
/// Latin-1 file name on Linux). Every argument is used as a string, and a lossy copy would read or
/// write another file than the one named, so such an argument is a usage error naming it.
fn utf8_args(raw: impl IntoIterator<Item = std::ffi::OsString>) -> Result<Vec<String>, String> {
    raw.into_iter().map(|a| a.into_string().map_err(|a| format!("argument `{}` is not valid Unicode", a.to_string_lossy()))).collect()
}

fn main() {
    // Warnings and errors to standard error (`RUST_LOG` overrides), so a GPU that declines
    // frames or runs out of memory says so instead of silently rendering on the CPU.
    effectcraft_engine::logging::install_with("warn");
    let raw = match utf8_args(std::env::args_os().skip(1)) {
        Ok(raw) => raw,
        Err(e) => fail_usage(&e),
    };
    // The Launcher's Nightly profile flags belong to the desktop app only. Refuse them before any
    // argument is parsed, so no script can drive a profile outside the Launcher's control (exit 2).
    // Written without a leading `--` in the literal so the option table stays the one place that
    // declares options (`every_option_read_is_declared`).
    const DESKTOP_PROFILE_FLAGS: [&str; 2] = ["launch-profile", "profile-root"];
    if let Some(flag) =
        raw.iter().find(|a| a.starts_with('-') && DESKTOP_PROFILE_FLAGS.iter().any(|name| a.trim_start_matches('-').split('=').next() == Some(*name)))
    {
        fail_usage(&format!("`{flag}` selects the desktop Nightly profile; effectcraft-cli has no launch profile"));
    }
    if matches!(raw.first().map(String::as_str), Some("--version" | "-V" | "version")) {
        say!("effectcraft-cli {}", env!("CARGO_PKG_VERSION"));
        return;
    }
    if raw.is_empty() || raw.iter().any(|a| a == "-h" || a == "--help") {
        say!("{USAGE}");
        std::process::exit(if raw.is_empty() { 2 } else { 0 });
    }
    let mut args = match Args::parse(raw) {
        Ok(a) => a,
        Err(e) => fail_usage(&e),
    };
    let json_out = args.flag("--json");
    if args.pos.is_empty() {
        fail_usage("missing subcommand");
    }
    let cmd = args.pos.remove(0);
    let progress = cmd == "render" && piped_progress(&args);
    match run(&cmd, &args, json_out) {
        Ok(()) if stdout_broken() => std::process::exit(1),
        Ok(()) => {}
        Err(Failure::Usage(e)) => fail_usage(&diagnostic(e, progress)),
        Err(Failure::Error(e)) => {
            if json_out {
                say!("{}", json!({"error": e}));
            }
            let e = diagnostic(e, progress);
            let detail = e.strip_prefix(&format!("{cmd}: ")).unwrap_or(&e);
            note!("effectcraft-cli {cmd}: {detail}");
            std::process::exit(1);
        }
    }
}

fn fail_usage(e: &str) -> ! {
    note!("effectcraft-cli: {e}\n{USAGE}");
    std::process::exit(2)
}

enum Failure {
    Usage(String),
    Error(String),
}
impl Failure {
    /// The message, without the usage hint.
    fn message(self) -> String {
        match self {
            Failure::Usage(m) | Failure::Error(m) => m,
        }
    }
}
impl From<effectcraft_automation::Error> for Failure {
    fn from(e: effectcraft_automation::Error) -> Self {
        Failure::Error(e.to_string())
    }
}
impl From<String> for Failure {
    fn from(e: String) -> Self {
        Failure::Error(e)
    }
}

/// Most bytes `run --commands` reads from a file or standard input: the steps are untrusted input.
const MAX_COMMANDS_BYTES: u64 = 64 * 1024 * 1024;
/// Most steps one `run --commands` takes.
const MAX_COMMANDS_STEPS: usize = 100_000;

/// The text of `--commands source`: the file `source`, or standard input for `-`, refused past
/// [`MAX_COMMANDS_BYTES`]. This reader, [`parse_commands`] and [`command_step`] are ported from
/// vectorcraft-cli's (storytold/vectorcraft#3630), with a tuple in place of its `Step` enum.
fn read_commands(source: &str) -> Result<String, String> {
    use std::io::Read;
    let mut bytes = vec![];
    let read = if source == "-" {
        std::io::stdin().lock().take(MAX_COMMANDS_BYTES + 1).read_to_end(&mut bytes)
    } else {
        std::fs::File::open(source).and_then(|f| f.take(MAX_COMMANDS_BYTES + 1).read_to_end(&mut bytes))
    };
    read.map_err(|e| format!("--commands {source}: {e}"))?;
    if bytes.len() as u64 > MAX_COMMANDS_BYTES {
        return Err(format!("--commands {source}: more than {} MiB of steps", MAX_COMMANDS_BYTES / (1024 * 1024)));
    }
    String::from_utf8(bytes).map_err(|_| format!("--commands {source}: not UTF-8 text"))
}

/// The steps of `--commands source` from its `text`: a JSON array of `{"command": ID, "params":
/// {…}}` objects (`"id"` may stand for `"command"`), or one such object per line (JSON Lines, blank
/// lines skipped). `first` is the run's index of the first of them, which an error names with the
/// entry's place in the text.
fn parse_commands(source: &str, text: &str, first: usize) -> Result<Vec<(String, Value)>, String> {
    // Notepad on Windows starts UTF-8 files with a byte order mark.
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let too_many = || format!("--commands {source}: more than {MAX_COMMANDS_STEPS} steps");
    // Each entry with where it is in the text: its line for JSON Lines.
    let mut entries: Vec<(Option<usize>, Value)> = vec![];
    if text.trim_start().starts_with('[') {
        let v: Value = serde_json::from_str(text).map_err(|e| format!("--commands {source}: {e}"))?;
        let Value::Array(items) = v else { return Err(format!("--commands {source}: not a JSON array")) };
        if items.len() > MAX_COMMANDS_STEPS {
            return Err(too_many());
        }
        entries.extend(items.into_iter().map(|v| (None, v)));
    } else {
        for (n, line) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
            if entries.len() == MAX_COMMANDS_STEPS {
                return Err(too_many());
            }
            let v = serde_json::from_str(line).map_err(|e| format!("--commands {source}: step {} (line {}): {e}", first + entries.len(), n + 1))?;
            entries.push((Some(n + 1), v));
        }
    }
    entries
        .into_iter()
        .enumerate()
        .map(|(k, (line, v))| {
            command_step(v).map_err(|e| {
                let place = line.map_or_else(|| format!("entry {}", k + 1), |l| format!("line {l}"));
                format!("--commands {source}: step {} ({place}): {e}", first + k)
            })
        })
        .collect()
}

/// The command id and params of one `--commands` entry, `{"command": ID, "params": {…}}`.
fn command_step(v: Value) -> Result<(String, Value), String> {
    let Value::Object(mut o) = v else { return Err("a step must be an object such as {\"command\": \"comp.new\", \"params\": {}}".into()) };
    let id = match (o.remove("command"), o.remove("id")) {
        (Some(Value::String(id)), None) | (None, Some(Value::String(id))) => id,
        (Some(_), Some(_)) => return Err("give `command` or `id`, not both".into()),
        (None, None) => return Err("no `command`".into()),
        _ => return Err("`command` must be a string, a command id".into()),
    };
    let params = match o.remove("params") {
        None | Some(Value::Null) => json!({}),
        Some(p @ Value::Object(_)) => p,
        Some(_) => return Err(format!("`params` of {id} must be a JSON object")),
    };
    if let Some(key) = o.keys().next() {
        return Err(format!("unknown key `{key}`: a step has `command` (or `id`) and `params`"));
    }
    Ok((id, params))
}

fn usage_err<T>(m: &str) -> Result<T, Failure> {
    Err(Failure::Usage(m.to_string()))
}

/// Build the backend: a bridge to the app, or a headless session with the requested project.
fn backend(args: &Args, default_demo: bool) -> Result<Backend, Failure> {
    if let Some(addr) = args.opt("--bridge") {
        if args.project.is_some() || args.flag("--demo") {
            return usage_err("--bridge drives the running app's project; use `exec file.open` to open another");
        }
        // The app keeps a per-launch token for its port (#2122); read again on every connection.
        let sign_in = effectcraft_automation::SignIn::Control(effectcraft_automation::control_token::app(
            effectcraft_host::config_dir,
            effectcraft_host::app_dirs::current().mode == effectcraft_host::app_dirs::Mode::Platform,
        ));
        return Ok(Backend::bridge(addr, sign_in)?);
    }
    let mut b = Backend::headless(session(args)?);
    open_start_project(&mut b, args, default_demo)?;
    Ok(b)
}

/// Opens `--project`, or the demo project with `--demo` (or by default), through `b`'s checks.
fn open_start_project(b: &mut Backend, args: &Args, default_demo: bool) -> Result<(), Failure> {
    if let Some(p) = &args.project {
        b.exec("file.open", json!({"path": p}))?;
    } else if args.flag("--demo") || (default_demo && !args.flag("--empty")) {
        b.exec("file.openDemoProject", json!({}))?;
    }
    Ok(())
}

/// A wired session whose caches share the budget of the installed RAM (#3941); `--gpu` attaches
/// the GPU compositor (renders then follow the project's renderer setting, GPU Acceleration by
/// default).
fn session(args: &Args) -> Result<effectcraft_engine::Session, Failure> {
    wired_session(args.flag("--autosave"), args.flag("--gpu"))
}

/// [`session`] for `--autosave` and `--gpu` as given.
fn wired_session(autosave: bool, gpu: bool) -> Result<effectcraft_engine::Session, Failure> {
    let mut s = effectcraft_host::headless_session();
    if autosave {
        let dir = effectcraft_host::config_dir().ok_or_else(|| Failure::Error("--autosave: no config directory; set EFFECTCRAFT_CONFIG_DIR".into()))?;
        // Read only auto-save settings. Opting in must not change headless rendering or load
        // the desktop's models, shortcuts, disk cache or recovery sentinel.
        use effectcraft_engine::config::ConfigStore;
        let config = effectcraft_engine::config::DirConfig::new(dir);
        if let Some(text) = config.read(effectcraft_engine::prefs::PREFS_FILE) {
            s.prefs.auto_save = effectcraft_engine::prefs::Prefs::from_json(&text).auto_save;
        }
        s.prefs.normalize();
    }
    if gpu {
        let g = effectcraft_gpu::Gpu::try_headless().map_err(|e| Failure::Error(format!("--gpu: no usable GPU adapter ({e})")))?;
        s.accel = Some(std::sync::Arc::new(g));
    } else {
        s.accel_note = Some("headless: renders on the CPU unless started with --gpu".into());
    }
    // `EFFECTCRAFT_HELPERS=1` starts the effect helpers as it does for the desktop app, so a
    // project that uses their effects renders them without a scan command first.
    for e in effectcraft_host::start_helpers_if_opted_in(&mut s) {
        note!("effect helpers: {e}");
    }
    Ok(s)
}

/// `--save` / `--save-as` after a mutating command.
fn maybe_save(b: &mut Backend, args: &Args) -> Result<Option<String>, Failure> {
    let r = if let Some(p) = args.opt("--save-as") {
        b.exec("file.saveAs", json!({"path": p}))?
    } else if args.flag("--save") {
        b.exec("file.save", json!({})).map_err(|e| Failure::Error(format!("{e} (use --project F to save in place, or --save-as F)")))?
    } else {
        return Ok(None);
    };
    Ok(r.get("path").and_then(Value::as_str).map(str::to_string).or_else(|| args.opt("--save-as").map(str::to_string)))
}

fn tool(b: &mut Backend, name: &str, a: Value) -> Result<Value, Failure> {
    match tools::run(b, name, &a)? {
        Reply::Json(v) => Ok(v),
        Reply::Image { info, .. } => Ok(info),
    }
}

/// The error bar's lines from an `expr.errors` reply: a render that evaluates a failing
/// expression still succeeds, so `render`, `render-frame` and `script` name what failed (#3444).
/// `Err` holds why the check could not run, so it is reported instead of passing as clean; nothing
/// is printed here, so the caller decides where the warning goes.
type ExpressionCheck = Result<Vec<String>, String>;

fn expression_errors(r: Result<Value, impl std::fmt::Display>) -> ExpressionCheck {
    r.map(|r| r["text"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect()).map_err(|e| e.to_string())
}

/// Every comp's failing expressions at its current time, the check `script` runs once it succeeds
/// (whether it saved through `--save`/`--save-as`, `app.project.save()`, or not at all). It covers
/// the whole project the script leaves behind, including expressions that were already broken: one
/// expression evaluation per comp, no rendering.
/// The first comp whose check can't run stops it: the rest would fail the same way, and one
/// "could not check" warning is clearer than one per comp.
fn project_expression_errors(b: &mut Backend) -> ExpressionCheck {
    let p = match tool(b, "get_project", json!({})) {
        Ok(p) => p,
        Err(Failure::Usage(e) | Failure::Error(e)) => return Err(e),
    };
    let comps: Vec<u64> = p["items"].as_array().into_iter().flatten().filter(|i| i["type"] == "Composition").filter_map(|i| i["id"].as_u64()).collect();
    let mut errors = vec![];
    for id in comps {
        errors.extend(expression_errors(b.exec("expr.errors", json!({"comp": id})))?);
    }
    Ok(errors)
}

/// One stderr line per failing expression, or one line saying the check could not run; the exit
/// code stays 0 so existing callers keep working. With `--progress` (`one_line`), line breaks in the
/// message become spaces, like the render's other diagnostics.
fn warn_expression_errors(check: &ExpressionCheck, one_line: bool) {
    match check {
        Ok(errors) => {
            for e in errors {
                note!("warning: expression error: {}", diagnostic(e.clone(), one_line));
            }
        }
        Err(e) => note!("warning: could not check expressions: {}", diagnostic(e.clone(), one_line)),
    }
}

/// `script FILE.jsx [project]` / `script --eval CODE`: run JavaScript against a headless session
/// (an empty project unless one is given, or `--demo`) or the running app (`--bridge`).
fn script_cmd(args: &Args, json_out: bool) -> Result<(), Failure> {
    let (code, name) = match (args.opt("--eval"), args.pos.first()) {
        (Some(c), _) => (c.to_string(), "eval".to_string()),
        (None, Some(f)) => (std::fs::read_to_string(f).map_err(|e| Failure::Error(format!("cannot read {f}: {e}")))?, f.clone()),
        (None, None) => return usage_err("script needs a .jsx/.js file or --eval CODE"),
    };
    let _lock = project_lock::for_save(args)?;
    let mut b = backend(args, false)?;
    let r = b.exec("script.run", json!({"code": code, "name": name}))?;
    let saved = maybe_save(&mut b, args)?;
    let check = if r["error"].is_null() { project_expression_errors(&mut b) } else { Ok(vec![]) };
    let errors = check.clone().unwrap_or_default();
    if json_out {
        let mut o = r.clone();
        if let Some(p) = &saved {
            o["saved"] = json!(p);
        }
        if !errors.is_empty() {
            o["expressionErrors"] = json!(errors);
        }
        emit(&o, true);
    } else {
        if let Some(out) = r["output"].as_str().filter(|o| !o.is_empty()) {
            say!("{out}");
        }
        if !r["result"].is_null() && r["error"].is_null() {
            say!("{}", r["result"]);
        }
        if let Some(p) = saved {
            note!("saved {p}");
        }
    }
    // After the script's own output, so a warning (or "could not check") doesn't land above it.
    warn_expression_errors(&check, false);
    if let Some(e) = r.get("error").filter(|e| !e.is_null()) {
        let pos = match (e["line"].as_u64(), e["column"].as_u64()) {
            (Some(l), Some(c)) => format!(":{l}:{c}"),
            (Some(l), None) => format!(":{l}"),
            _ => String::new(),
        };
        let msg = format!("{}{pos}: {}", e["file"].as_str().unwrap_or(&name), e["message"].as_str().unwrap_or("script error"));
        if json_out {
            std::process::exit(1);
        }
        return Err(Failure::Error(msg));
    }
    Ok(())
}

/// `replay SCRIPT.jsonl`: run a repro script against a headless session (its start line picks
/// the project) and report every step. Exits 1 when the replay fails.
fn replay_cmd(args: &Args, json_out: bool) -> Result<(), Failure> {
    use effectcraft_engine::replay;
    let Some(file) = args.pos.first() else { return usage_err("replay needs a .jsonl script") };
    if args.opt("--bridge").is_some() || args.project.is_some() || args.flag("--demo") || args.flag("--empty") {
        return usage_err("replay runs headless from the script's start line ({\"start\": \"new\" | \"demo\" | {\"project\": path}})");
    }
    use std::io::Read;
    let path = std::path::Path::new(file);
    let input = std::fs::File::open(path).map_err(|e| Failure::Error(format!("cannot read {file}: {e}")))?;
    // Bound the read itself: metadata can be stale or describe a pipe rather than its contents.
    let mut script = String::new();
    input.take(replay::MAX_SCRIPT_BYTES as u64 + 1).read_to_string(&mut script).map_err(|e| Failure::Error(format!("cannot read {file}: {e}")))?;
    if script.len() > replay::MAX_SCRIPT_BYTES {
        return Err(Failure::Error(format!("{file} is larger than {} MB", replay::MAX_SCRIPT_BYTES >> 20)));
    }
    let mut s = session(args)?;
    let opts = replay::Options { keep_going: args.flag("--keep-going"), base_dir: path.parent().map(std::path::Path::to_path_buf) };
    let report = replay::run(&mut s, &script, &opts);
    if json_out {
        emit(&serde_json::to_value(&report).unwrap_or_else(|e| json!({"error": e.to_string()})), true);
    } else {
        for st in &report.steps {
            let what = st.command.as_deref().unwrap_or(st.kind);
            match (&st.error, st.ok) {
                (None, _) => say!("line {:>4}  ok    {what}", st.line),
                (Some(e), true) => say!("line {:>4}  ok    {what} (tolerated error: {e})", st.line),
                (Some(e), false) => say!("line {:>4}  FAIL  {what}: {e}", st.line),
            }
        }
    }
    let Some(first) = &report.first_failure else {
        if !json_out {
            say!("replay ok: {} steps", report.steps.len());
        }
        return Ok(());
    };
    let msg = format!(
        "failed at line {} ({}){}: {}{}",
        first.line,
        first.command.as_deref().unwrap_or(first.kind),
        if report.panicked { ", a command panicked" } else { "" },
        first.error.as_deref().unwrap_or(""),
        if report.skipped > 0 { format!(" ({} later steps not run)", report.skipped) } else { String::new() }
    );
    if json_out {
        note!("effectcraft-cli replay: {msg}");
        std::process::exit(1);
    }
    Err(Failure::Error(msg))
}

/// Print a result: compact JSON with `--json`, else pretty JSON.
fn emit(v: &Value, json_out: bool) {
    if json_out {
        say!("{v}");
    } else {
        say!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
    }
}

fn run(cmd: &str, args: &Args, json_out: bool) -> Result<(), Failure> {
    if args.flag("--autosave") && cmd != "mcp" {
        return usage_err("--autosave is only supported by mcp");
    }
    template::validate(cmd, args)?;
    match cmd {
        "render" => render(args, json_out)?,
        "bench" => bench_cmd(args)?,
        "info" => {
            let mut b = backend(args, true)?;
            let p = tool(&mut b, "get_project", json!({}))?;
            let comp = tool(&mut b, "get_comp", json!({})).ok();
            let info = json!({
                "version": env!("CARGO_PKG_VERSION"),
                "mode": if b.is_bridge() { "bridge" } else { "headless" },
                "commands": effectcraft_engine::command_specs().len(),
                "effects": effectcraft_engine::effects::registry().len(),
                "project": p,
                "activeComp": comp,
            });
            if json_out {
                emit(&info, true);
            } else {
                say!(
                    "EffectCraft {} ({}), {} commands, {} effects",
                    info["version"].as_str().unwrap_or(""),
                    info["mode"].as_str().unwrap_or(""),
                    info["commands"],
                    info["effects"]
                );
                say!("project: {}", p["path"].as_str().unwrap_or("(unsaved)"));
                for i in p["items"].as_array().into_iter().flatten() {
                    say!("  item {:>3}  {:<12} {}", i["id"], i["type"].as_str().unwrap_or(""), i["name"].as_str().unwrap_or(""));
                }
                if let Some(c) = comp {
                    say!(
                        "active comp {} \"{}\" {}x{} @ {} fps, {} s",
                        c["id"],
                        c["name"].as_str().unwrap_or(""),
                        c["width"],
                        c["height"],
                        c["frameRate"],
                        c["duration"]
                    );
                    for l in c["layers"].as_array().into_iter().flatten() {
                        say!("  #{:<3} id {:<4} {:<10} {}", l["index"], l["id"], l["type"].as_str().unwrap_or(""), l["name"].as_str().unwrap_or(""));
                    }
                }
            }
        }
        "commands" => list_commands_cmd(args, json_out)?,
        "exec" if args.flag("--list") => list_commands_cmd(args, json_out)?,
        "script" => script_cmd(args, json_out)?,
        "replay" => replay_cmd(args, json_out)?,
        "exec" => {
            let Some(id) = args.pos.first().cloned() else { return usage_err("exec needs a command id") };
            let params = match (args.opt("--params"), args.pos.get(1).map(String::as_str)) {
                (Some(p), _) | (None, Some(p)) => serde_json::from_str(p).map_err(|e| Failure::Usage(format!("params are not valid JSON: {e}")))?,
                (None, None) => json!({}),
            };
            let _lock = project_lock::for_save(args)?;
            let mut b = backend(args, true)?;
            let r = b.exec(&id, params)?;
            if let Some(e) = failed_render(&id, &r) {
                return Err(Failure::Error(e));
            }
            let saved = maybe_save(&mut b, args)?;
            emit(&with_saved(r, saved), json_out);
        }
        "run" => {
            let mut pairs = args.pos.clone();
            // Windows caps a command line at 32 767 characters: long batches come from a file.
            if let Some(f) = args.opt("--args-file") {
                let text = std::fs::read_to_string(f).map_err(|e| Failure::Usage(format!("--args-file {f}: {e}")))?;
                pairs.extend(text.lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from));
            }
            let sources = args.opts("--commands");
            if pairs.is_empty() && sources.is_empty() {
                return usage_err("run needs <command-id> [<json>] pairs or --commands FILE|-");
            }
            let mut steps = vec![];
            let mut i = 0;
            while i < pairs.len() {
                let id = pairs[i].clone();
                let params = match pairs.get(i + 1).filter(|p| p.trim_start().starts_with('{')) {
                    Some(p) => {
                        i += 1;
                        serde_json::from_str(p).map_err(|e| Failure::Usage(format!("{id}: params are not valid JSON: {e}")))?
                    }
                    None => json!({}),
                };
                i += 1;
                steps.push((id, params));
            }
            if sources.iter().filter(|s| **s == "-").count() > 1 {
                return usage_err("--commands - is given twice: standard input is read once");
            }
            for &source in &sources {
                let text = read_commands(source).map_err(Failure::Usage)?;
                steps.extend(parse_commands(source, &text, steps.len()).map_err(Failure::Usage)?);
            }
            if steps.is_empty() {
                return Err(Failure::Usage(format!("--commands {}: no commands", sources.join(", "))));
            }
            let _lock = project_lock::for_save(args)?;
            let mut b = backend(args, true)?;
            let mut results = vec![];
            // The step's index closes the message: a generated list repeats ids, and callers match
            // the leading `<id>: `.
            for (n, (id, params)) in steps.into_iter().enumerate() {
                let r = b.exec(&id, params).map_err(|e| Failure::Error(format!("{id}: {e} (step {n})")))?;
                if let Some(e) = failed_render(&id, &r) {
                    return Err(Failure::Error(format!("{id}: {e} (step {n})")));
                }
                if !json_out {
                    emit(&r, false);
                }
                results.push(json!({"command": id, "result": r}));
            }
            let saved = maybe_save(&mut b, args)?;
            if json_out {
                emit(&with_saved(json!(results), saved), true);
            }
        }
        "props" => {
            let [comp, layer] = positional::<2>(args, "props <comp> <layer>")?;
            let mut b = backend(args, true)?;
            let a = json!({"comp": reference(&comp), "layer": reference(&layer), "flat": args.flag("--flat") || !json_out, "time": args.num("--time")?, "depth": args.num("--depth")?});
            let v = tool(&mut b, "get_layer", a)?;
            if json_out {
                emit(&v, true);
            } else {
                say!("layer {} \"{}\" ({}) at {} s", v["id"], v["name"].as_str().unwrap_or(""), v["type"].as_str().unwrap_or(""), v["time"]);
                for p in v["properties"].as_array().into_iter().flatten() {
                    let mut extra = String::new();
                    if let Some(k) = p.get("keys") {
                        extra += &format!("  [{k} keys]");
                    }
                    if let Some(e) = p.get("expression").and_then(Value::as_str) {
                        extra += &format!("  expr: {e}");
                    }
                    say!("  {:<44} {:<8} {}{extra}", p["path"].as_str().unwrap_or(""), p["type"].as_str().unwrap_or(""), value_text(p));
                }
            }
        }
        "get" => {
            let [comp, layer, path] = positional::<3>(args, "get <comp> <layer> <path>")?;
            let mut b = backend(args, true)?;
            let v = tool(&mut b, "get_property", json!({"comp": reference(&comp), "layer": reference(&layer), "path": path, "time": args.num("--time")?}))?;
            emit(&v, json_out);
        }
        "set" => {
            let expr = args.opt("--expression").map(str::to_string);
            let need = if expr.is_some() { 3 } else { 4 };
            if args.pos.len() < need {
                return usage_err("set <comp> <layer> <path> <value> [--time S] [--expression E]");
            }
            let (comp, layer, path) = (args.pos[0].clone(), args.pos[1].clone(), args.pos[2].clone());
            let value = args.pos.get(3).map(|v| value_arg(v));
            let _lock = project_lock::for_save(args)?;
            let mut b = backend(args, true)?;
            let a =
                json!({"comp": reference(&comp), "layer": reference(&layer), "path": path, "value": value, "time": args.num("--time")?, "expression": expr});
            let v = tool(&mut b, "set_property", a)?;
            let saved = maybe_save(&mut b, args)?;
            emit(&with_saved(v, saved), json_out);
        }
        "render-frame" | "frame" => {
            let mut b = if args.opt("--template").is_some() {
                let mut s = session(args)?;
                template::prepare(&mut s, args)?;
                Backend::headless(s)
            } else {
                backend(args, true)?
            };
            let comp = args.opt("--comp").and_then(reference);
            let mut time = args.num("--time")?;
            let mut max_side = args.num("--max-side")?.map(|m| m as u32).unwrap_or(0);
            let needs_info = args.opt("--frame").is_some() || args.opt("--scale").is_some();
            if needs_info {
                let c = tool(&mut b, "get_comp", json!({"comp": comp}))?;
                if let Some(f) = args.num("--frame")? {
                    time = Some(f / c["frameRate"].as_f64().unwrap_or(30.0));
                }
                if let Some(k) = args.num("--scale")? {
                    let long = c["width"].as_f64().unwrap_or(0.0).max(c["height"].as_f64().unwrap_or(0.0));
                    max_side = (long * k).round().max(1.0) as u32;
                }
            }
            let out = args.opt("--out").unwrap_or("frame.png").to_string();
            let t0 = std::time::Instant::now();
            let f = b.render_to_file(comp.as_ref(), time, max_side, args.flag("--transparent"), &out)?;
            let ms = t0.elapsed().as_secs_f64() * 1000.0;
            let mut info = json!({"path": out, "comp": f.comp, "time": f.time, "width": f.width, "height": f.height, "ms": (ms * 10.0).round() / 10.0});
            let errors = frame_expression_errors(&mut b, f.expression_errors, &f.comp, f.time);
            if !errors.is_empty() {
                info["expressionErrors"] = json!(errors);
            }
            if json_out {
                emit(&info, true);
            } else {
                note!("rendered {}x{} at {:.3}s in {ms:.1} ms -> {out}", f.width, f.height, f.time);
            }
        }
        "mcp" => {
            if args.flag("--autosave") && args.opt("--bridge").is_some() {
                return usage_err("--autosave is for headless MCP; the bridged app owns its auto-saves");
            }
            let server = McpServer::new(mcp_backend(args)?);
            let mut server = if args.flag("--autosave") {
                let root =
                    effectcraft_host::config_dir().ok_or_else(|| Failure::Error("--autosave: no config directory; set EFFECTCRAFT_CONFIG_DIR".into()))?;
                server.with_autosave(&root)?
            } else {
                server
            };
            // A client that closes its end of stdout has ended the session.
            match server.serve_stdio() {
                Err(e) if e.kind() != std::io::ErrorKind::BrokenPipe => return Err(e.to_string().into()),
                _ => {}
            }
        }
        other => return usage_err(&format!("unknown subcommand `{other}`")),
    }
    Ok(())
}

/// Where `mcp` runs its tools. Plain `mcp`: the open window while the ArtCraft Launcher's switch
/// lets agents use EffectCraft, otherwise a session without a window, looked up before every call
/// (`effectcraft_automation::agents`). `--headless`, `--autosave` and the project options (`--project`,
/// `--demo`, `--empty`) always run headless; `--bridge PORT` (deprecated) drives one
/// `effectcraft --control PORT`.
fn mcp_backend(args: &Args) -> Result<Backend, Failure> {
    use effectcraft_automation::agents::{self, LiveConfig};
    let roots = |r: Vec<&str>| r.into_iter().map(std::path::PathBuf::from).collect::<Vec<_>>();
    let (read, write) = (roots(args.opts("--automation-read-root")), roots(args.opts("--automation-write-root")));
    let when_closed = match args.opt("--when-closed") {
        Some(v) => Some(
            craft_control::agents::WhenAppClosed::parse(v)
                .ok_or_else(|| Failure::Usage(format!("--when-closed takes launch, headless or error, not `{v}`")))?,
        ),
        None => None,
    };
    let headless = args.flag("--headless") || args.flag("--autosave") || args.project.is_some() || args.flag("--demo") || args.flag("--empty");
    if args.opt("--bridge").is_some() {
        if args.flag("--headless") || when_closed.is_some() {
            return usage_err("--bridge drives one running app: it can't be combined with --headless or --when-closed");
        }
        note!(
            "effectcraft-cli: `mcp --bridge` is deprecated and will be removed: plain `mcp` finds the open EffectCraft window by itself while the ArtCraft Launcher's Settings > AI agents switch lets agents use EffectCraft"
        );
    } else if headless && when_closed.is_some() {
        return usage_err("--when-closed is for a session that may use the open window: --headless, --autosave and the project options always run without it");
    }
    let config_dir = effectcraft_host::config_dir();
    if config_dir.is_none() && when_closed.is_some_and(|w| w != craft_control::agents::WhenAppClosed::Headless) {
        return Err(Failure::Error(
            "--when-closed launch and error need EffectCraft's settings folder to find the open window, and there is none: set EFFECTCRAFT_CONFIG_DIR, or use --when-closed headless".into(),
        ));
    }
    // With agents let in, a session that can't read the agent settings mustn't quietly run
    // without their folders.
    if config_dir.is_none() && args.opt("--bridge").is_none() && !headless && when_closed.is_none() && agents::allowed_now() {
        return Err(Failure::Error(
            "EffectCraft has no settings folder, so plain mcp can't read the agent settings: set EFFECTCRAFT_CONFIG_DIR, or use --headless with --automation-read-root / --automation-write-root".into(),
        ));
    }
    let (true, Some(config_dir)) = (args.opt("--bridge").is_none() && !headless, config_dir) else {
        if args.opt("--bridge").is_some() {
            let mut b = backend(args, false)?;
            // The deprecated bridge keeps its old rule (the app it drives decides), confined only
            // when roots are given.
            if !read.is_empty() || !write.is_empty() {
                b.confine(effectcraft_automation::confine::Confinement::new(&read, &write)?);
            }
            return Ok(b);
        }
        // A headless session reaches only the automation roots, as in every Craft app's `mcp`: a
        // direction without a root grants nothing. Confined before `--project` opens, so the
        // start project must lie inside them too.
        let mut b = Backend::headless(session(args)?);
        {
            let mut read = read;
            // `--autosave` sessions recover from their checkpoints (open_project latestPath), so
            // they may read them.
            if let (true, Some(root), Some(s)) = (args.flag("--autosave"), effectcraft_host::config_dir(), b.session()) {
                let folder = effectcraft_automation::autosave_folder(&root, &s.prefs);
                std::fs::create_dir_all(&folder).map_err(|e| Failure::Error(format!("MCP auto-save in {}: {e}", folder.display())))?;
                read.push(folder);
            }
            b.confine(effectcraft_automation::confine::Confinement::new(&read, &write)?);
        }
        open_start_project(&mut b, args, false)?;
        return Ok(b);
    };
    if write.len() > 1 {
        return usage_err("plain mcp takes one --automation-write-root; several need --headless");
    }
    let gpu = args.flag("--gpu");
    let headless_session: agents::HeadlessFn =
        Box::new(move || Ok(Backend::headless(wired_session(false, gpu).map_err(|e| effectcraft_automation::Error::Other(e.message()))?)));
    let mut cfg = LiveConfig::new(config_dir, headless_session);
    cfg.when_closed = when_closed;
    cfg.read_roots = read;
    cfg.write_root = write.into_iter().next();
    cfg.launch = std::env::current_exe().ok().and_then(|cli| craft_control::agents::launcher(&cli, agents::APP_EXE));
    Ok(agents::live(cfg)?)
}

fn positional<const N: usize>(args: &Args, usage: &str) -> Result<[String; N], Failure> {
    if args.pos.len() < N {
        return usage_err(usage);
    }
    Ok(std::array::from_fn(|i| args.pos[i].clone()))
}

/// `renderQueue.render` reports a failed item in its result, not as an error. Under `run`/`exec`
/// that item fails the command (#1426), as it fails `render --queue`.
fn failed_render(id: &str, r: &Value) -> Option<String> {
    if id != "renderQueue.render" {
        return None;
    }
    let failed: Vec<String> = r["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|i| Some(format!("{}: {}", i["compName"].as_str().unwrap_or("?"), i["status"].get("Failed")?.as_str().unwrap_or("failed"))))
        .collect();
    (!failed.is_empty()).then(|| failed.join("; "))
}

fn with_saved(v: Value, saved: Option<String>) -> Value {
    match saved {
        None => v,
        Some(p) => json!({"result": v, "saved": p}),
    }
}

/// A relative `--out` is relative to the working directory, like `--project` and every other CLI
/// path. The Render Queue alone would resolve it against the project's folder.
fn from_cwd(path: &str) -> Result<String, Failure> {
    std::path::absolute(path).map(|p| p.to_string_lossy().into_owned()).map_err(|e| Failure::Error(format!("render: cannot resolve --out {path}: {e}")))
}

fn piped_progress(args: &Args) -> bool {
    args.flag("--progress") && !std::io::IsTerminal::is_terminal(&std::io::stderr())
}

// Project names, paths and engine errors can span lines, including before a queue
// starts. Keep them inside a single diagnostic on the progress stream only.
fn diagnostic(text: String, progress: bool) -> String {
    if progress { text.replace(['\r', '\n'], " ") } else { text }
}

/// `render`: queue `--comp` (or the active comp) with the given settings unless `--queue`, then
/// render the queue with a progress line on stderr. Fails if any item fails.
fn render(args: &Args, json_out: bool) -> Result<(), Failure> {
    use effectcraft_engine::project::render_queue::{OutputFormat, RenderStatus};
    let progress = piped_progress(args);
    if args.opt("--bridge").is_some() {
        return usage_err("render runs headless; use `exec renderQueue.add` / `renderQueue.render` with --bridge");
    }
    let mut s = session(args)?;
    if let Some(gpu) = &s.accel {
        note!("GPU adapter: {}", gpu.name());
    }
    if args.opt("--template").is_some() {
        template::prepare(&mut s, args)?;
    } else if let Some(p) = &args.project {
        s.execute("file.open", json!({"path": p})).map_err(|e| Failure::Error(e.to_string()))?;
    } else if args.flag("--demo") || !args.flag("--empty") {
        s.execute("file.openDemoProject", json!({})).map_err(|e| Failure::Error(e.to_string()))?;
    }
    let err = |e: effectcraft_engine::EngineError| match e {
        effectcraft_engine::EngineError::BadParams { cmd, msg } if cmd == "renderQueue.add" && msg.starts_with("format: ") => {
            Failure::Error(format!("render: invalid parameters: {msg}"))
        }
        other => Failure::Error(other.to_string()),
    };
    if !args.flag("--queue") {
        let Some(out) = args.opt("--out") else { return usage_err("render: --out FILE is required (or --queue)") };
        let out = &from_cwd(out)?;
        let mut p = json!({"output": out});
        if let Some(c) = args.opt("--comp") {
            p["comp"] = json!(c);
        }
        let ext = std::path::Path::new(out).extension().map(|e| e.to_string_lossy().to_string());
        if let Some(f) = args.opt("--format").map(str::to_string).or(ext) {
            p["format"] = json!(f);
        }
        match (args.num("--start")?, args.num("--end")?) {
            (None, None) => p["timeSpan"] = json!(if args.flag("--work-area") { "workArea" } else { "comp" }),
            (a, b) => {
                p["start"] = json!(a.unwrap_or(0.0));
                if let Some(b) = b {
                    p["end"] = json!(b);
                }
            }
        }
        if let Some(v) = args.num("--fps")? {
            p["frameRate"] = json!(v);
        }
        if let Some(r) = args.opt("--resolution").or(args.opt("--scale")) {
            p["resolution"] = r.parse::<f64>().map(|v| json!(v)).unwrap_or(json!(r));
        }
        for (flag, key) in [("--quality", "quality"), ("--channels", "channels"), ("--prores", "proresProfile"), ("--audio", "audio")] {
            if let Some(v) = args.opt(flag) {
                p[key] = json!(v);
            }
        }
        if let Some(v) = args.num("--jpeg-quality")? {
            p["quality"] = json!(v);
        }
        if let Some(v) = args.num("--bitrate")? {
            p["bitrate"] = json!(v);
            // VP9 WebM encodes by quality unless told to target the bitrate (#440).
            // The format parser decides what is WebM, so its aliases (`vp9`, `webmvp9opus`) count.
            if p["format"].as_str().and_then(OutputFormat::from_name) == Some(OutputFormat::WebM) {
                p["webmBitrate"] = json!(true);
            }
        }
        for (flag, key) in [
            ("--profile", "profile"),
            ("--level", "level"),
            ("--rate-control", "rateControl"),
            ("--webm-codec", "webmCodec"),
            ("--opus-app", "opusApplication"),
            ("--exr-compression", "exrCompression"),
            ("--exr-depth", "exrBitDepth"),
        ] {
            if let Some(v) = args.opt(flag) {
                p[key] = json!(v);
            }
        }
        for (flag, key) in [("--video-quality", "quality"), ("--keyint", "keyframeInterval"), ("--audio-bitrate", "audioBitrate")] {
            if let Some(v) = args.num(flag)? {
                p[key] = json!(v);
            }
        }
        // Render exactly this item: unqueue whatever the project's queue already holds.
        for k in 0..s.project.render_queue.len() {
            let _ = s.execute("renderQueue.setRender", json!({"index": k + 1, "render": false}));
        }
        let r = s.execute("renderQueue.add", p).map_err(err)?;
        let description = format!(
            "{} → {} ({}×{}, {} frames, {})",
            r["compName"].as_str().unwrap_or("?"),
            r["outputPath"].as_str().unwrap_or("?"),
            r["width"],
            r["height"],
            r["frames"],
            r["outputModuleSummary"].as_str().unwrap_or("")
        );
        if progress {
            note!("render: {}", diagnostic(description, progress));
        } else {
            note!("{description}");
        }
    }
    refuse_missing_effects(&s, args)?;
    let attempted: std::collections::HashSet<u64> = s.project.render_queue.iter().filter(|i| i.is_queued()).map(|i| i.id).collect();
    let started = std::time::Instant::now();
    s.execute("renderQueue.render", json!({"wait": false, "allowMissing": args.flag("--allow-missing")})).map_err(err)?;
    let total = wait_for_render(&mut s, &attempted, progress, started);
    let mut results = vec![];
    let mut failed = vec![];
    let mut checks = vec![];
    for it in s.project.render_queue.iter().filter(|i| attempted.contains(&i.id)) {
        let name = s.project.item(it.comp).map(|i| i.name.clone()).unwrap_or_else(|| "?".into());
        match &it.status {
            RenderStatus::Done => {
                note!(
                    "done: {}",
                    diagnostic(format!("{name} → {} in {:.2}s", it.last_output.as_deref().unwrap_or("?"), it.render_time.unwrap_or(0.0)), progress)
                );
                if let Some(t) = &it.last_timing {
                    note!("timing: {}", diagnostic(t.summary(), progress));
                }
                results.push(json!({"comp": name, "output": it.last_output, "seconds": it.render_time, "timing": it.last_timing, "timingSummary": it.last_timing.as_ref().map(|t| t.summary())}));
                // Besides what the render itself hit, the syntax errors that disabled an expression, read
                // at the first output frame (on the frame grid, at or after the span's start).
                let start = s.project.comp(it.comp).map(|c| it.settings.frame_time(c, 0).seconds()).unwrap_or(0.0);
                checks.push((results.len() - 1, it.id, it.comp.0, start));
            }
            RenderStatus::Failed(e) => failed.push(format!("{name}: {e}")),
            other => failed.push(format!("{name}: {}", other.label())),
        }
    }
    // Checked after the loop, which borrows the queue.
    attach_expression_errors(&mut s, &mut results, checks, progress);
    if !failed.is_empty() {
        return Err(Failure::Error(failed.join("; ")));
    }
    // Encoding or finalizing the file can still fail after the last frame callback.
    if let Some(total) = total {
        note!("progress {total} {total} {:.1} 0.0", started.elapsed().as_secs_f64());
    }
    if json_out {
        emit(&json!({"rendered": results}), true);
    }
    Ok(())
}

/// The syntax errors that disabled an expression, from an `expr.errors` reply: the part of the error
/// bar a render can't hit, as it never evaluates those expressions. `Err` as in [`expression_errors`].
fn syntax_errors(r: Result<Value, impl std::fmt::Display>) -> ExpressionCheck {
    r.map(|r| {
        let text = r["text"].as_array().cloned().unwrap_or_default();
        r["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .zip(text)
            .filter(|(e, _)| e["disabled"] == true)
            .filter_map(|(_, t)| t.as_str().map(str::to_string))
            .collect()
    })
    .map_err(|e| e.to_string())
}

/// After `render-frame`: warn on stderr about each failing expression and return them. What the
/// render hit (`hit`), in every comp it drew, plus the syntax errors that disabled an expression in
/// the rendered comp, which it never evaluates. An app that doesn't name what it hit (an older
/// bridge, `hit` is `None`) gets the rendered comp's own check instead; one without the query gets
/// a "could not check" warning, not a clean result. What the render hit is kept when the syntax
/// check can't run.
fn frame_expression_errors(b: &mut Backend, hit: Option<Vec<String>>, comp: &Value, time: f64) -> Vec<String> {
    let reply = b.exec("expr.errors", json!({"comp": comp, "time": time}));
    let (check, hit) = match hit {
        Some(hit) => (syntax_errors(reply), hit),
        None => (expression_errors(reply), vec![]),
    };
    if let Err(e) = &check {
        note!("warning: could not check expressions: {e}");
    }
    let mut errors = check.unwrap_or_default();
    for e in hit {
        if !errors.contains(&e) {
            errors.push(e);
        }
    }
    for e in &errors {
        note!("warning: expression error: {e}");
    }
    errors
}

/// After `render`: warn on stderr about each failing expression and add `expressionErrors` to the
/// result of the item that hit it. Two sources: the failures the render itself hit on any frame, in
/// any comp it rendered (the session records them as it renders), and the syntax errors that
/// disabled an expression in the item's comp, which a render never evaluates ([`syntax_errors`] of
/// `expr.errors` at its first frame). An expression that fails only where the render doesn't
/// evaluate it (a layer it doesn't draw) isn't reported. Each item lists every failure once, and a
/// failure is warned about once even when several items hit it. `checks` holds each rendered
/// item's (result index, queue item id, comp id, first frame time). With `--progress`
/// (`progress`), line breaks in a warning become spaces.
fn attach_expression_errors(s: &mut effectcraft_engine::Session, results: &mut [Value], checks: Vec<(usize, u64, u64, f64)>, progress: bool) {
    let mut warned = std::collections::HashSet::new();
    let mut checked: std::collections::HashMap<(u64, u64), ExpressionCheck> = std::collections::HashMap::new();
    for (i, item, comp, time) in checks {
        let start =
            checked.entry((comp, time.to_bits())).or_insert_with(|| syntax_errors(s.execute("expr.errors", json!({"comp": comp, "time": time})))).clone();
        let mut errors = start.clone().unwrap_or_default();
        for (_, found) in s.render_expression_errors().iter().filter(|(id, _)| *id == item) {
            for e in found {
                let text = e.describe(&s.project.item(ItemId(e.comp)).map(|c| c.name.clone()).unwrap_or_default());
                if !errors.contains(&text) {
                    errors.push(text);
                }
            }
        }
        if let Err(e) = &start
            && warned.insert(format!("could not check expressions: {e}"))
        {
            warn_expression_errors(&start, progress);
        }
        for e in &errors {
            if warned.insert(e.clone()) {
                note!("warning: expression error: {}", diagnostic(e.clone(), progress));
            }
        }
        if !errors.is_empty()
            && let Some(r) = results.get_mut(i)
        {
            r["expressionErrors"] = json!(errors);
        }
    }
}

fn output_frames(s: &Session, item: &effectcraft_engine::project::render_queue::RenderQueueItem) -> Option<u64> {
    Some(item.settings.frame_count(s.project.comp(item.comp)?).saturating_mul(item.output_modules().count() as u64))
}

fn queue_frames_done(s: &Session, attempted: &std::collections::HashSet<u64>, p: &effectcraft_engine::JobState) -> Option<u64> {
    use effectcraft_engine::project::render_queue::RenderStatus;
    let current = p.current?;
    // The worker accounts for segments that finished between polls. Only add
    // earlier items whose success has reached the project.
    let done = p.completed_output_frames.saturating_add(p.done);
    s.project
        .render_queue
        .iter()
        .take_while(|it| it.id != current)
        .filter(|it| attempted.contains(&it.id) && matches!(it.status, RenderStatus::Done))
        .try_fold(done, |done, it| Some(done.saturating_add(output_frames(s, it)?)))
}

// The worker estimates only its current segment, even for a single output module.
fn queue_remaining(p: &effectcraft_engine::JobState, total: u64) -> Option<f64> {
    p.remaining.filter(|_| p.completed_output_frames == 0 && p.total == total)
}

/// Poll the queue and return the count for a final piped update. The caller
/// emits that update only after checking all item outcomes.
fn wait_for_render(s: &mut Session, attempted: &std::collections::HashSet<u64>, lines: bool, started: std::time::Instant) -> Option<u64> {
    let tty = std::io::IsTerminal::is_terminal(&std::io::stderr());
    // `--progress`: one line per update for a program reading stderr (a terminal gets the live line).
    let mut total = 0u64;
    if lines {
        for it in s.project.render_queue.iter().filter(|i| attempted.contains(&i.id)) {
            if let Some(frames) = output_frames(s, it) {
                total = total.saturating_add(frames);
            }
        }
    }
    let (mut last_line, mut last_done) = (std::time::Instant::now(), None);
    while s.is_rendering() {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if lines
            && last_line.elapsed() >= std::time::Duration::from_millis(250)
            && let Some(p) = s.render_progress()
            && let Some(done) = queue_frames_done(s, attempted, &p)
            && p.total > 0
            && done < total
            && last_done.is_none_or(|last| done > last)
        {
            last_line = std::time::Instant::now();
            last_done = Some(done);
            let remaining = queue_remaining(&p, total);
            let left = remaining.map_or_else(|| "-".to_string(), |r| format!("{r:.1}"));
            note!("progress {done} {total} {:.1} {left}", started.elapsed().as_secs_f64());
        }
        if tty && let Some(p) = s.render_progress() {
            let left = p.remaining.map(|r| format!(", ~{r:.1}s left")).unwrap_or_default();
            let _ = write!(
                std::io::stderr(),
                "
  [{}/{}] frame {}/{}  {:.1}s{left}\x1b[K",
                (p.items_done + 1).min(p.items_total),
                p.items_total,
                p.done,
                p.total,
                p.item_elapsed
            );
        }
        s.poll_render();
    }
    s.poll_render();
    if tty {
        note!();
    }
    (lines && total > 0).then_some(total)
}

/// A render skips an effect nothing provides without an error: refuse that unless it is asked for.
fn refuse_missing_effects(s: &effectcraft_engine::Session, args: &Args) -> Result<(), Failure> {
    let missing = s.queued_missing_effects();
    if missing.is_empty() {
        return Ok(());
    }
    let list = missing.join(", ");
    if !args.flag("--allow-missing-effects") {
        // With the variable set, the helpers were already started: the reason an effect is still
        // missing is in the "effect helpers:" lines above (a helper that failed to start, or a
        // blocked effect).
        let hint = if std::env::var_os("EFFECTCRAFT_HELPERS").is_some_and(|v| v == "1") {
            "EFFECTCRAFT_HELPERS=1 is set, so the helpers were started: if they come from an external effect helper, it did not start or its effect is blocked (see the \"effect helpers:\" lines on stderr)"
        } else {
            "If they come from an external effect helper, set EFFECTCRAFT_HELPERS=1 to start the helpers"
        };
        return Err(Failure::Error(format!(
            "render: the queued render would run effects that are not installed, so it would leave them out: {list}. {hint}. Effects that an After Effects import could not convert are listed here too. Pass --allow-missing-effects to render without them"
        )));
    }
    note!("warning: rendering without effects that are not installed: {}", diagnostic(list, piped_progress(args)));
    Ok(())
}

/// `commands` / `exec --list`: every engine command (id, label, shortcut, params doc; with
/// `--schemas` also each command's params JSON Schema).
fn list_commands_cmd(args: &Args, json_out: bool) -> Result<(), Failure> {
    let mut b = backend(args, false)?;
    let v = tool(&mut b, "list_commands", json!({"filter": args.opt("--filter"), "enabled_only": args.flag("--enabled"), "schemas": args.flag("--schemas")}))?;
    if json_out {
        emit(&v, true);
    } else {
        for c in v.as_array().into_iter().flatten() {
            say!(
                "{:<36} {:<36} {:<16} {}",
                c["id"].as_str().unwrap_or(""),
                c["label"].as_str().unwrap_or(""),
                c["shortcut"].as_str().unwrap_or(""),
                c["params"].as_str().unwrap_or("")
            );
        }
    }
    Ok(())
}

/// `bench`: time one frame N times without the layer cache (per-layer and per-effect breakdown),
/// and optionally `--play N` consecutive frames with and without the cache.
fn bench_cmd(args: &Args) -> Result<(), Failure> {
    if args.flag("--ops") {
        return bench_ops(args);
    }
    if args.flag("--roto") {
        return bench_roto(args);
    }
    let mut s = effectcraft_host::session();
    match &args.project {
        Some(p) => s.execute("file.open", json!({"path": p})),
        None => s.execute("file.openDemoProject", json!({})),
    }
    .map_err(|e| Failure::Error(e.to_string()))?;
    if let Some(c) = args.opt("--comp") {
        s.execute("comp.open", json!({"comp": c})).map_err(|e| Failure::Error(e.to_string()))?;
    }
    if args.flag("--gpu") {
        return bench_gpu(&s, args);
    }
    let cid = s.active_comp_id().ok_or_else(|| Failure::Error("no composition".into()))?;
    let t = Tick::from_seconds_f64(args.num("--time")?.unwrap_or(3.0));
    let opts = RenderOpts { scale: args.num("--scale")?.unwrap_or(1.0), ..Default::default() };
    bench(&s, cid, t, opts, args.num("--n")?.unwrap_or(10.0).max(1.0) as usize);
    if let Some(n) = args.num("--play")? {
        bench_play(&s, cid, t, opts, n.max(1.0) as usize);
    }
    Ok(())
}

/// The model a bench option asks for: the file named on the command line, where failing to read or
/// build it is an error saying why (not "not installed"); else the installed file, where a missing
/// file is skipped silently and any other lookup, read or load error is noted on stderr, and the run
/// goes on without the model. The flag is true when an installed file could not be checked or used, so
/// the caller does not also report the model as "not installed".
fn bench_weights<T>(
    flag: &str,
    named: Option<&str>,
    installed: Result<Option<std::path::PathBuf>, (std::path::PathBuf, std::io::Error)>,
    build: impl Fn(&[u8]) -> Result<T, String>,
) -> Result<(Option<T>, bool), Failure> {
    match named {
        Some(path) => {
            let bytes = std::fs::read(path).map_err(|e| Failure::Error(format!("{flag} {path}: {e}")))?;
            build(&bytes).map(|m| (Some(m), false)).map_err(|e| Failure::Error(format!("{flag} {path}: {e}")))
        }
        None => Ok(match installed {
            Ok(None) => (None, false),
            Err((p, e)) => {
                note!("{flag}: installed model {}: {e}", p.display());
                (None, true)
            }
            Ok(Some(p)) => match std::fs::read(&p) {
                Ok(bytes) => match build(&bytes) {
                    Ok(m) => (Some(m), false),
                    Err(e) => {
                        note!("{flag}: installed model {}: {e}", p.display());
                        (None, true)
                    }
                },
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => (None, false),
                Err(e) => {
                    note!("{flag}: installed model {}: {e}", p.display());
                    (None, true)
                }
            },
        }),
    }
}

/// `bench --roto`: the Roto Brush's trackers on synthetic clips whose true mattes are known.
fn bench_roto(args: &Args) -> Result<(), Failure> {
    use effectcraft_segment::{Loaded, MOBILE_SAM, MaskModel};
    use effectcraft_track::roto::bench;
    let frames = args.num("--frames")?.unwrap_or(24.0).clamp(1.0, 240.0) as usize;
    let session = effectcraft_host::session();
    // `--mobilesam FILE` uses the weights at FILE (a file that cannot be used is an error);
    // otherwise the installed ones.
    let (mobilesam, mobilesam_unusable): (Option<std::sync::Arc<dyn MaskModel>>, bool) =
        bench_weights("--mobilesam", args.opt("--mobilesam"), session.find_model(&MOBILE_SAM), |bytes| {
            match effectcraft_segment::load(MOBILE_SAM.id, bytes)? {
                Loaded::Mask(m) => Ok(m),
                _ => Err("not a mask model".to_string()),
            }
        })?;
    if mobilesam.is_none() && !mobilesam_unusable {
        note!("bench --roto: MobileSAM is not installed; comparing the classical engine only");
    }
    // `--sam2 FILE` uses the weights at FILE (a file that cannot be used is an error); otherwise
    // the installed ones.
    // The first size that is installed, or that cannot be checked.
    let installed_sam2 = effectcraft_sam2::mask::SIZES.iter().find_map(|m| session.find_model(m).transpose()).transpose();
    let (sam2, sam2_unusable): (Option<std::sync::Arc<dyn MaskModel>>, bool) =
        bench_weights("--sam2", args.opt("--sam2"), installed_sam2, |bytes| effectcraft_sam2::mask::load(bytes).map(|m| m as std::sync::Arc<dyn MaskModel>))?;
    if sam2.is_none() && !sam2_unusable {
        note!("bench --roto: no SAM 2.1 size is installed; no SAM 2 column");
    }
    // `--fixes`: count correction rounds before every frame reaches IoU 0.9 (up to 6 rounds, each up to two strokes).
    let fixes = args.flag("--fixes");
    let measure = |sc: &bench::Scenario, run: &dyn Fn(&bench::Scenario) -> Option<bench::Run>| if fixes { bench::with_fixes(sc, 0.9, 6, run) } else { run(sc) };
    let mut runs = vec![];
    // User clips pair unique filename stems, allowing JPEG frames with PNG truth masks.
    let scenarios = if let Some(dir) = args.opt("--clip") {
        let truth = args.opt("--truth").ok_or_else(|| Failure::Error("--clip needs --truth MASKS_DIR".into()))?;
        let name = std::path::Path::new(dir).file_name().map_or_else(|| "clip".to_string(), |n| n.to_string_lossy().chars().take(10).collect());
        vec![load_bench_clip(&name, dir, truth, frames).map_err(Failure::Error)?]
    } else {
        bench::scenarios(frames)
    };
    for sc in scenarios {
        runs.extend(measure(&sc, &|s| Some(bench::run_flow(s, "classical", None))));
        if let Some(m) = &mobilesam {
            runs.extend(measure(&sc, &|s| Some(bench::run_flow(s, "mobilesam", Some(m.as_ref())))));
        }
        if let Some(m) = &sam2 {
            let label = m.info().id.replacen("sam2.1-hiera-", "sam2-", 1);
            runs.extend(measure(&sc, &|s| bench::run_tracker(s, &label, m.as_ref())));
        }
    }
    if args.flag("--json") {
        say!("{}", serde_json::to_string_pretty(&runs).map_err(|e| Failure::Error(e.to_string()))?);
    } else {
        say!("{}", bench::table(&runs));
    }
    Ok(())
}

/// The image files of `dir` (png, jpg, jpeg), ordered by stem then full file name.
fn image_files(dir: &str) -> Result<Vec<std::path::PathBuf>, String> {
    let mut files: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .map_err(|e| format!("cannot read {dir}: {e}"))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()).is_some_and(|e| ["png", "jpg", "jpeg"].contains(&e.to_ascii_lowercase().as_str())))
        .collect();
    files.sort_by(|a, b| a.file_stem().cmp(&b.file_stem()).then_with(|| a.file_name().cmp(&b.file_name())));
    Ok(files)
}

/// A benchmark scenario from the user's frames and truth masks (at most `limit` frames, frames at most 480 px
/// wide; a mask pixel above 127 is the object). Nothing is copied or kept.
fn load_bench_clip(name: &str, frames_dir: &str, truth_dir: &str, limit: usize) -> Result<effectcraft_track::roto::bench::Scenario, String> {
    let (frames, masks) = (image_files(frames_dir)?, image_files(truth_dir)?);
    if frames.is_empty() || frames.len() != masks.len() {
        return Err(format!("{} frames in {frames_dir} but {} masks in {truth_dir}: they must match one to one", frames.len(), masks.len()));
    }
    if frames.iter().map(|p| p.file_stem()).ne(masks.iter().map(|p| p.file_stem()))
        || frames.windows(2).chain(masks.windows(2)).any(|pair| pair.first().and_then(|p| p.file_stem()) == pair.get(1).and_then(|p| p.file_stem()))
    {
        return Err("frame and truth file names must match one to one, with unique stems (extensions may differ)".into());
    }
    let n = frames.len().min(limit.clamp(1, 240));
    let (mut imgs, mut truth) = (vec![], vec![]);
    for (f, m) in frames.iter().zip(&masks).take(n) {
        let rgba = image::open(f).map_err(|e| format!("{}: {e}", f.display()))?.to_rgba8();
        let scale = (480.0 / f64::from(rgba.width().max(1))).min(1.0);
        let (w, h) = (((f64::from(rgba.width()) * scale).round() as u32).max(1), ((f64::from(rgba.height()) * scale).round() as u32).max(1));
        let rgba = if (w, h) == rgba.dimensions() { rgba } else { image::imageops::resize(&rgba, w, h, image::imageops::FilterType::Triangle) };
        let mask = image::open(m).map_err(|e| format!("{}: {e}", m.display()))?.to_luma8();
        let mask = image::imageops::resize(&mask, w, h, image::imageops::FilterType::Nearest);
        imgs.push(effectcraft_render::Image::from_rgba8(w, h, rgba.as_raw()));
        truth.push(mask.as_raw().iter().map(|v| u8::from(*v > 127)).collect());
    }
    effectcraft_track::roto::bench::scenario_from(name, imgs, truth)
}

/// `bench --ops`: everyday operations on a large generated project (200 comps, 5,000 layers in
/// the main comp, 300 footage items, 20-deep precomp nesting, expressions): startup to first
/// frame, open, save, auto-save, small and large edits with undo/redo, first frame, timeline
/// scrolling and the Project panel. `--small` for a quick run; `--layers N`, `--comps N`,
/// `--footage N` resize it. See docs/architecture.md ▸ Performance.
fn bench_ops(args: &Args) -> Result<(), Failure> {
    use effectcraft_engine::perf::{self, LargeSpec};
    let mut spec = if args.flag("--small") { LargeSpec::small() } else { LargeSpec::default() };
    if let Some(n) = args.num("--layers")? {
        spec.main_layers = n.max(1.0) as usize;
    }
    if let Some(n) = args.num("--comps")? {
        spec.comps = n.max(1.0) as usize;
    }
    if let Some(n) = args.num("--footage")? {
        spec.footage = n.max(0.0) as usize;
    }
    let dir = std::env::temp_dir().join(format!("effectcraft-bench-ops-{}", std::process::id()));
    std::fs::create_dir_all(&dir).map_err(|e| Failure::Error(format!("{}: {e}", dir.display())))?;
    let t0 = std::time::Instant::now();
    drop(effectcraft_host::session());
    let host_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let (mut m, _) = perf::ops_bench(&spec, &dir, &effectcraft_host::session);
    m.insert(0, perf::Measure { name: "hostSession", ms: host_ms, note: "a fully wired session (media, expressions, scripting, export)".into() });
    let path = dir.join("bench-large.ecproj").to_string_lossy().to_string();
    m.extend(effectcraft_ui_egui::bench::ui_ops(|| {
        let mut s = effectcraft_host::session();
        if let Err(e) = s.execute("file.open", json!({"path": path})) {
            note!("bench --ops: {e}");
        }
        s
    }));
    let _ = std::fs::remove_dir_all(&dir);
    if args.flag("--json") {
        emit(&json!({"spec": format!("{spec:?}"), "measures": m.iter().map(perf::Measure::json).collect::<Vec<_>>()}), true);
    } else {
        say!("bench --ops: {} comps, {} layers in Main, {} footage items", spec.comps, spec.main_layers, spec.footage);
        for x in &m {
            say!("  {:<22} {:>10.2} ms  {}", x.name, x.ms, x.note);
        }
    }
    Ok(())
}

// benchmark helpers

use effectcraft_engine::Session;
use effectcraft_engine::project::ItemId;
use effectcraft_render::{LayerCache, LayerTiming, RenderOpts, Renderer};
use effectcraft_time::Tick;

fn median(v: &mut [f64]) -> f64 {
    v.sort_by(f64::total_cmp);
    if v.is_empty() { 0.0 } else { v[v.len() / 2] }
}

fn min(v: &[f64]) -> f64 {
    v.iter().copied().fold(f64::INFINITY, f64::min)
}

/// CPU time of the whole process (all threads) in ms: a load-independent measure of work.
fn cpu_ms() -> f64 {
    cpu_time::ProcessTime::try_now().map(|t| t.as_duration().as_secs_f64() * 1e3).unwrap_or(0.0)
}

/// One frame: (wall ms, CPU ms, per-layer timings).
fn render_timed(s: &Session, cid: ItemId, t: Tick, opts: RenderOpts, cache: Option<&LayerCache>) -> (f64, f64, Vec<LayerTiming>) {
    let prof = std::sync::Mutex::new(Vec::<LayerTiming>::new());
    let mut r = Renderer::new(&s.project, s.footage.as_ref(), opts);
    r.expr = s.expr.as_deref();
    r.cache = cache;
    r.profile = Some(&prof);
    let c0 = cpu_ms();
    let t0 = std::time::Instant::now();
    let img = r.comp_frame(cid, t);
    let ms = t0.elapsed().as_secs_f64() * 1e3;
    let cpu = cpu_ms() - c0;
    std::hint::black_box(&img);
    (ms, cpu, prof.into_inner().unwrap_or_default())
}

type LayerRow = (usize, String, Vec<f64>, Vec<f64>, Vec<(String, Vec<f64>)>);

/// `frame --bench N`: render the same frame N times without the layer cache (the full cost of a
/// frame) and print min/median frame time plus min per-layer and per-effect times.
fn bench(s: &Session, cid: ItemId, t: Tick, opts: RenderOpts, n: usize) {
    let mut totals = Vec::with_capacity(n);
    let mut cpus = Vec::with_capacity(n);
    let mut per_layer: Vec<LayerRow> = Vec::new();
    for _ in 0..n {
        let (ms, cpu, prof) = render_timed(s, cid, t, opts, None);
        totals.push(ms);
        cpus.push(cpu);
        for (i, lt) in prof.into_iter().enumerate() {
            if per_layer.len() <= i {
                per_layer.push((lt.depth, lt.layer.clone(), vec![], vec![], vec![]));
            }
            let e = &mut per_layer[i];
            e.2.push(lt.process_ms);
            e.3.push(lt.composite_ms);
            for (j, (id, ms)) in lt.effects.into_iter().enumerate() {
                if e.4.len() <= j {
                    e.4.push((id, vec![]));
                }
                e.4[j].1.push(ms);
            }
        }
    }
    note!(
        "bench (no cache): {n} runs at scale {}: wall min {:.2} ms, median {:.2} ms; CPU (all threads) min {:.2} ms",
        opts.scale,
        min(&totals),
        median(&mut totals),
        min(&cpus)
    );
    for (d, name, p, c, fx) in per_layer {
        note!("  {:indent$}{name:<28} process {:8.2} ms  composite {:8.2} ms  (min)", "", min(&p), min(&c), indent = d * 2);
        for (id, v) in fx {
            note!("  {:indent$}  fx {id:<30} {:8.2} ms", "", min(&v), indent = d * 2);
        }
    }
}

/// `frame --bench-play N`: render N consecutive frames from `t` as playback does, without and
/// with the layer cache, and print per-frame times.
fn bench_play(s: &Session, cid: ItemId, t: Tick, opts: RenderOpts, n: usize) {
    let Some(comp) = s.project.comp(cid) else { return };
    let f0 = comp.frame_rate.frame_at(t);
    let cache = LayerCache::default();
    for (label, c) in [("no cache", None), ("layer cache", Some(&cache))] {
        let runs: Vec<(f64, f64)> = (0..n as i64)
            .map(|i| {
                let (ms, cpu, _) = render_timed(s, cid, comp.frame_rate.tick_of(f0 + i), opts, c);
                (ms, cpu)
            })
            .collect();
        let mut v: Vec<f64> = runs.iter().map(|r| r.0).collect();
        let mean = v.iter().sum::<f64>() / n as f64;
        let cpu = runs.iter().map(|r| r.1).sum::<f64>() / n as f64;
        note!(
            "bench-play ({label}): {n} frames at scale {}: wall mean {mean:.2} ms, median {:.2} ms, min {:.2} ms; CPU mean {cpu:.2} ms",
            opts.scale,
            median(&mut v),
            min(&v)
        );
    }
    let st = cache.stats();
    note!("  layer cache: {} hits, {} misses, {} entries, {:.1} MB", st.hits, st.misses, st.entries, st.bytes as f64 / 1e6);
}

/// Median wall time (ms) of `n` runs of `f` after one warm-up run.
fn time_ms(n: usize, mut f: impl FnMut()) -> f64 {
    f();
    let mut v: Vec<f64> = (0..n)
        .map(|_| {
            let t0 = std::time::Instant::now();
            f();
            t0.elapsed().as_secs_f64() * 1e3
        })
        .collect();
    median(&mut v)
}

/// `bench --gpu`'s adjustment-layer comp: a copy of the first comp with a full-frame adjustment
/// layer on top running Gaussian Blur, Levels, Vibrance and Glow (all GPU effects).
fn adjustment_bench_comp(p: &mut effectcraft_engine::project::Project) -> Option<ItemId> {
    use effectcraft_engine::effects;
    use effectcraft_engine::keyframe::Value;
    use effectcraft_engine::project::build::{self, Ids};
    use effectcraft_engine::project::{ItemKind, LayerSource, Solid};
    let (_, base) = p.comps().next().map(|(id, c)| (*id, c.clone()))?;
    let mut comp = base.clone();
    let (w, h) = (comp.width, comp.height);
    let sid = p.add_item(
        "Adjustment (bench)",
        effectcraft_engine::color::Label::None,
        None,
        ItemKind::Solid(Solid { color: [1.0; 3], width: w, height: h, pixel_aspect: 1.0 }),
    );
    let mut l = build::layer(p, &comp, "Adjustment (bench)", LayerSource::Solid { item: sid }, (w, h), None);
    l.switches.adjustment = true;
    for (id, vals) in [
        ("ec.blur.gaussian", vec![("blurriness", Value::Scalar(12.0))]),
        ("ec.color.levels", vec![("gamma", Value::Scalar(1.3))]),
        ("ec.color.vibrance", vec![("vibrance", Value::Scalar(40.0))]),
        ("ec.stylize.glow", vec![("threshold", Value::Scalar(55.0))]),
    ] {
        let spec = effects::find(id)?;
        let mut next = p.next_id;
        let mut g = effects::instantiate(spec, &mut Ids(&mut next), spec.name, [w as f64, h as f64]);
        p.next_id = next;
        for (k, v) in vals {
            g.prop_mut(k)?.value = v;
        }
        l.props.sub_mut("effects")?.children.push(g.into());
    }
    comp.layers.insert(0, l);
    Some(p.add_item("Adjustment Layers (bench)", effectcraft_engine::color::Label::None, None, ItemKind::Comp(comp.into())))
}

/// `bench --gpu`'s Advanced 3D comp (1920×1080): a ground plane, PBR primitives, extruded
/// bevelled text, a shadow-casting spot light, a point light and an environment light, seen
/// through a depth-of-field camera (hexagonal iris, highlights) with a motion-blurred sphere.
fn adv3d_bench_comp(p: &mut effectcraft_engine::project::Project) -> Option<ItemId> {
    use effectcraft_engine::keyframe::{Keyframe, TextDoc, Value};
    use effectcraft_engine::project::build::{self, Ids};
    use effectcraft_engine::project::{Comp, ItemKind, Layer, LayerSource, LightKind, PrimitiveKind, Renderer as R3, Solid};
    let (w, h) = (1920u32, 1080u32);
    let mut comp = Comp::new(w, h, effectcraft_time::FrameRate::FPS_30, Tick::from_seconds_f64(10.0));
    comp.renderer = R3::Advanced3D;
    comp.enable_motion_blur = true;
    comp.motion_blur_samples = 8;
    let mut layers: Vec<Layer> = vec![];
    let mut add = |p: &mut effectcraft_engine::project::Project, comp: &Comp, src: LayerSource, edit: &dyn Fn(&mut Layer)| {
        let mut l = build::layer(p, comp, "L", src, (w, h), None);
        edit(&mut l);
        layers.insert(0, l);
    };
    fn set(l: &mut Layer, path: &str, v: Value) {
        if let Some(pr) = l.props.prop_mut(path) {
            pr.value = v;
        }
    }
    add(p, &comp, LayerSource::Primitive { kind: PrimitiveKind::Plane }, &|l| {
        set(l, "geometryOptions/width", Value::Scalar(6000.0));
        set(l, "geometryOptions/height", Value::Scalar(6000.0));
        set(l, "transform/position", Value::Vec3([960.0, 800.0, 0.0]));
        set(l, "transform/rotationX", Value::Scalar(90.0));
    });
    for (i, kind) in [PrimitiveKind::Sphere, PrimitiveKind::Torus, PrimitiveKind::Cube, PrimitiveKind::Sphere].into_iter().enumerate() {
        add(p, &comp, LayerSource::Primitive { kind }, &|l| {
            let x = 400.0 + 380.0 * i as f64;
            set(l, "geometryOptions/radius", Value::Scalar(140.0));
            set(l, "geometryOptions/tubeRadius", Value::Scalar(45.0));
            for k in ["width", "height", "depth"] {
                set(l, &format!("geometryOptions/{k}"), Value::Scalar(220.0));
            }
            set(l, "transform/position", Value::Vec3([x, 640.0, 300.0 * i as f64 - 300.0]));
            set(l, "transform/rotationX", Value::Scalar(35.0));
            set(l, "transform/rotationY", Value::Scalar(25.0));
            set(l, "materialOptions/metallic", Value::Scalar(if i % 2 == 1 { 100.0 } else { 0.0 }));
            set(l, "materialOptions/roughness", Value::Scalar(30.0));
            set(l, "materialOptions/castsShadows", Value::Enum(1));
            if i == 0 {
                l.switches.motion_blur = true;
                if let Some(pr) = l.props.prop_mut("transform/position") {
                    pr.keys = vec![
                        Keyframe::new(Tick::ZERO, Value::Vec3([x, 640.0, -300.0])),
                        Keyframe::new(Tick::from_seconds_f64(10.0), Value::Vec3([x + 300.0 * 60.0, 640.0, -300.0])),
                    ];
                }
            }
        });
    }
    add(p, &comp, LayerSource::Text, &|l| {
        l.switches.three_d = true;
        let doc = TextDoc { text: "EffectCraft".into(), size: 180.0, fill: [0.95, 0.75, 0.2, 1.0], apply_fill: true, ..Default::default() };
        set(l, "text/sourceText", Value::Text(Box::new(doc)));
        let mut next = 900_000u64;
        l.props.children.push(build::extrusion_geometry_options(&mut Ids(&mut next)).into());
        set(l, "geometryOptions/extrusionDepth", Value::Scalar(40.0));
        set(l, "geometryOptions/bevelStyle", Value::Enum(1));
        set(l, "transform/position", Value::Vec3([960.0, 260.0, 200.0]));
        set(l, "transform/rotationY", Value::Scalar(-15.0));
    });
    let env = p.add_item(
        "Environment (bench)",
        effectcraft_engine::color::Label::None,
        None,
        ItemKind::Solid(Solid { color: [0.55, 0.65, 0.9], width: 64, height: 32, pixel_aspect: 1.0 }),
    );
    add(p, &comp, LayerSource::Solid { item: env }, &|l| {
        l.environment = true;
        l.switches.three_d = true;
    });
    add(p, &comp, LayerSource::Light { kind: LightKind::Environment }, &|l| set(l, "lightOptions/intensity", Value::Scalar(40.0)));
    add(p, &comp, LayerSource::Light { kind: LightKind::Spot }, &|l| {
        set(l, "transform/position", Value::Vec3([500.0, -600.0, -900.0]));
        set(l, "transform/poi", Value::Vec3([960.0, 640.0, 0.0]));
        set(l, "lightOptions/castsShadows", Value::Bool(true));
        set(l, "lightOptions/coneAngle", Value::Scalar(100.0));
        set(l, "lightOptions/shadowDiffusion", Value::Scalar(8.0));
    });
    add(p, &comp, LayerSource::Light { kind: LightKind::Point }, &|l| {
        set(l, "transform/position", Value::Vec3([1500.0, 200.0, -500.0]));
        set(l, "lightOptions/intensity", Value::Scalar(50.0));
    });
    add(p, &comp, LayerSource::Camera, &|l| {
        let zoom = match l.props.prop_mut("cameraOptions/zoom").map(|pr| pr.value.clone()) {
            Some(Value::Scalar(z)) => z,
            _ => 2666.7,
        };
        set(l, "cameraOptions/dof", Value::Bool(true));
        set(l, "cameraOptions/focusDistance", Value::Scalar(zoom));
        set(l, "cameraOptions/aperture", Value::Scalar(120.0));
        set(l, "cameraOptions/irisShape", Value::Enum(4));
        set(l, "cameraOptions/highlightGain", Value::Scalar(20.0));
        set(l, "cameraOptions/highlightThreshold", Value::Scalar(200.0));
    });
    comp.layers = layers.into();
    Some(p.add_item("Advanced 3D (bench)", effectcraft_engine::color::Label::None, None, ItemKind::Comp(comp.into())))
}

/// `bench --gpu`: CPU vs GPU ms/frame for every comp (or `--comp`) at Full and Half. "cold"
/// renders everything (no layer cache); "warm" reuses the layer cache (playback / scrubbing of
/// unchanged layers: compositing cost); "viewer" is the GPU display path without readback;
/// "auto" is Backend::Auto (GPU Acceleration) choosing per comp from measured times,
/// warm; "up/dn MB" are the GPU's uploads / readbacks per warm GPU frame.
fn bench_gpu(s: &Session, args: &Args) -> Result<(), Failure> {
    use effectcraft_render::Backend;
    let gpu = effectcraft_gpu::Gpu::try_headless().map_err(|e| Failure::Error(format!("--gpu: no usable GPU adapter ({e})")))?;
    let n = args.num("--n")?.unwrap_or(10.0).max(1.0) as usize;
    // Every comp, plus an adjustment-layer comp built for the benchmark (the main comp under a
    // full-frame adjustment layer with a GPU effect stack) and an Advanced 3D comp (`--adv3d`:
    // that one only).
    let mut project = (*s.project).clone();
    project.settings.gpu_acceleration = true;
    let comps: Vec<ItemId> = match args.opt("--comp") {
        _ if args.flag("--adv3d") => adv3d_bench_comp(&mut project).into_iter().collect(),
        Some(_) => s.active_comp_id().into_iter().collect(),
        None => {
            let mut v: Vec<ItemId> = s.project.comps().map(|(id, _)| *id).collect();
            v.extend(adjustment_bench_comp(&mut project));
            v.extend(adv3d_bench_comp(&mut project));
            v
        }
    };
    let project = &project;
    note!("GPU: {} — median of {n} runs (ms/frame)", effectcraft_render::Accelerator::name(&gpu));
    note!(
        "{:<28} {:>5} {:>10} {:>9} {:>9} {:>9} {:>9} {:>9} {:>8} {:>9} {:>9} {:>11}",
        "comp",
        "res",
        "size",
        "cpu cold",
        "gpu cold",
        "cpu warm",
        "gpu warm",
        "gpu view",
        "speedup",
        "auto",
        "gpu≠cpu",
        "up/dn MB"
    );
    for cid in comps {
        let Some(comp) = project.comp(cid) else { continue };
        let name = project.item(cid).map(|i| i.name.clone()).unwrap_or_default();
        let t = Tick::from_seconds_f64(args.num("--time")?.unwrap_or(3.0).min(comp.duration.seconds() * 0.5));
        for (label, scale) in [("Full", 1.0), ("Half", 0.5)] {
            let mk = |backend: Backend, cache: Option<&LayerCache>| {
                let mut r = Renderer::new(project, s.footage.as_ref(), RenderOpts { scale, backend, ..Default::default() });
                r.expr = s.expr.as_deref();
                r.cache = cache;
                r.accel = Some(&gpu);
                r.comp_frame(cid, t)
            };
            let cpu_cold = time_ms(n, || {
                std::hint::black_box(mk(Backend::Cpu, None));
            });
            let gpu_cold = time_ms(n, || {
                std::hint::black_box(mk(Backend::Gpu, None));
            });
            let cache = LayerCache::default();
            let cpu_warm = time_ms(n, || {
                std::hint::black_box(mk(Backend::Cpu, Some(&cache)));
            });
            let gcache = LayerCache::default();
            // Traffic in steady state: after the frame that fills the layer cache.
            std::hint::black_box(mk(Backend::Gpu, Some(&gcache)));
            let t0 = gpu.context().transfer_stats();
            let gpu_warm = time_ms(n, || {
                std::hint::black_box(mk(Backend::Gpu, Some(&gcache)));
            });
            let t1 = gpu.context().transfer_stats();
            let per = |b: u64| b as f64 / (n + 1) as f64 / (1u64 << 20) as f64;
            let traffic = format!("{:.1}/{:.1}", per(t1.upload_bytes - t0.upload_bytes), per(t1.readback_bytes - t0.readback_bytes));
            // Auto: warm-up frames on both sides, then the measured choice.
            for _ in 0..2 * effectcraft_render::AutoPick::WARMUP {
                std::hint::black_box(mk(Backend::Auto, Some(&gcache)));
            }
            let auto = time_ms(n, || {
                std::hint::black_box(mk(Backend::Auto, Some(&gcache)));
            });
            let view = time_ms(n, || {
                let mut r = Renderer::new(project, s.footage.as_ref(), RenderOpts { scale, backend: Backend::Gpu, ..Default::default() });
                r.expr = s.expr.as_deref();
                r.cache = Some(&gcache);
                r.accel = Some(&gpu);
                std::hint::black_box(gpu.render_display(&r, cid, t));
                gpu.wait();
            });
            let size = format!("{}x{}", (comp.width as f64 * scale).round(), (comp.height as f64 * scale).round());
            // Agreement: share of pixels where the GPU frame differs from the CPU reference by
            // more than 1/255 on any channel.
            let (a, b) = (mk(Backend::Cpu, Some(&cache)), mk(Backend::Gpu, Some(&gcache)));
            let off = a
                .data
                .iter()
                .zip(&b.data)
                .filter(|(p, q)| {
                    (0..4).any(|c| {
                        let d = (p[c] - q[c]).abs();
                        d.is_nan() || d > 1.0 / 255.0 + 1e-6
                    })
                })
                .count();
            let pct = 100.0 * off as f64 / a.data.len().max(1) as f64;
            let speedup = cpu_warm / gpu_warm.max(1e-9);
            note!(
                "{name:<28} {label:>5} {size:>10} {cpu_cold:>9.2} {gpu_cold:>9.2} {cpu_warm:>9.2} {gpu_warm:>9.2} {view:>9.2} {speedup:>7.2}x {auto:>9.2} {pct:>8.3}% {traffic:>11}"
            );
        }
    }
    Ok(())
}

/// A flat property's value for the text listing: an enum's number with the label `options` gives it
/// (#2928), since the numbers are 0-based where After Effects scripting counts from 1.
fn value_text(p: &Value) -> String {
    let label = p["options"].as_array().and_then(|o| o.iter().find(|o| o["value"] == p["value"])).and_then(|o| o["label"].as_str());
    match label {
        Some(l) => format!("{} ({l})", p["value"]),
        None => p["value"].to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Args, String> {
        Args::parse(args.iter().map(|a| a.to_string()).collect())
    }

    #[test]
    fn queue_eta_only_covers_a_single_unsplit_output() {
        let mut p = effectcraft_engine::JobState { total: 30, done: 10, remaining: Some(2.0), ..Default::default() };
        assert_eq!(queue_remaining(&p, 30), Some(2.0));
        assert_eq!(queue_remaining(&p, 60), None);
        p.completed_output_frames = 30;
        assert_eq!(queue_remaining(&p, 60), None);
    }

    #[test]
    fn queue_progress_counts_unobserved_outputs_and_prior_successes() {
        use effectcraft_engine::project::render_queue::RenderStatus;
        let mut s = Session::default();
        s.execute("comp.new", json!({"name":"Main","frameRate":10,"duration":1})).unwrap();
        for name in ["first", "failed", "current"] {
            s.execute("renderQueue.add", json!({"output":format!("{name}.gif")})).unwrap();
            s.execute("render.addOutputModule", json!({"output":format!("{name}-extra.gif")})).unwrap();
        }
        let queue = &mut std::sync::Arc::make_mut(&mut s.project).render_queue;
        let attempted = queue.iter().map(|it| it.id).collect();
        queue[0].status = RenderStatus::Done;
        queue[1].status = RenderStatus::Failed("refused".into());
        // The first poll already sees the second output of the third item.
        let mut p = effectcraft_engine::JobState { current: Some(queue[2].id), completed_output_frames: 10, done: 1, total: 10, ..Default::default() };
        assert_eq!(queue_frames_done(&s, &attempted, &p), Some(31));
        p.done += 1;
        assert_eq!(queue_frames_done(&s, &attempted, &p), Some(32));
    }

    /// Unknown options are usage errors naming them, not ignored (#168).
    #[test]
    fn unknown_options_are_refused() {
        let err = |args: &[&str]| parse(args).err().unwrap();
        assert_eq!(err(&["exec", "comp.new", "--bogus", "--empty", "--saveas", "z.ecproj"]), "unknown options `--bogus`, `--saveas`");
        assert_eq!(err(&["render", "--bogus=1"]), "unknown option `--bogus`");
        assert_eq!(err(&["info", "--json=yes"]), "--json takes no value");
        let a = parse(&["render", "t.ecproj", "--comp=Main", "--work-area", "--out", "x.mp4", "--json"]).unwrap();
        assert_eq!((a.project.as_deref(), a.opt("--comp"), a.opt("--out")), (Some("t.ecproj"), Some("Main"), Some("x.mp4")));
        assert!(a.flag("--work-area") && a.flag("--json"));
    }

    /// `std::env::args` panicked on an argument that is not Unicode; it is a usage error naming
    /// it, and Unicode arguments pass through unchanged.
    #[cfg(unix)]
    #[test]
    fn non_unicode_arguments_are_refused() {
        use std::ffi::OsString;
        use std::os::unix::ffi::OsStringExt;
        let args = [OsString::from("render-frame"), OsString::from("--out"), OsString::from_vec(b"caf\xe9.png".to_vec())];
        assert_eq!(utf8_args(args).unwrap_err(), "argument `caf\u{fffd}.png` is not valid Unicode");
        assert_eq!(utf8_args([OsString::from("info"), OsString::from("caf\u{e9}.png")]).unwrap(), ["info", "caf\u{e9}.png"]);
    }

    /// Every `--option` the CLI reads is declared in VALUED or FLAGS, so none is refused.
    #[test]
    fn every_option_read_is_declared() {
        let code = include_str!("main.rs").split("#[cfg(test)]").next().unwrap();
        for rest in code.split("\"--").skip(1) {
            let name: String = rest.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
            let opt = format!("--{name}");
            // `--help` and `--version` are handled before parsing.
            if name.is_empty() || !rest[name.len()..].starts_with('"') || ["--help", "--version"].contains(&opt.as_str()) {
                continue;
            }
            assert!(VALUED.contains(&opt.as_str()) || FLAGS.contains(&opt.as_str()), "{opt} is read but not declared");
        }
    }
}
