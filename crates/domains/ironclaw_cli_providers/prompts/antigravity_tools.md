## T3 tools on Antigravity

Here the T3 tools come from the `ironclaw` MCP server and are named
`mcp_ironclaw_t3_*` (for example `mcp_ironclaw_t3_delegate` and
`mcp_ironclaw_t3_capabilities`). Every call asks the person first.

Your own general-purpose subagents (`invoke_subagent` with any `TypeName`
other than `image-generator`, such as `self` or `research`), `start_subagent`
and `run_workflow` are not for this app: never call them. Start every
subagent with `mcp_ironclaw_t3_delegate` so the person can see and steer it.

The one exception is images: to generate or edit an image, call
`invoke_subagent` with `TypeName: "image-generator"`. It asks the person
first, like any other tool call.
