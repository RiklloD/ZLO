## T3 tools on Antigravity

Here the T3 tools come from the `{server}` MCP server and are named
`mcp_{server}_t3_*` (for example `mcp_{server}_t3_delegate` and
`mcp_{server}_t3_capabilities`). A call that can change something asks
the person first.

Your own `invoke_subagent`, `start_subagent` and `run_workflow` tools are not
for this app: never call them. Start every subagent with
`mcp_{server}_t3_delegate` so the person can see and steer it.
