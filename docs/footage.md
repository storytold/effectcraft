# Footage: importing files and image sequences

How to bring footage into a project and tell EffectCraft how to read it. Everything here works
the way it does in After Effects, and every step is a command an agent can run too (shown in
`code`).

## Importing files

- **File ▸ Import ▸ File…** (Ctrl+I / Cmd+I) picks one or more files. Photoshop and PDF /
  Illustrator files first ask whether to import them as footage or as a composition.
- **Drop files or folders** on the window. Dropped on the Composition viewer,
  they also become layers there.
- **The Media Browser** (Window ▸ Media Browser) browses folders and imports what you pick.

Agents: `file.import {"paths": ["/shots/plate.mov", "/shots/logo.psd"]}`. `mediaBrowser.list
{"path": "/shots", "collapseSequences": true}` lists a folder with each numbered run as one entry
(`sequence`: its file count, first and last frame, missing frames and files).

## MPEG-2 timing in older projects

On import, EffectCraft checks for a single progressive MPEG-2 video track with regular
picture timing. The file can also have one playable audio track. The interval between
pictures must be a whole number of ticks on the 90 kHz clock, so 23.976 and 59.94 fps
keep their indexed timestamps. For eligible files, EffectCraft
can reconstruct missing timestamps in program streams and start transport streams at the
first picture. If a later sequence changes rate or cannot confirm the same progressive
rate, a new import keeps the indexed timestamps. Transport streams with two playable
audio tracks keep the earliest stream timestamp. Their first picture may come later.

Older projects keep the pictures and sound their edits and saved analyses used, even after
reloading or relinking an unchanged file. To use the new timing, import the file as a new
footage item. If a file temporarily loses its saved picture timing while another app writes it,
automatic reload keeps your timing and analyses. Playback can resume when the original
timing returns. To accept a permanent change, choose **File ▸ Reload Footage**. This switches
to the available timestamps and clears analyses based on the old pictures. You can undo
that change. Check your cuts and run any needed analysis again.

**Keep a copy before saving in an older version of EffectCraft.** Versions that predate this
timing setting discard it when they save. If timestamps are missing or audio starts before
the first picture, your cuts can then land on different pictures and audio samples even when
the duration looks the same. To recover the original edit, reopen the untouched copy in the version that imported it.

## MP4 and MOV frame times

Some files stamp frames a hair off their own frame grid (for example every fifth frame one unit
late on a 1/25000 s clock), which used to show the frame before twice. A constant-rate track is put
back on its grid when it is read, and a frame is then looked up to the nearest clock unit. One unit
late on a fine clock is always moved, and so are the late stamps of a track whose times are all the
exact frame times rounded one way (down, up or to the nearest unit), also when it starts partway
into that pattern, as a trimmed copy can. Otherwise one unit off on a coarse clock is moved only
where the grid falls on a whole unit, and only when held over ten such places in a row (at 29.97 fps
on a 600 Hz clock they are 50 frames apart). A variable-rate track keeps its times. The file itself
is not changed. The grid starts at the first picture, or earlier where most of the stamps agree it
lies earlier, so a first picture that is itself a unit late does not move the others. It never starts
after the first picture, also when most of the stamps are late. Where no stamp is one or two units
after that grid, it starts at the earliest stamp one or two units before it, so a first picture that
is late together with most of the others does not keep them late.

## Image sequences

VFX plates, 3D renders and hand-drawn animation usually come as numbered stills:
`shot_0001.png`, `shot_0002.png`, … EffectCraft imports such a run as **one footage item** that
plays like a movie. Its name shows the range, for example `shot_[0001-0250].png`, and its type in
the Project panel is *Image Sequence*.

