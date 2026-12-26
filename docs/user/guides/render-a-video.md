---
title: Render a video
description: Add a composition to the Render Queue, choose a format such as H.264, pick where to save and click Render.
order: 40
verified: 0.9.2
---

Select the composition, choose **Composition ▸ Add to Render Queue** (Ctrl+M), set the output file, then click **Render** in the Render Queue panel. The default format is H.264, saved as an `.mp4` file named after the composition.

Shortcuts on this page use Ctrl. On macOS, use Cmd instead of Ctrl and Option instead of Alt.

## Steps

1. Select the composition in the Project panel or open it.
2. Choose **Composition ▸ Add to Render Queue** (Ctrl+M). You can also drag compositions onto the Render Queue panel. Open the panel with **Window ▸ Render Queue** (Ctrl+Alt+0).
3. The queue lists the item with its **Comp Name**, **Status**, **Started** and **Render Time**. Twirl the item open to see **Render Settings:**, **Output Module:** and **Output To**.
4. Click **Output Module:** and choose a format. The menu entries read **Format: H.264**, **Format: QuickTime (ProRes)** and so on.
5. Click the file name next to **Output To** to choose where to save. Alt-click it to edit the name template instead.
6. Check that the **Render** tick box at the left of the item is on. It is on by default, and only ticked items render.
7. Click **Render**. The status changes to **Rendering** with a percentage. Click **Stop** to cancel.

Tick **Notify** to get a sound and a notification when the queue finishes.

## Formats

The **Output Module:** menu lists the formats your build can export:

| Menu entry               | File type                   |
|--------------------------|-----------------------------|
| H.264                    | `.mp4`                      |
| QuickTime (ProRes)       | `.mov`                      |
| QuickTime (Uncompressed) | `.mov`                      |
| HEVC (H.265)             | `.mp4`                      |
| AV1                      | `.mp4`                      |
| WebM (VP9 + Opus)        | `.webm`                     |
| PNG Sequence             | `.png`, one file per frame  |
| JPEG Sequence            | `.jpg`, one file per frame  |
| TIFF Sequence            | `.tif`, one file per frame  |
| OpenEXR Sequence         | `.exr`, one file per frame  |
| Animated GIF             | `.gif`                      |
| WAV                      | `.wav`, audio only          |
| AIFF                     | `.aif`, audio only          |

To keep transparency, choose **Channels: RGB + Alpha** in the **Output Module:** menu. It appears for formats that can store alpha, such as QuickTime (ProRes), QuickTime (Uncompressed) and PNG Sequence. H.264, HEVC, AV1 and JPEG Sequence cannot.

## Add a version number to the file name

To keep every render of a composition, click the menu next to **Output To** and choose **Version Number**. The file name then ends in `_r` and a number, such as `Comp 1_r2.mp4`. Each render takes the next free number: one more than the highest version of that name in the output folder. A file with the plain name, such as `Comp 1.mp4`, counts as version 1. A render never writes over a file because of this number, and the file before stays as it is. Adding the composition to the queue again after it has rendered continues with the next number. Finished items ticked again and duplicated items that render together take one number each, in queue order; until that render starts, two of them can show the same number. A composition added twice before it has rendered gets its own name for the second item (`Comp 1_1_r1`).

The name template shows the number as `[versionNumber]`, for example `[compName]_r[versionNumber].[fileExtension]`. To use a number of your own, Alt-click the file name and type it in place of `[versionNumber]`, such as `[compName]_r5.[fileExtension]`. Choose **Version Number** again to take the ending off. Choosing another name template or another file keeps the version number on, also for each of several selected items that has it.

To give every composition you add to the Render Queue a version number, turn on **Add Version Number to File Name** in **Edit ▸ Preferences ▸ Export...** (where the app has its own menu: **EffectCraft ▸ Settings... ▸ Export...**). Pre-render, Create Proxy and Save Frame As keep their own names.

In the web app, where renders become downloads and there is no output folder to read, each render takes a number above the last render of the Render Queue's items and above every file rendered since the app was opened, for each output module. A render that fails or is stopped part way still uses up its numbers: the files it finished before that are already downloads.

Image sequences number their own files and take no version number; choosing it for several selected items leaves the sequences among them as they are. Version Number cannot be used together with **Append Bit Depth to File Name** or segmented files: such an item fails with a message before anything is written. An earlier EffectCraft that has no Version Number reads `[versionNumber]` as plain text: it writes a file with that text in its name, and the next render there writes over it.

## Render only part of a composition

Click **Render Settings:** and choose **Time Span: Work Area Only** or **Time Span: Length of Comp**. The same menu sets **Quality: Best** or **Quality: Draft** and the resolution (**Resolution: Full**, **Half**, **Third** or **Quarter**).

## Export a Lottie animation instead

Choose **File ▸ Export ▸ Lottie JSON...** to write a composition as `.json` or `.lottie`. EffectCraft lists anything Lottie cannot express. To open one, choose **File ▸ Import ▸ Lottie...**.
