# Connect OpenCode and export from EffectCraft

## Connection

OpenCode discovers the skill automatically in the EffectCraft checkout. To use it from another project, copy the whole skill directory to that project's `.opencode/skills/` or to `~/.config/opencode/skills/` for user-wide discovery. Register the EffectCraft MCP server separately.

For OpenCode V2, add the following server under `mcp.servers` in `opencode.json`. Replace the paths with the installed CLI and existing folders for inputs and outputs. Remove `--headless` if the intended target is the open EffectCraft window and the ArtCraft Launcher is configured to let agents use it.

```json
{
  "mcp": {
    "servers": {
      "effectcraft": {
        "type": "local",
        "command": [
          "/path/to/effectcraft-cli",
          "mcp",
          "--headless",
          "--automation-read-root", "/path/to/input",
          "--automation-write-root", "/path/to/output"
        ]
      }
    }
  }
}
```

Run `opencode mcp list` to check the connection. Ask OpenCode to load the `effectcraft` skill. In a connected session, call `get_state` to see the running EffectCraft version and `agent_folders` to see which roots apply. Headless edits apply to that server's document. Desktop edits apply to the open window.

- [OpenCode skill discovery](https://opencode.ai/docs/skills/)
- [OpenCode MCP server configuration](https://opencode.ai/docs/mcp-servers/)
- [EffectCraft agent and CLI guide](https://github.com/storytold/effectcraft/blob/main/docs/agents.md)

## Edit and verify a composition

Use `execute_command` with `comp.new` and `layer.newText` to make a text layer in a new composition. Use the returned layer ID in the next calls. For example, `prop.addKey` with `{"layer": 12, "path": "transform/opacity", "value": 50, "time": 1, "timeBase": "comp"}` writes an opacity key at one second in the composition. Replace `12` with the actual ID. Read the key back with `get_property` and request a preview at the same time.

## Save or export

Save the project to a full `.ecproj` path inside the write root. Use `render_preview` for an inline image. For a video or image sequence, describe `renderQueue.add`, the queue settings commands and `renderQueue.render` on the running instance. Set the intended output path explicitly and choose the output module for that format. Inspect the returned queue items and their errors before reporting the output complete. If an export depends on footage, inspect `get_project` for missing media first.