**File ▸ Import ▸ File…:** the desktop app's import file browser lists the folder with the
sequence options under the file list. Tick **Collapse sequences** to see each numbered run as one
entry with its frame range and number of files, for example `shot_[0001-0250].png`; pick one or
several and each imports as its own sequence. With **Collapse sequences** off, pick any one
numbered file of the run and turn on the file-type sequence option, such as **PNG Sequence**.
The options below the list show the run it found (and any missing frames). **Import Folder**
imports the picked folder, or the one shown, each run as its own sequence (**Force alphabetical
order** doesn't apply to it). **System Dialog…** opens the system's file dialog
for this import; Settings ▸ Import ▸ Use System File Dialog for Import does so every time, and
the *Import Image Sequence* dialog then asks after the pick. The options:

| Option | What it does |
|---|---|
| **PNG Sequence** (EXR, TIFF, JPG… after the file type) | On: the whole run imports as one sequence. Off (the default, as in After Effects): the picked files import as stills. |
| **Force alphabetical order** | Plays frames in name order without gaps. Selected collapsed runs stay separate. With **Collapse sequences** off, select one image to bring in every image of that type in the folder. |
| **Frame rate (fps)** | The sequence's frame rate. The default comes from Settings ▸ Import ▸ Sequence Footage (30 fps). |

Other ways in:

- **Pick part of a run** (Shift-click the first and the last frame in the file dialog) to import
  just that range as one sequence.
- **Pick every frame** of the run with the Sequence option on: it arrives as one sequence, not
  one item per frame.
- **Drop a folder**: its media files import, and each numbered run in it becomes a sequence.
  Alt-drag the folder to import its files one by one.
- **Dropped files** import as stills, one item each, as in After Effects; drop the folder (or use
  File ▸ Import ▸ File… with the Sequence option) for a sequence.
- **In the browser** (the web app) there are no folders to look in, so pick all the frames of
  the sequence at once with the Sequence option on.

Stills of any format EffectCraft reads can form a sequence: PNG, JPEG, TIFF, OpenEXR, BMP and
WebP. Layered and vector documents (PSD, SVG, PDF) import one by one.

**Missing frames.** Where the numbering skips a number (`shot_0003.png` is missing between
`0002` and `0004`), the sequence holds the previous frame (`0002`) there, as After Effects 2026
does, so every other frame stays at its number. Render or copy the missing files into the
folder and choose File ▸ Reload Footage to fill the gaps.

Agents: `file.import {"paths": ["/shots/shot_0001.png"], "sequence": true, "frameRate": 24}`.
Without `sequence`, a numbered file brings its whole run and a folder's numbered runs import as
sequences, except dropped files (`"drag": true`), which import as stills as in After Effects.
`"sequence": true` is the Sequence option (one file brings its whole run), `"sequence": false`
imports stills and a folder's files one by one, and `"alphabetical": true` is Force Alphabetical
Order.

## Importing another project

File ▸ Import ▸ EffectCraft Project… (or an `.ecproj` / `.ecprojx` file given to File ▸ Import)
merges that project into the open one, inside a folder named after the file, as After Effects
imports an `.aep`. Every item, layer and property id moves past the open project's, so precomps,
parents, track mattes, Layer Control values, Essential Graphics and tracker targets keep pointing
at the right things. It is one undo step. Footage paths relative to the imported project resolve
next to it (next to the file it points to, when it is a symbolic link; a link to a path that isn't
valid Unicode is refused, not read with the footage taken from the link's folder).

Agents: `file.importProject {"path": "/projects/titles.ecproj"}` returns the comps, the root comps,
`primaryComp` (the only root comp, if there is one) and any missing media.

After Effects projects (`.aep`, `.aepx`) given to File ▸ Import ▸ File… or dropped on the window
import as File ▸ Import ▸ Adobe After Effects Project… does ([aep-import.md](aep-import.md)).

## Finding a layer's source in the Project panel

Right-click a layer in the Timeline or Composition panel and choose **Reveal Layer Source in
Project** (also Layer ▸ Reveal ▸ Reveal Layer Source in Project). The Project panel opens, its
search is cleared, the folders holding the source open, and the source item is selected.

Layers whose image is generated inside the composition — text, shape, null, camera, light and
3D primitive layers — have no Project item, so the command is not offered for them. Adjustment
layers do have one: the solid that backs them.

## Interpret Footage

Select a footage item in the Project panel and choose **File ▸ Interpret Footage ▸ Main…**
(Ctrl+Alt+G / Cmd+Opt+G) to change how it is read. A change applies everywhere the footage is
used, and layers that ran to the end of the footage keep doing so.

| Setting | What it does |
|---|---|
| **Alpha** | *Straight - Unmatted*, *Premultiplied - Matted With Color* (with the matte colour), *Ignore* (opaque), or *Guess* (EffectCraft looks at the first frame). *Invert Alpha* flips it. |
| **Assume this frame rate** | The rate the frames play at. A 250-frame sequence at 25 fps lasts 10 seconds; at 24 fps, 10.4 seconds. |
| **Start Timecode** | *Use Source File Timecode* (0:00:00:00), or *Override Start*: the timecode the footage's first frame shows in the Footage panel. It relabels source time only; the frames stay the same. For a 1001–1250 render at 24 fps, Override Start 0:00:41:17 (frame 1001) makes source time count from the render's own frame numbers. |
| Fields, pixel aspect, loop | As in After Effects. |
| **Assign Profile**, **Interpret As Linear Light** | The colour profile the file's values are in (the working space converts from it), and whether they are linear light. |
| **Tone Map HDR to SDR** (Rec. 2100 HLG footage) | HLG video, as phones record HDR, is shown as an SDR display shows it: the BT.2100 OOTF for a 100 cd/m² display, with HLG 100% at SDR white and BT.2020 converted to the project's primaries, which is the SDR display rendering BT.2100 defines for HLG video. With Preserve RGB also on it doesn't apply: the file's values enter unconverted. Otherwise, without a working space it always applies, into the Working Gamma's encoding: nothing converts to the output space then, so the output space has no effect. With a working space it applies while the working and output spaces are SDR; a Rec. 2100 PQ or HLG working or output space keeps HLG as scene light. Importing HLG footage turns it on, and so does assigning Rec. 2100 HLG to footage with another profile, in the dialog or with `file.interpretFootage` unless the call gives `toneMapHdr`. Off, HLG footage reads as before: its values as they are without a working space, and with one the BT.2408 reference white (75% HLG) at working-space white, which suits broadcast HLG and EffectCraft's own HLG renders. Footage saved before this setting existed reads with it off and keeps its look, with one exception: 9- to 16-bit RGB footage tagged HLG or PQ (DNxHR 444 RGB, for example) in a project with a working space. That footage used to be decoded twice, once to light when it was read and again by its colour profile, so HLG looked too dark and PQ clipped to white above the middle of its range. It is now decoded once, by its profile, so it looks different from before, with the setting on or off and with an SDR or HDR output. Warp Stabilizer, 3D Camera Tracker and Roto Brush analyses of the footage are cleared when the conversion changes, also when, with a working space, only the output space changes between SDR and HDR. |
| **Preserve RGB** | The file's values enter the composition unconverted: no colour profile, linear light, HDR tone mapping or working-space conversion, and float files (OpenEXR, float TIFF) keep their linear values instead of being sRGB-encoded. Use it to convert chosen layers yourself with an OCIO effect, or to read data passes (depth, mist, normals) as numbers. |
| **Cineon Settings** (DPX and Cineon files) | With *Logarithmic Conversion* on, the file's log code values are converted to the *Current Gamma* (1.7 by default; 1 gives linear light): the *10 Bit Black Point* (95) becomes the *Converted Black Point* (0), and with *Highlight Rolloff* at 0 the *10 Bit White Point* (685) becomes the *Converted White Point* (1023). *Highlight Rolloff* (20) bends the top 20% of the converted range into a curve, as the Cineon Converter effect does: the white point then converts to a level below the Converted White Point, and brighter code values stay below it. At 0, a 32 bpc project keeps over-range values. *Units* shows the converted points as 10-bit, 8-bit or float values. With Logarithmic Conversion off (the default), the code values are shown as stored. |

Settings ▸ Import ▸ **Report Missing Frames** (on by default) lists the missing frame numbers
when a sequence imports; Interpret Footage lists them too.

**File ▸ Interpret Footage ▸ Remember Interpretation / Apply Interpretation** copy the alpha,
fields, pixel aspect, loop and colour settings (Preserve RGB and Tone Map HDR to SDR too, and
Cineon Settings between DPX and Cineon files) to other footage.

Agents: `file.interpretFootage {"items": [id], "frameRate": 24, "alpha": "premultiplied",
"startTimecode": 1001, "preserveRgb": true}` (timecode or a frame number; `"overrideStart":
false` goes back to Use Source File Timecode; `"toneMapHdr": false` turns Tone Map HDR to SDR
off). Cineon Settings: `{"logConversion": true, "tenBitBlack": 95, "tenBitWhite": 685,
"currentGamma": 1.7, "highlightRolloff": 20, "cineonUnits": "8bit", "convertedBlack": 0,
"convertedWhite": 255}` (converted points in `cineonUnits`, else the footage's Units).

## Multi-layer OpenEXR

Float OpenEXR renders hold linear light; EffectCraft sRGB-encodes them as they are read, like
After Effects with Interpret As Linear Light for 32 bpc, unless the item preserves RGB (above).

**ACES files.** A single-part file whose `chromaticities` attribute names the ACES primaries
imports with that colour profile: AP0 as ACES2065-1, AP1 as ACEScg (Interpret Footage ▸ Assign
Profile shows it, and you can change it). In a colour-managed project, float footage whose ACES
profile was read from the file is converted from its linear values into the working space, with
Interpret As Linear Light on or off. Without a working space that profile is ignored, as in After
Effects. Untagged files (Rec. 709 primaries, as OpenEXR assumes), other primaries, and
multi-part, tiled or deep files keep the default interpretation; assign an ACES profile to those
by hand and turn on Interpret As Linear Light: a profile assigned by hand (also one you change on
a tagged file) converts the float footage from its linear values only with Linear Light on, and
is not ignored without a working space.

A multi-layer file shows its main picture, as in After Effects: the channels without a layer
prefix, `R`, `G`, `B` (and `A`) of the first part that has all three, else the first part that
has a `Y` (its `Y` and `A`) as grey. Renders that keep every pass in named layers (Blender's
`ViewLayer.Combined`, its compositor's File Output `Image`, Nuke's `beauty.R`) have no main
picture and show black at the file's size, as After Effects shows them; EXtractoR (and
Cryptomatte and the 3D Channel effects) read every layer and channel by name.

Footage on its own keeps only the channels of its picture (a single-part file still
decompresses all of its pixels to read them). Once an effect reads an item's channels
(EXtractoR, Cryptomatte, the 3D Channel effects), each frame, the first included, is decoded
once for the picture and the effects together, and only the channels the effects pick are
read (EXtractoR's channel names, Cryptomatte's layer, the 3D Channel effects' channel popups).
The decoded channels are kept for a while, in the one memory budget the caches share
(Settings ▸ Memory & CPU, see [preferences.md](preferences.md)): the least valuable item goes
first, whichever cache holds it, and among channel sets and frames that cost the same to decode
again, the least recently used; in the browser the channels take at most 256 MB, the footage
frames' cap there. Files still in
use stay whatever their size. The picture is kept once, converted: its own R, G, B and A planes are
not kept beside it, unless an effect names one of them. Several frames asking for the same
file at once wait for one decode. Once no enabled effect reads the item any more, its frames
go back to the picture's channels alone.

The parameters that pick channels (EXtractoR's Red, Green, Blue and Alpha, Cryptomatte's Layer
and Layer Name, 3D Channel Extract's 3D Channel, ID Matte's Aux. Channel, IDentifier's Channel Type) can't be animated, as in After Effects, where they have no
stopwatch either: they take no keyframes and no expression. A document that animated one
opens with its first value.

The Cryptomatte effect keys objects by their Cryptomatte ID passes, with the names from the
file's manifest. Pick them with the eyedropper next to its Selection, then click in the
Composition viewer (Shift adds, Alt or Ctrl removes). Matte Only shows the matte as grey in
RGB over full alpha, as After Effects' Cryptomatte plug-in does; projects saved before that
change keep their matte in alpha as well. Its Layer popup lists the Cryptomatte
layers the footage has (a file with only `CryptoMaterial` shows just that), and the standard
`CryptoObject`, `CryptoMaterial` and `CryptoAsset` when the layer has no Cryptomatte footage. The
stored Layer value is unchanged for those three, so older projects load as they were while each kind appears once. With
several layers of one kind (`A.CryptoObject`, `B.CryptoObject`) the first keeps the standard
value; the others, like any other layers, are stored as 3 and up in the file's name order (so a value of 3 reads another layer in
another file). The popup lists them in Effect Controls and the timeline; scripts and
`prop.get` still see the three standard options.

## Dolby Vision movies

Phones record HDR video as a Dolby Vision layer over an HEVC stream an ordinary player can show
(on an iPhone, an HLG one). EffectCraft shows that base layer, in `hvc1`, `dvh1` and `dvhe`
tracks alike and in Matroska files, which keep the configuration in the video track's block
addition mapping, and leaves the Dolby Vision metadata out. The Project panel's details, Interpret
Footage and the Metadata panel name the configuration a movie carries, for example
`Dolby Vision 8.4 (HLG base layer)`: profile 8, with a base layer compatible with HLG (the second
number: 1 HDR10, 2 SDR, 4 HLG, 6 Ultra HD Blu-ray). An HLG base layer imports as any HLG video
does, with Tone Map HDR to SDR on.

A Dolby Vision stream without such a base layer (profile 5), or with one whose compatibility ID
Dolby hasn't published (the reserved 3, 5, 7 and 15, and 8 to 14), has no picture EffectCraft can
show without the metadata, and File ▸ Import refuses it with a message naming the configuration. What is
read is the video track that plays: a track a fragmented movie declares but never fills is
passed over.

One colour profile serves a whole clip, so a movie whose frames change Dolby Vision profile or
kind of base layer partway, or stop or start being Dolby Vision (clips joined without encoding
them again), is refused as well, with a message saying the configuration changes. Frames that
differ only in the Dolby Vision level play as one clip.

Footage can also come to name such a movie without File ▸ Import reading it: Relink Footage
(`footage.relink`) and the check after a moved project opens point items at files they don't
read, and a file can be written over after its import. A movie import would refuse is refused
again when it is opened to be read, with the same message: nothing of it shows or plays, and the
Project panel, the viewer and `project.summary` (the item's `problem`) say why. A project saved
before EffectCraft refused these movies shows that reason in place of the movie in wrong colours.

Agents: `item.metadata` and `mediaBrowser.fileInfo` report it as `dolbyVision`, and the saved
footage keeps `dolby_vision` (left out when a movie has none, so older projects open and save
unchanged). `file.import` lists a refused file in `errors`, and so does `footage.check` when a
project saved without its footage's metadata points at one.

## Replacing and reloading

Importing a layered file as a composition refreshes the decoded sources used by its layers,
including files overwritten at the same path and byte size.

- **Replace a layer's source** without rebuilding the layer: Alt-drag (Option-drag on macOS) a
  footage item, composition or solid from the Project panel onto a layer in the Timeline. The
  layer keeps its name, timing, transforms, keyframes, expressions, effects, masks, switches,
  parenting and track matte; only its source changes. A source with audio adds Audio properties
  when the layer has none. To replace several selected layers with the selected Project item, press
  Ctrl+Alt+/ (Cmd+Opt+/). Compositions, footage and solids are interchangeable; folders, data files
  and 3D models are not sources, and a composition can't be nested in itself. Alt-dragging onto a
  layer is one layer at a time, as in After Effects.
  Agents: `layer.replaceSource {"item": id, "layers": [ids]}`.
- **File ▸ Replace Footage ▸ File…** (Ctrl+H) points the item at another file. A still stays a
  still, and a sequence item keeps bringing the new numbered file's run; pass
  `sequence: true` to bring a numbered still's whole run (`file.replaceFootage {"path": …,
  "sequence": true}`), or `sequence: false` for one frame. A file with no frame number stays a
  still whatever `sequence` says.
- **Replace with Precomposition (used N times)**, right-clicking a footage item or solid in the
  Project panel, puts the item in a new composition of its size,
  pixel aspect and frame rate, in the same folder, and switches every layer in every composition
  that used the item to that composition. Layers keep their timing, transforms, effects and
  masks, and the item stays in the project. The composition lasts as long as the footage, or as
  the longest layer that showed a still or solid. One undo step (`file.replaceWithPrecomp
  {"item"?}`).
- **Relinking moved files.** `footage.relink {"item": id, "path": …}` points a missing item at
  its file's new location and keeps its interpretation. It also looks for other missing items
  in the same relative locations. If a file is absent or cannot use the saved MPEG-2 picture
  timing, EffectCraft tries a file with the same name beside the one you located. File ▸ Replace
  Footage also searches for companions when you locate a missing item. Both operations take
  one undo step. Use `footage.missing` to see what is still missing.
- **A project moved with its footage** finds it again on open: the footage check that runs after
  File ▸ Open tries each missing file at the same place under the project's new folder (for a
  symbolic link, the folder of the file it points to), without marking the project modified.
  When locating moved files, EffectCraft leaves an MPEG-2 item missing if the candidate cannot
  use its saved picture timing. Use File ▸ Replace Footage on that item to accept different
  timing.
- **File ▸ Reload Footage** (Ctrl+Alt+L) reads the files again. A sequence picks up frames
  added to its folder (a render still in progress) and keeps its interpretation, except a
  colour profile read from the file (an ACES OpenEXR's), which follows the first frame as it is
  now (or goes, when the file no longer names one); a still is read as its one file, even when
  numbered files sit next to it.

**File ▸ Dependencies ▸ Relink Missing Footage…** searches a chosen folder and its subfolders
for missing source files on the desktop. It relinks unique exact filenames whose decoded type,
dimensions, codec and audio/video flags agree with the saved footage (movies and audio also
require matching native frame rate and frame count). MPEG-2 footage must support the saved
timing. If a matched file changes size or modification time during the search, it stays
unresolved. If no matching file is visible, the item appears as not found (`notFound` in the
command report, with no candidates listed, so no excluded path is exposed). Access lost
during the search is treated the same way: a match whose file, or one of whose sequence
frames, is no longer visible when the result is applied becomes `notFound` with its
candidates cleared, while other stable matches can still relink. That differs from a
sequence whose first frame is visible and matches but another saved frame is missing or
outside the allowed folders: the sequence stays unresolved, the candidate stays listed at
low confidence, and its reason in the command report (`items[].candidates[].reason`, in the
`wait: true` result or the job report from `jobs.wait` / `jobs.list`) says the sequence is
incomplete. The Progress panel only reports the search's progress and completion, not that
per-item reason. If access to the first frame itself is lost during the search, the item
becomes `notFound` instead and the incomplete-sequence reason goes with the cleared
candidate. The search checks path visibility and presence for every frame. It opens
the candidate for metadata, so a later frame can still fail when playback reads it. Run the search again after restoring
access or finishing changes to the file. Each candidate gets a confidence rating and
a reason based on metadata. Matching metadata does not guarantee identical contents. Duplicate
filenames remain unresolved even if only one copy can be accessed or decoded. Use Replace Footage to
choose them manually.

Relinking preserves item names, interpretation, layer timing and the saved sequence range, and
the entire operation is one undo step. Sequences require every saved frame in the new folder;
extra frames do not extend the range. Existing files are untouched. Layer-specific/page-specific
footage, models and embedded data are left unresolved. Symlinks are skipped, unreadable folders
fail the search without edits, and searches are limited to 100,000 entries. Browser folder
relinking is unavailable.

Agents: `file.relinkFootage {"folder": "/moved/shots", "dryRun": true, "wait": true}` returns
a report without edits. Omit `dryRun` to apply unique high-confidence matches. Without `wait`,
the command returns a cancellable job; `jobs.wait` / `jobs.list` expose its report.
