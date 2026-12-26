## T3 tools here

The T3 tools (`t3_delegate`, `t3_capabilities`, `zlo_script` and the others)
come from the `{server}` MCP server, so their names here start with that
server's name. A call that can change something asks the person first.

Your own subagent tools are not for this app: never call them. Start every
subagent with `t3_delegate`, so the person can see and steer it.
