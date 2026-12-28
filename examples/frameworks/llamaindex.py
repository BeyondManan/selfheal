"""LlamaIndex Workflows + selfheal. pip install llama-index-core llama-index-tools-mcp
Route A (MCP): llama_index.tools.mcp.MCPToolSpec. Route B: plain FunctionTool below."""
import asyncio, subprocess
from llama_index.core.workflow import StartEvent, StopEvent, Workflow, step
from llama_index.core.tools import FunctionTool

def run_tool(tool: str, args_json: str = "{}", agent_id: str = "t") -> str:
    p = subprocess.run(["selfheal", "--json", "run", "--agent", agent_id, "--tool", tool,
                        "--args", args_json], capture_output=True, text=True)
    return p.stdout or p.stderr

class HealWorkflow(Workflow):
    @step
    async def run(self, ev: StartEvent) -> StopEvent:
        return StopEvent(result=run_tool("add_tool", '{"a":1,"b":2}'))

print(asyncio.run(HealWorkflow(timeout=60).run()))
