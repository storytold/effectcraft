# EffectCraft for iPhone and iPad

`apps/effectcraft-ios` runs the shared engine and editor natively: eframe on UIKit, wgpu on Metal.
There is no web view and no Swift. It is an early development port of the desktop interface for a
phone or tablet in landscape, best with a pointer and keyboard; it is not on the App Store.

**It needs two fixes that the pinned winit and egui don't have yet.** Neither can be made here:

- *winit* creates its window outside the app's scene. Apps built with the iOS 27 SDK must declare a
  scene, and only windows in one are shown, so the app starts with a black screen. The fix is the
  0.30.13 backport of [rust-windowing/winit#4723](https://github.com/rust-windowing/winit/pull/4723),
  with the scene set before the root view controller (else a landscape app gets a portrait safe area).
- *egui* lays out for the whole display but sizes the Metal surface with winit's inner size, which on
  iOS is the safe area: the interface is stretched, and cut off at the right.

Until the pinned `rev`s have them, build with checkouts that do (`local-cargo.toml` below). Nothing in
this repository needs `unsafe` for either.

## Build and run

Needs Xcode with an iOS SDK, iOS 18 or newer on the device, and Rust with the iOS targets:

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim
```

Create `packaging/ios/Local.xcconfig` with your team and an identifier it can sign, and
`packaging/ios/local-cargo.toml` with the patched checkouts and a lockfile for them, so the repository's
stays as it is. Git ignores both.

```
DEVELOPMENT_TEAM = ABCDE12345
PRODUCT_BUNDLE_IDENTIFIER = com.example.effectcraft
EFFECTCRAFT_CARGO_CONFIG = packaging/ios/local-cargo.toml
```

```toml
[patch.crates-io]
winit = { path = "/path/to/winit" }
egui = { path = "/path/to/egui/crates/egui" }
# … and every other egui crate the workspace's Cargo.toml patches

[resolver]
lockfile-path = "/path/to/ios-lock/Cargo.lock"
```

Then open `packaging/ios/EffectCraft.xcodeproj` and run the **EffectCraft** scheme, or:

```sh
xcodebuild -project packaging/ios/EffectCraft.xcodeproj -scheme EffectCraft -configuration Release \
  -destination 'generic/platform=iOS' -allowProvisioningUpdates build
```

Performance is only meaningful in Release: Debug builds the interface unoptimised.

## How it differs from the desktop app

- **Files.** Open, Import, Replace Footage and the script dialogs show the Files picker. What is
  picked is kept in `Documents/Imported`, in a folder of its own, before the engine reads it: up to 64
  files, or a folder of up to 4,096 files, 16 levels and 32 GB; links are refused.
- **Saving.** Save As and the export commands write to a new folder in `Documents/Saved`, and once
  the file is complete offer it to Files. Cancelling that keeps the app's copy. Save writes the open
  project in place, in Documents. The Render Queue writes to `Documents/Exports`. Everything in
  Documents is in the Files app under On My iPhone ▸ EffectCraft.
- **Leaving the app.** When the app stops being active the preview stops, a render pauses until it is
  active again, and unsaved changes are written as a recovery copy, which the next launch offers.
- **Memory.** iOS ends an app over its limit. The app asks iOS how much it may use and sets **RAM
  Reserved for Other Applications** and the GPU's viewer frames from it; the shares and why are in
  [`src/memory.rs`](../../apps/effectcraft-ios/src/memory.rs). It is the engine's one budget, not a
  second one. The setting starts from there at every launch. When little is left, or iOS warns, the preview stops and the memory caches are cleared.
- **Display.** UI Scale 100 % is 60 % of the desktop size. The menu and tool bars stay in the safe
  area; the panels also use half of the corner space on the side without the cutout.
- **Keyboard.** Hardware keyboards use the macOS shortcuts (⌘S, ⌘Z, ⌥ …) by key position on the US
  layout; text and input methods come from UIKit.
- **First launch.** The Small Screen workspace, a 2 GB disk cache (iOS doesn't tell the engine how
  much of the disk is free) and no caching while idle, all changeable in Settings.

## Known limits

- Not designed for touch: controls are small, and there is no long-press menu or multi-touch editing.
- Decoders, render buffers and the GPU compositor's own pools are not in the memory budget; a large
  composition can still be too much.
- A project's absolute footage paths point into the app's folder, which moves when iOS updates or
  reinstalls the app: File ▸ Dependencies ▸ Relink Missing Footage finds them again.
- The Choose buttons in Settings, external effect helpers and watching folders outside the app don't
  work. Photos import, a share sheet, an app icon and everything the App Store needs are missing.

## Checks

The portable parts (layout, keys, files, memory limits) are tested on any host:

```sh
cargo test -p effectcraft-ios
cargo clippy -p effectcraft-ios --target aarch64-apple-ios --config packaging/ios/local-cargo.toml -- -D warnings
```

`check.py` drives the running app: graphics adapter, safe layout, shortcuts, save and reopen, PNG and
H.264 export, and optionally playback. Build with `EFFECTCRAFT_CARGO_FEATURES = control` in
`Local.xcconfig`; without it the automation channel isn't in the app. On a device:

```sh
export EFFECTCRAFT_CONTROL_TOKEN=$(openssl rand -hex 32)
xcrun devicectl device process launch --device NAME --terminate-existing \
  --environment-variables "{\"EFFECTCRAFT_CONTROL_TOKEN\": \"$EFFECTCRAFT_CONTROL_TOKEN\"}" \
  com.example.effectcraft --control=9877
iproxy 9877:9877 &
python3 packaging/ios/check.py 9877 --play 20
```
