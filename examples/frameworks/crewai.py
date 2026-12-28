"""CrewAI + selfheal (CLI-as-tool; works regardless of MCP support). pip install crewai"""
import json, subprocess
from crewai import Agent, Crew, Task
from crewai.tools import BaseTool
from pydantic import BaseModel, Field

class RunToolInput(BaseModel):
    tool: str = Field(description="selfheal tool name")
    args_json: str = Field(description="JSON args object")

class SelfhealRunTool(BaseTool):
    name: str = "selfheal_run"
    description: str = "Execute a selfheal tool (sandboxed, logged). Args as JSON string."
    args_schema: type[BaseModel] = RunToolInput
    def _run(self, tool: str, args_json: str) -> str:
        p = subprocess.run(["selfheal", "--json", "run", "--agent", "t", "--tool", tool,
                            "--args", args_json], capture_output=True, text=True)
        return p.stdout or p.stderr

healer = Agent(role="ToolRunner", goal="Run tools via selfheal and heal 3-strike failures",
               tools=[SelfhealRunTool()], llm="anthropic/claude-sonnet-4-5")
task = Task(description="Run add_tool with a=1,b=2; if exit 3, heal prompt -> propose -> verify.",
            agent=healer, expected_output="Verified result or healed tool report")
print(Crew(agents=[healer], tasks=[task]).kickoff())
