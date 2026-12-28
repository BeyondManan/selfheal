"""Google ADK adapter: MCPToolset (stdio) + FunctionTool wrappers over the core."""
import json
from typing import Optional
from .core import SelfhealClient, SelfhealError
from .mcp_params import _missing, stdio_params


def make_toolset(binary: str = "selfheal", db: Optional[str] = None):
    try:
        from google.adk.tools.mcp_tool.mcp_toolset import MCPToolset, StdioConnectionParams
        from mcp.client.stdio import StdioServerParameters
    except ImportError as e:
        raise _missing("Google ADK", "google-adk") from e
    p = stdio_params(binary, db)
    return MCPToolset(connection_params=StdioConnectionParams(
        server_params=StdioServerParameters(command=p["command"], args=p["args"], env=p.get("env"))))


def make_function_tools(client: Optional[SelfhealClient] = None):
    """FunctionTools with docstring schemas — no MCP needed."""
    try:
        from google.adk.tools import FunctionTool
    except ImportError as e:
        raise _missing("Google ADK", "google-adk") from e
    c = client or SelfhealClient()

    def run_tool(agent: str, tool: str, args_json: str = "{}") -> dict:
        """Run a selfheal tool sandboxed. args_json: JSON object string."""
        try:
            return c.run_tool(agent, tool, json.loads(args_json or "{}"), raise_on_failure=False)
        except SelfhealError as e:
            return {"error": str(e), "exit_code": e.exit_code}

    def heal_prompt(log_id: int) -> dict:
        """Surgical healer prompt (system+user) for a failed execution log."""
        return c.heal_prompt(log_id)

    return [FunctionTool(func=run_tool), FunctionTool(func=heal_prompt)]
