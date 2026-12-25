# Releasing EffectCraft

Every push to the `release` branch runs [`.github/workflows/release.yml`](../.github/workflows/release.yml).
It builds signed installers for macOS and Windows, packages for Linux and FreeBSD, and the web
build, then creates or updates a
**draft** GitHub Release named `EffectCraft v<version>`. Nobody sees a draft until a maintainer
publishes it.

User-facing names say **EffectCraft**. Files, binaries and ids stay lowercase
(`effectcraft-<version>-<platform>-<arch>.<ext>`).

## Cutting a release

1. **Bump the version** on `main`. It lives in one place, `[workspace.package] version` in the
   root `Cargo.toml`:

   ```sh
   cargo xtask version                 # prints the current version, e.g. 0.3.1
   cargo xtask version set 0.4.0       # or 0.4.0-rc.1; updates Cargo.toml and Cargo.lock
   ```

   Open a PR titled `Release: EffectCraft v0.4.0` with that change (`Cargo.toml` and our crates
   in `Cargo.lock` only) and merge it.
2. **Check the gate.** Run `cargo xtask ci` on `main` (it runs clippy and the tests in release
   mode, as CI does), and check that `main`'s CI is green on every platform.
3. **Push `main` to `release`** (a fast-forward): `git push origin main:release`. The `release`
   branch is protected; only maintainers can push to it. The workflow starts by itself.
4. **Wait for the draft.** When every job is green (macOS notarization is the slow part), the
   Releases page has a draft `EffectCraft v0.4.0`, tagged `v0.4.0` on the pushed commit, with
   every artifact and `SHA256SUMS.txt`. Its notes are generated from the merged PRs.
5. **Check it.** Download an installer or two, check them against `SHA256SUMS.txt`, and run
   `effectcraft --version` / `effectcraft-cli --version`. Read the job summaries: a `::warning::`
   means a signing secret was missing and that artifact is unsigned.
6. **Publish** the draft in the GitHub UI (or `gh release edit v0.4.0 --draft=false --latest`),
   with a short *Highlights* section above the generated notes. Publishing creates the `v0.4.0`
   tag. Versions with a pre-release suffix (`-rc.1`) are marked as pre-releases.

Pushing to `release` again before you publish rebuilds the same draft and replaces its assets.
Once the draft is published, the workflow refuses to touch that version again
(`Release v<version> is already published. Bump the version (cargo xtask version set) before
pushing to release.`), so bump it first.

**Test runs:** *Actions › Release › Run workflow* runs the whole pipeline by hand. The optional
`version` input (such as `0.4.0-rc.1`) overrides `Cargo.toml` for that run only: the jobs apply it
with `cargo xtask version set` before building, so the binaries report it too. Signing and the
draft release need the `release` environment, which only the `release` branch can use. Run on
any other branch (`gh workflow run release.yml --ref <branch>`), it is a dry run: the jobs that
sign nothing (Linux, Flatpak, FreeBSD, web) build and check everything, the macOS and Windows
jobs are refused by the environment's branch rule, and no draft release is made.

## Release-ref nightly preparation

The Windows, Linux and macOS preparation for the isolated `EffectCraft Nightly` channel is
documented in [`nightly-release-preparation.md`](nightly-release-preparation.md). The producer
(`nightly.yml`, default branch) and the signer (`nightly-sign.yml`, `release`) keep only their exact
context guards: they run when one of the reviewed manual actors dispatches them, never on a schedule,
and the v3 policy is installed at [`.github/nightly-signing-policy.json`](../.github/nightly-signing-policy.json).
Stable `release.yml`, its schedule, tags, concurrency, environment values and environment rules are
unchanged.

Every Linux Nightly format starts the GUI through the Nightly profile
(`--launch-profile nightly-v1 --profile-root <dir> --`), so its settings, logs, plug-ins, recovery
and caches are its own: the deb/rpm wrapper, the AppImage `AppRun`, the Flatpak wrapper, the Arch
launcher and the `effectcraft` launcher inside the flat Nightly tar (the GUI beside it is
`effectcraft-bin`). A wrapper answers `--version`/`-V` first, and passes an already-selected profile
through, because after the injected `--` either would be a file name. The Nightly Flatpak is the one
sandbox whose own instance id (`ai.storyteller.effectcraft.nightly`) may carry a profile.

Initial installation **and later signer/policy updates** ride an already-intended reviewed stable
release sync, with an appropriate version/build state. Every release-branch push may rebuild or
update a stable draft, or refuse an already-published version. An urgent change that cannot wait
means pausing nightlies with the existing workflow controls and requesting one bounded maintenance
push with its exact stable consequences understood. Pausing must never require a release push. Do
not bypass CI, overwrite a stable release or make a dummy version bump.

