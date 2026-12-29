---
title: Can EffectCraft open After Effects projects?
description: EffectCraft imports .aep and .aepx projects, but not everything carries over. After Effects plug-ins do not run.
order: 10
verified: 0.27.0
---

Yes. EffectCraft imports After Effects projects (`.aep` and `.aepx`), but not everything in them carries over. After Effects plug-ins do not run in it.

## How to import a project

1. Choose **File ▸ Import ▸ Adobe After Effects Project...**, or drop the file on the window.
2. Pick your `.aep` or `.aepx` file.
3. If anything would be lost, read the list EffectCraft shows, then choose whether to import the rest.

The project's items are added to your open project, in a folder named after the file.

## What may not carry over

EffectCraft tells you what it cannot import. An effect with no EffectCraft version, such as one from a third-party plug-in, arrives as a placeholder. Footage that EffectCraft cannot find shows as missing.

## What else it opens

- Its own projects, saved as `.ecproj`. These are readable, versioned JSON files.
- Lottie animations, with **File ▸ Import ▸ Lottie...**. Each opens as a new composition.
- Photoshop and PDF or Illustrator files, imported as footage or as a composition. See [Import footage and image sequences](../guides/import-footage.md).

## What skills carry over

Expressions are JavaScript with the After Effects object model, such as `wiggle`, `loopOut` and `thisComp.layer("...")`. The panels, shortcuts and effect parameter names follow After Effects.
