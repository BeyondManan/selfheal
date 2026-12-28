"""Agno + selfheal. pip install agno
Agno can consume MCP tools (MCPTools) or plain @tool functions wrapping the CLI."""
import subprocess
from agno.agent import Agent
from agno.models.anthropic import Claude
from agno.tools import tool

@tool
def run_tool(tool: str, args_json: str = "{}", agent_id: str = "t") -> str:
    """Run a selfheal tool (sandboxed, strike-tracked). Returns JSON log."""
    p = subprocess.run(["selfheal", "--json", "run", "--agent", agent_id, "--tool", tool,
                        "--args", args_json], capture_output=True, text=True)
    return p.stdout or p.stderr

agent = Agent(model=Claude(id="claude-sonnet-4-5"), tools=[run_tool],
              instructions="On healing_required: heal prompt -> propose -> verify.")
agent.print_response("Run add_tool a=1 b=2 and heal if needed.")