Nightlies share the existing Windows signing identity with stable, so a suspected key or signing
service compromise affects **both** channels: stop the nightly workflows, notify the release
maintainers privately, and have the identity's owner revoke/rotate it and assess already-signed
packages.

## What gets built

| Platform | Artifacts | Built on |
|---|---|---|
| macOS 11+ (Apple silicon, Intel, and universal) | `effectcraft-<v>-macos-<arch>.dmg`, `effectcraft-cli-<v>-macos-<arch>.zip` | `macos-15` |
| Windows 10+ x64 | `effectcraft-<v>-windows-x64.msi`, `effectcraft-<v>-windows-x64-portable.zip` | `windows-latest` |
| Windows 10+ x86 (32-bit) | `effectcraft-<v>-windows-x86.msi`, `effectcraft-<v>-windows-x86-portable.zip` | `windows-latest` |
| Windows 11 ARM64 | `effectcraft-<v>-windows-arm64.msi`, `effectcraft-<v>-windows-arm64-portable.zip` | cross-compiled on `windows-latest` |
| Linux x86_64 | `effectcraft-<v>-linux-x86_64.{AppImage,deb,rpm,tar.gz}` | `ubuntu-22.04` |
| Linux aarch64 | `effectcraft-<v>-linux-aarch64.{AppImage,deb,rpm,tar.gz}` | `ubuntu-22.04-arm` |
| Linux riscv64 | `effectcraft-<v>-linux-riscv64.tar.gz` | cross-compiled on `ubuntu-24.04` (CLI smoke-tested under QEMU) |
| Linux AppImage updates | `effectcraft-<v>-linux-{x86_64,aarch64}.AppImage.zsync` | with the AppImages |
| Flatpak x86_64, aarch64 | `effectcraft-<v>-linux-{x86_64,aarch64}.flatpak` (the Linux tarball, repackaged) | `ubuntu-24.04`, `ubuntu-24.04-arm` |
| FreeBSD 15.1 x86_64, aarch64 | `effectcraft-<v>-freebsd-{x86_64,aarch64}.{pkg,tar.gz}` | a FreeBSD 15.1 VM on `ubuntu-latest` (aarch64 cross-compiled there) |
| Web | `effectcraft-web-<v>.zip` (a static site; see [web.md](web.md)) | `ubuntu-latest` |

For macOS, `<arch>` is `aarch64` for Apple silicon, `x86_64` for Intel, or `universal` during the transition.

The ARM64 MSI is installed and run on ARM64 hardware by
[`windows-arm64.yml`](../.github/workflows/windows-arm64.yml).

