## T3 tools on Antigravity

Here the T3 tools come from the `{server}` MCP server and are named
`mcp_{server}_t3_*` (for example `mcp_{server}_t3_delegate` and
`mcp_{server}_t3_capabilities`); `zlo_script` is `mcp_{server}_zlo_script`.
A call that can change something asks the person first.

Your own general-purpose subagents (`invoke_subagent` with any `TypeName`
other than `image-generator`, such as `self` or `research`), `start_subagent`
and `run_workflow` are not for this app: never call them. Start every
subagent with `mcp_{server}_t3_delegate` so the person can see and steer it.

The one exception is images: to generate or edit an image, call
`invoke_subagent` with `TypeName: "image-generator"`. It asks the person
first, like any other tool call.
