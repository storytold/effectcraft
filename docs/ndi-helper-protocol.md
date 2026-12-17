# NDI output helper protocol

Video ▸ Video Device ▸ NDI sends the Video Preview picture to the network as an NDI source. It
works through an [external helper](external-helpers.md), the program `effectcraft-helper-ndi`
(`helpers/ndi/`), because NDI has no open protocol: sending needs the NDI runtime that the user
installs from [ndi.video](https://ndi.video) (NDI Tools or the NDI Runtime), and calling it needs
`unsafe` code, which the EffectCraft workspace forbids. EffectCraft's side
(`crates/helper-host`, `ndi`) is safe Rust, bundles nothing from NDI and links nothing at build
time. NDI is a registered trademark of Vizrt NDI AB.

This page covers only what is different from the [effect helper protocol](external-helpers.md#protocol-version-1):
the process model (child process, JSON lines, `@ec-helper ` prefix, frame exchange file, a helper
that crashes or hangs is stopped) is the same. Unlike an effect helper it is not counted toward the
block list: the user starts it, it never restarts by itself, and a failure ends that output with
a message.

## What the user sees

- **Settings ▸ Video**: Enable Video Preview Output on, Video Device **NDI**. No window opens.
  Other computers (and programs on this one) list the source as `<computer name> (EffectCraft)`.
- **Resolution** follows the composition: the stream is always the composition's width × height
  and frame rate, whatever Resolution the viewer is at. A viewer at Half or Quarter is stretched up
  to the composition's size. Changing composition changes the stream's size and keeps its name.
- **Video Output During Playback** and **Disable Video Output When in Background** apply as they do
  for the preview window. With the output off during playback the last picture stays up. The
  helper keeps running in the background, so receivers keep their source; only pictures stop.
- **Alpha** is sent (RGBA), so a receiver can key the composition.
- A picture that is still waiting when a newer one arrives is dropped: a slow receiver or helper
  makes the preview skip frames and never makes EffectCraft wait.
- **Errors** say what is wrong in the status bar: the helper is not installed, the NDI runtime is
  not installed, the helper stopped. Turning Enable Video Preview Output off and on tries again.
- The last picture is sent again twice a second, so a receiver that connects later still gets one.
  This goes on while the output is paused or EffectCraft is in the background (receivers see the
  last picture, not a lost source).

While Region of Interest or Extended Viewer is on, the viewer's picture is not the composition, so
nothing new is sent (the last picture stays up) and the status bar says so.

A composition over 8192 × 8192 pixels, or with a frame rate that can't be sent, is not sent; the
status bar says so once and the output carries on for other compositions.

Mirror on Computer Monitor off hides the Composition panel during playback for NDI too.

## Starting and finding it

- **Only the app's own install folder.** The program is found in `helpers/` next to the EffectCraft
  executable (`Contents/Helpers` in a macOS bundle), and nowhere else: not the settings folder,
  `EFFECTCRAFT_HELPER_PATH`, `PATH` or the current folder. Effect-helper scans skip it.
- **The user decides.** The helper starts only when the user turns on Enable Video Preview Output
  with Video Device NDI.
- **Where the runtime is.** The helper opens the NDI runtime from the folder in
  `NDI_RUNTIME_DIR_V6` (the NDI installer sets it), then from the system's library search:
  `Processing.NDI.Lib.x64.dll` (`...arm64.dll`) on Windows, `libndi.dylib` on macOS,
  `libndi.so.6` on Linux.

## Messages

EffectCraft starts the helper with `--effectcraft-helper`. All messages are one JSON object per
line; replies start with `@ec-helper `.

| Request | Reply | |
|---|---|---|
| `{"op":"hello","version":1,"frames":"<path>","ndi":1}` | `{"op":"hello","version":1,"name":"NDI output","helper_version":"0.1.0","loads":[],"ndi":{"version":1,"app_min":"0.26.0","runtime":true}}` | First message. The helper opens `frames` and loads the NDI runtime before it answers. If it can't, it answers `error` with a message for the user and exits. A different `version` or `ndi.version` means EffectCraft won't use it. |
| `{"op":"ndi.open","name":"EffectCraft","width":1920,"height":1080,"rate":[30000,1001],"frame":{"offset":0,"len":8294400}}` | `{"op":"ndi.opened"}` | Creates the source. `frame` is where each picture is: `width × height` pixels of 8-bit RGBA, **not premultiplied**, rows top to bottom, no padding (`len` = `width × height × 4`). A second `ndi.open` replaces the first. |
| `{"op":"ndi.frame","frame":7}` | `{"op":"ndi.sent","frame":7}` | The picture in `frame` is ready. The helper reads it, sends it, and answers when it no longer needs the memory. `frame` is a counter the reply repeats. |
| `{"op":"ndi.close"}` | `{"op":"ndi.closed"}` | Removes the source. |
| `{"op":"ping"}` | `{"op":"pong"}` | Heartbeat. |
| `{"op":"shutdown"}` | none | Exit. |

`{"op":"error","message":"…"}` may answer any request; the message is shown to the user as it is.
A reply that doesn't parse, or isn't the one expected, or doesn't come within
`EFFECTCRAFT_HELPER_NDI_TIMEOUT` seconds (default 10; `EFFECTCRAFT_HELPER_LOAD_TIMEOUT`, default
60, for `hello`) stops the helper.

Pictures are limited to 8192 × 8192 pixels in all.

## Building and installing the helper

`helpers/ndi/` is its own Cargo project, outside the workspace:

```
cd helpers/ndi
cargo build --release
```

Copy `target/release/effectcraft-helper-ndi` (`.exe` on Windows) into `helpers/` next to the
EffectCraft executable. Its dependencies are `libloading` (ISC), `serde` and `serde_json`
(MIT OR Apache-2.0), all on the [allowed licences](https://github.com/storytold/craft-contrib/blob/main/standards/licences.md).

## Not done

- No audio.
- Packaging does not ship the helper yet; it is built and copied by hand.
- Pixel aspect ratio is not sent; the stream is the composition's pixels as they are.
- The picture is the 8-bit viewer image, so a 16 or 32 bpc composition is sent at 8 bpc.
