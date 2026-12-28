"""LangGraph + selfheal. pip install langgraph langchain-mcp-adapters"""
import asyncio, subprocess, json
from langchain_mcp_adapters.client import MultiServerMCPClient
from langgraph.prebuilt import create_react_agent
from langchain_anthropic import ChatAnthropic  # any chat model works

async def main() -> None:
    client = MultiServerMCPClient({"selfheal": {"command": "selfheal", "args": ["mcp"],
                                                  "transport": "stdio"}})
    tools = await client.get_tools()
    agent = create_react_agent(ChatAnthropic(model="claude-sonnet-4-5"), tools)
    out = await agent.ainvoke({"messages": [{"role": "user",
        "content": "Run add_tool a=1 b=2 (agent t); heal via propose+verify if it 3-strikes."}]})
    print(out["messages"][-1].content)

asyncio.run(main())
# Fallback without MCP adapters: wrap the CLI as a plain tool.
def selfheal_run(tool: str, args_json: str) -> str:
    p = subprocess.run(["selfheal", "--json", "run", "--agent", "t", "--tool", tool,
                        "--args", args_json], capture_output=True, text=True)
    return p.stdout
