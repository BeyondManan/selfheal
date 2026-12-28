"""AutoGen (AgentChat) + selfheal. pip install autogen-agentchat autogen-ext"""
import asyncio, json, subprocess
from autogen_agentchat.agents import AssistantAgent
from autogen_ext.models.anthropic import AnthropicChatCompletionClient
from autogen_ext.tools.mcp import StdioServerParams, mcp_server_tools

async def main() -> None:
    params = StdioServerParams(command="selfheal", args=["mcp"])
    tools = await mcp_server_tools(params)
    agent = AssistantAgent("healer", model_client=AnthropicChatCompletionClient(model="claude-sonnet-4-5"),
                           tools=tools, system_message="Use selfheal tools; on healing_required "
                           "run heal prompt -> propose -> verify.")
    print((await agent.run(task="Run add_tool a=1 b=2 (agent t); heal if needed.")).messages[-1].content)

asyncio.run(main())
