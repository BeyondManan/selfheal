"""Pydantic AI + selfheal (MCP stdio, native toolset). pip install pydantic-ai"""
from pydantic_ai import Agent
from pydantic_ai.mcp import MCPServerStdio

server = MCPServerStdio("selfheal", args=["mcp"])  # or: MCPServerStdio("selfheal", args=["mcp", "--http", ...])
agent = Agent("anthropic:claude-sonnet-4-5", toolsets=[server],
              instructions="Run tools via selfheal_run_tool; on healing_required, "
                           "call selfheal_heal_prompt -> propose -> verify.")

result = agent.run_sync("Run tool add_tool with a=1,b=2 on agent t; heal it if needed.")
print(result.output)
