---
name: effectcraft
description: Create and edit EffectCraft compositions, animate layer properties, and preview or export projects using the EffectCraft MCP server or effectcraft-cli.
---

# EffectCraft

Use the EffectCraft MCP tools for an interactive project and `effectcraft-cli` for one-shot operations. Read [setup, export and verification guidance](references/workflow.md) when connecting a server, using the desktop on Wayland or exchanging Lottie files.

1. Start with `get_project` and `get_comp`. Keep the returned item and layer IDs. Names can repeat, and layer indices change as layers are inserted or reordered.
2. Discover only the commands you need with `list_commands` and a filter. Use `describe_command` for the installed version's parameter schema and enabled state.
3. For a new composition, use `comp.new`, then create layers with commands such as `layer.newText`. For an existing layer, use `get_layer` to find property paths. Read the leaf with `get_property` before and after `prop.set`. Use numeric values for numeric properties and the returned options for popup enums.
4. Use `prop.addKey` to start animation. `prop.set` updates an animated property at the target time and edits the static value when the property has no keys. Supply `time` and `timeBase: "comp"` to place a key at a composition time. An offset or stretched layer can have different layer time.
5. Check the composition with `render_preview` at one or more relevant times. Use `save_project` to retain headless work. For a queued export, check the per-item results after rendering.

Use the same MCP session for related edits and their read-back. If a connection drops during an edit, inspect the project before retrying. Use the reported automation roots for files and keep output paths distinct from the project and source footage.

For an installed CLI without MCP, `scripts/probe.sh` prints the running version and capabilities from an empty session. Pass a command filter such as `prop.set` to read matching schemas. The version and command catalog come from the executable in use.
