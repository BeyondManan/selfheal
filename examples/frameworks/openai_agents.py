"""OpenAI Agents SDK + selfheal (hosted/local MCP). pip install openai-agents"""
import asyncio
from agents import Agent, Runner
from agents.mcp import MCPServerStdio

async def main() -> None:
    server = MCPServerStdio(params={"command": "selfheal", "args": ["mcp"]},
                            client_session_timeout_seconds=30)
    async with server:
        agent = Agent(name="Healer", instructions="Use selfheal tools; heal on 3 strikes "
                                                  "(prompt -> propose -> verify).", mcp_servers=[server])
        out = await Runner.run(agent, "Run add_tool a=1 b=2 (agent t) and heal if needed.")
        print(out.final_output)

asyncio.run(main())
