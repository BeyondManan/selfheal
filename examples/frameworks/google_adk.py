"""Google ADK + selfheal. pip install google-adk
MCPToolset connects ADK agents to the selfheal MCP server (stdio or --http)."""
import asyncio
from google.adk.agents import Agent
from google.adk.tools.mcp_tool.mcp_toolset import MCPToolset, StdioConnectionParams
from mcp.client.stdio import StdioServerParameters

async def main() -> None:
    toolset = MCPToolset(connection_params=StdioConnectionParams(
        server_params=StdioServerParameters(command="selfheal", args=["mcp"])))
    agent = Agent(name="healer", model="gemini-2.5-pro", tools=[toolset],
                  instruction="Use selfheal_run_tool; heal 3-strike tools via prompt/propose/verify.")
    # Run with your ADK runner/session, e.g. `adk run` or InMemoryRunner.
    print(agent)

asyncio.run(main())
