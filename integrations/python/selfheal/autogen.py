"""AutoGen (AgentChat) adapter: MCP tools + plain callables."""
import json
from typing import Optional
from .core import SelfhealClient, SelfhealError
from .mcp_params import _missing, stdio_params


async def make_mcp_tools(binary: str = "selfheal", db: Optional[str] = None):
    try:
        from autogen_ext.tools.mcp import StdioServerParams, mcp_server_tools
    except ImportError as e:
        raise _missing("AutoGen ext", "autogen-ext") from e
    p = stdio_params(binary, db)
    params = StdioServerParams(command=p["command"], args=p["args"], env=p.get("env"))
    return await mcp_server_tools(params)


def make_callables(client: Optional[SelfhealClient] = None) -> dict:
    """Plain functions for AssistantAgent(tools=[...]) or ComponentModel tool schemas."""
    c = client or SelfhealClient()

    def run_tool(agent: str, tool: str, args_json: str = "{}") -> str:
        """Run a selfheal tool sandboxed. args_json is a JSON object string."""
        try:
            return json.dumps(c.run_tool(agent, tool, json.loads(args_json or "{}"),
                                          raise_on_failure=False))
        except SelfhealError as e:
            return json.dumps({"error": str(e), "exit_code": e.exit_code})

    def heal_verify(patch_id: int) -> str:
        """Verify a pending selfheal patch by re-execution."""
        try:
            return json.dumps(c.heal_verify(patch_id))
        except SelfhealError as e:
            return json.dumps({"error": str(e), "exit_code": e.exit_code, "payload": e.payload})

    return {"selfheal_run": run_tool, "selfheal_heal_verify": heal_verify}
