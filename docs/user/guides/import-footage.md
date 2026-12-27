---
title: Import footage and image sequences
description: Bring video, images and numbered image sequences into an EffectCraft project, and change how footage is read.
order: 50
verified: 0.9.2
---

Choose **File ▸ Import ▸ File...** (Ctrl+I) and pick your files, or drop files on the EffectCraft window. Numbered stills such as `shot_0001.png` can import as one sequence that plays like a movie.

Shortcuts on this page use Ctrl. On macOS, use Cmd instead of Ctrl and Option instead of Alt.

## Import files

1. Choose **File ▸ Import ▸ File...** to pick one file. Use **File ▸ Import ▸ Multiple Files...** to pick several.
2. Photoshop and PDF or Illustrator files first ask whether to import them as footage or as a composition.
3. The footage appears in the Project panel. Drag it onto the Composition viewer to make a layer where you drop it, or into the Timeline. If no composition is open, dropping it on the empty viewer makes a new composition from it.

You can also drop files or folders on the window. Files dropped on the Composition viewer become layers there. A dropped Photoshop file asks how to import it, as **File ▸ Import ▸ File...** does. The **Media Browser** (**Window ▸ Media Browser**) browses folders and imports what you pick.

## Import an image sequence

1. Choose **File ▸ Import ▸ File...** and open the folder of the sequence.
2. Tick **Collapse sequences** under the list (it stays as you leave it). Each numbered run then shows as one entry with its frame range and number of files, for example `shot_[0001-0250].png`. Select one or add more with Ctrl-click (Cmd-click on macOS) or Shift-click. Each imports as its own sequence. With **Collapse sequences** off, pick any one numbered file of the run.
3. Tick the sequence option under the list, for example **PNG Sequence**. Picking a collapsed run ticks it automatically, even if you had unticked it by hand; the tick belongs to that pick, so with **Collapse sequences** off, tick it yourself after picking a frame. When it is off, the files import as separate stills. The run it found and its missing frames show next to it.
4. Set **Frame rate (fps)**. The default comes from **Sequence Footage** on the Import page of the preferences (**Edit ▸ Preferences ▸ Import...**; on macOS: **EffectCraft ▸ Settings... ▸ Import...**), which is 30 fps.
5. Click **Import**. The run arrives as one footage item named like `shot_[0001-0250].png`.

In the file list, the arrow keys move, Shift+arrow extends the selection, Enter opens a folder or imports, and Backspace goes up a folder. **System Dialog…** opens your system's file dialog instead. To use it every time, turn on **Use System File Dialog for Import** on the Import page of the preferences. An **Import Image Sequence** dialog then asks how to import the numbered files you pick.

**Force alphabetical order** plays frames in name order. Selected collapsed runs stay separate. With **Collapse sequences** off, select one image to bring in every image of that type in the folder. Use this for files whose numbering does not give the right order.

Stills in PNG, JPEG, TIFF, OpenEXR, BMP, WebP, Targa (`.tga`), Radiance HDR (`.hdr`), DPX and Cineon (`.cin`) can form a sequence. PSD, SVG and PDF files import one by one.

If the numbering skips a frame, EffectCraft shows colour bars for it. Put the missing files in the folder and choose **File ▸ Reload Footage** to fill the gap.

## Change how footage is read

Select the footage in the Project panel and choose **File ▸ Interpret Footage ▸ Main...** (Ctrl+Alt+G). The dialog has **Alpha**, **Assume this frame rate** and **Start Timecode**, among others. A change applies everywhere the footage is used.

For example, a 250-frame sequence at 25 fps lasts 10 seconds. At 24 fps it lasts 10.4 seconds.

## Replace or reload footage

- **File ▸ Replace Footage ▸ File...** (Ctrl+H) points the item at another file.
- **File ▸ Reload Footage** (Ctrl+Alt+L) reads the files again. A sequence picks up frames added to its folder.

If footage shows as missing, see [Footage is missing or offline](../troubleshooting/footage-missing.md).

## Linux with Wayland

Dragging files onto the window does not work on native Wayland sessions. Use **File ▸ Import ▸ File...** instead.
