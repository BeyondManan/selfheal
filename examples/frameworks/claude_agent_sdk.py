"""Claude Agent SDK + selfheal. pip install claude-agent-sdk
Skills: `selfheal harness install --harness claude-agent-sdk` writes .claude/skills.
MCP: pass the stdio server so the SDK agent can call selfheal tools directly."""
import asyncio
from claude_agent_sdk import ClaudeAgentOptions, query

async def main() -> None:
    opts = ClaudeAgentOptions(
        mcp_servers={"selfheal": {"type": "stdio", "command": "selfheal", "args": ["mcp"]}},
        allowed_tools=["mcp__selfheal__selfheal_run_tool", "mcp__selfheal__selfheal_heal_prompt",
                       "mcp__selfheal__selfheal_heal_propose", "mcp__selfheal__selfheal_heal_verify"],
        system_prompt="Heal tools with propose+verify; never edit tool code directly.")
    async for msg in query(prompt="Run add_tool a=1 b=2 (agent t); heal if it 3-strikes.", options=opts):
        print(msg)

asyncio.run(main())
