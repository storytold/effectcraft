---
title: EffectCraft keeps using a lot of RAM after previewing on Linux
description: Try glibc memory settings for one EffectCraft launch and compare RAM use and speed.
verified: 0.26.0
---

## Symptoms

If EffectCraft still uses a lot of RAM after a preview finishes, you can try launching it with `MALLOC_ARENA_MAX=2` on Linux distributions that use glibc.

## Fix

1. Launch EffectCraft as usual. On the **Disk** page in Preferences, turn off **Enable Disk Cache**. Open the project and turn off **Composition ▸ Preview ▸ Cache Frames When Idle** to stop automatic preview prefetching.
2. In the **Preview** panel, turn on **Cache Before Playback** and start a preview. Note how long playback takes to start, EffectCraft’s peak RAM use, and its RAM use after you stop playback. Time an export of the same composition.
3. Save your work and close EffectCraft. Open a terminal in the folder containing the AppImage and run the command below. Replace the filename with your downloaded filename.

   ```sh
   MALLOC_ARENA_MAX=2 ./effectcraft-0.26.0-linux-x86_64.AppImage
   ```

   For an installed desktop binary on your path, run `MALLOC_ARENA_MAX=2 effectcraft`. To try the same setting for a CLI export, put `MALLOC_ARENA_MAX=2` before your usual `effectcraft-cli render` command.

   If your `GLIBC_TUNABLES` already contains `glibc.malloc.arena_max`, set that entry to `2` for the trial. It takes precedence over `MALLOC_ARENA_MAX`.
4. Repeat with the same project and preview and export settings. To compare how much RAM each launch keeps after clearing the preview cache, choose **Edit ▸ Purge ▸ All Memory** and check RAM use again.
5. If RAM use is still high after the purge, close EffectCraft and try both glibc thresholds together with the arena limit. If you already use `GLIBC_TUNABLES`, retain your other settings in the colon-separated list.

   ```sh
   MALLOC_ARENA_MAX=2 \
     GLIBC_TUNABLES=glibc.malloc.mmap_threshold=1048576:glibc.malloc.trim_threshold=0 \
     ./effectcraft-0.26.0-linux-x86_64.AppImage
   ```

   Repeat the measurements with the same project and settings.
6. Restore your preview and disk cache preferences after the comparison. To stop applying the glibc settings, close EffectCraft and launch it as usual.

## Why this happens

glibc can keep freed memory available for reuse. Limiting the number of memory pools can reduce how much RAM it holds. The thresholds let glibc return large blocks and trim unused memory more readily. These settings can slow down preview or export. [glibc memory settings](https://sourceware.org/glibc/manual/latest/html_node/Memory-Allocation-Tunables.html)

## Still stuck?

Report your EffectCraft version, Linux distribution, project and preview settings, and measurements from each launch. [Issue tracker](https://github.com/storytold/effectcraft/issues)