The MSI's setup wizard ([`installer-ui.wxs`](../packaging/windows/installer-ui.wxs)) lets people
choose the install folder; upgrades and repairs reuse it, and `INSTALLFOLDER="..."` picks it for a
silent (`/qn`) install. [`packaging-lint.yml`](../.github/workflows/packaging-lint.yml) install-tests
that with stub binaries ([`test-msi.ps1`](../packaging/windows/test-msi.ps1), run on a Windows runner
by craft-common-actions' shared `windows-install-policy.yml`): a custom folder,
an upgrade that keeps it, a repair, uninstall, and the all-users default folder (`Program Files\ArtCraft\EffectCraft`). The wizard pages
themselves are checked by hand.

The portable zip ships [`portable.txt`](../packaging/windows/portable.txt) beside `effectcraft.exe`.
That marker (or an `EffectCraft.portable` file) switches on portable mode: the settings folder
(preferences, shortcuts, recovery files, logs, plug-ins) becomes `EffectCraftData\` next to the
exe instead of `%APPDATA%\EffectCraft`. If that folder isn't writable the app logs a warning and
uses `%APPDATA%`. The MSI has no marker. The logic is in `crates/host/src/app_dirs.rs` and works
the same on macOS and Linux; `EFFECTCRAFT_CONFIG_DIR` still wins over it.

Every binary reports its version: `effectcraft --version`, `effectcraft-cli --version` and
*Help › About EffectCraft*.

### Linux: the glibc baseline

Linux binaries link against the glibc of the machine that builds them and need at least that
version wherever they run. The release builds on the oldest GitHub-hosted image,
**Ubuntu 22.04 (glibc 2.35)**, so the packages run on Ubuntu 22.04+, Debian 12+, Fedora 36+ and
RHEL 10. Building on a newer image would silently raise that floor. `packaging/linux/package.sh`
builds the AppImage, `.deb`, `.rpm` and tarball; the workflow then runs the AppImage's
`--version` as a smoke test.

### Linux: riscv64

GitHub has no RISC-V runners, so the `linux-riscv64` job cross-compiles on `ubuntu-24.04` for
`riscv64gc-unknown-linux-gnu`, against riscv64 libraries (X11/Wayland/GL, ALSA) from
ports.ubuntu.com. It ships the tarball only, needs glibc 2.39 (Ubuntu 24.04+, Debian 13+), and runs
`effectcraft-cli --version` under `qemu-riscv64` as a smoke test. `package.sh` cross-compiles when
`CROSS_ARCH`, `CROSS_TARGET` and `CROSS_COMPILE` are set (see its header).

### Linux: AppImage updates and Flatpak

Each AppImage embeds update information
(`gh-releases-zsync|storytold|effectcraft|latest|effectcraft-*-linux-<arch>.AppImage.zsync`), and
the `.zsync` file published beside it lets [AppImageUpdate](https://github.com/AppImageCommunity/AppImageUpdate)
and AppImageLauncher fetch only the changed blocks from the newest published (non-pre-release)
version. `package.sh` writes the `.zsync` when `zsyncmake` (the `zsync` package) is installed; the
workflow checks both.

The `.flatpak` bundles repackage the Linux job's tarball with
`packaging/linux/flatpak-bundle.sh` and `packaging/linux/flatpak/ai.storyteller.effectcraft.bundle.yml`
(no Rust build inside flatpak-builder), then install the bundle and run `effectcraft-cli --version`
in the sandbox. `ai.storyteller.effectcraft.yml` is the from-source manifest for Flathub; packaging
lint keeps the runtime and sandbox permissions of the two identical.

### FreeBSD

GitHub has no FreeBSD runners, so the job builds in a FreeBSD 15.1 VM
(`step-security/freebsd-vm`, pinned by commit) with the packages
[`freebsd.yml`](../.github/workflows/freebsd.yml) uses, and `packaging/freebsd/package.sh` makes a
`/usr/local`-style tarball for each architecture: `tar -xzf effectcraft-<v>-freebsd-<arch>.tar.gz --strip-components 1 -C /usr/local`.
The shared workflow then makes a native `.pkg` from each tarball in the same VM. FreeBSD 15.1 is the
supported baseline for these downloads; the job builds and packages them but does not install or
launch them on FreeBSD, and later FreeBSD releases are not each tested.

## Signing

The macOS and Windows jobs and the draft-release job run in the `release` environment, which only
the `release` branch can use and which holds the signing secrets. The jobs that sign nothing run
without it and get no secrets. Every secret is optional: a missing one produces an unsigned artifact
and a warning in the job summary, never a failed build.

After packaging, run `packaging/macos/verify.sh` to check the default universal build. If you passed
`--arch` to `package.sh`, pass the same value to the verifier, as the release job does.

The verifier checks the DMG checksum and signature, mounts it read-only and checks the app and
Applications link. It checks the app's bundle ID and version, then checks signatures and architectures
for the app and both copies of the CLI (in the app and the standalone ZIP). It reads the GUI and CLI version
banners in each architecture slice without running the binaries, and checks each slice's
signature properties.

Set `MACOS_SIGN_IDENTITY` to the signing identity used by the build. With a value other than empty or
`-`, the verifier requires Developer ID signatures, secure timestamps, the hardened runtime on executables
and a match for `APPLE_TEAM_ID` when supplied. With `APPLE_ID`, `APPLE_PASSWORD` and `APPLE_TEAM_ID` also
set, it requires stapled tickets on the DMG and app and Gatekeeper acceptance as notarized for the
DMG, app and standalone CLI.

| Platform | Secrets |
|---|---|
| macOS (Developer ID signing and notarization) | `APPLE_CERTIFICATE`, `APPLE_CERTIFICATE_PASSWORD`, `KEYCHAIN_PASSWORD`, `APPLE_ID`, `APPLE_PASSWORD`, `APPLE_TEAM_ID` |
| Windows (a certificate, or Azure Trusted Signing) | `WINDOWS_CERTIFICATE`, `WINDOWS_CERTIFICATE_PASSWORD`, or `AZURE_TENANT_ID`, `AZURE_CLIENT_ID`, `AZURE_CLIENT_SECRET`, `AZURE_SIGNING_ENDPOINT`, `AZURE_SIGNING_ACCOUNT`, `AZURE_CERT_PROFILE` |

## Flatpak OCI images

The release run builds and signs the Flatpak OCI images but pushes no registry tag
(`stage-flatpak-oci: true`, storytold/craft-common-actions#536). Publishing the draft starts the
Release workflow's `flatpak-oci` job, which pushes the staged images to
`ghcr.io/storytold/effectcraft` (`<version>-<arch>` and, for a stable version, `stable-<arch>`), so
nothing reaches Flatpak users while the release is a draft. Publish in the GitHub UI or with `gh`
as yourself: a release published with the workflow's `GITHUB_TOKEN` fires no `release` event. If
the job fails, rerun it, or run the Release workflow by hand on `release` with `flatpak-oci-tag`
set to the tag (`v1.2.3`). The staged images expire with the run's artifacts (90 days by default),
so publish before then, or push to `release` again to rebuild the draft.
