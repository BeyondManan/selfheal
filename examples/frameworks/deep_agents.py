"""LangChain Deep Agents + selfheal. pip install deepagents
Deep Agents loads Agent Skills from .agents/skills natively — `selfheal harness
install --harness deep-agents` places this skill; MCP tools via adapters:    """
import asyncio
from deepagents import create_deep_agent
from langchain_mcp_adapters.client import MultiServerMCPClient

async def main() -> None:
    client = MultiServerMCPClient({"selfheal": {"command": "selfheal", "args": ["mcp"],
                                                  "transport": "stdio"}})
    tools = await client.get_tools()
    agent = create_deep_agent(tools=tools, skills=[".agents/skills/selfheal"],
                              system_prompt="Tools failing 3x must be healed via selfheal propose+verify.")
    out = await agent.ainvoke({"messages": [{"role": "user",
        "content": "Run add_tool a=1 b=2; heal if needed."}]})
    print(out["messages"][-1].content)

asyncio.run(main())
