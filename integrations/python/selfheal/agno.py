"""Agno adapter: @tool functions (and MCPTools where available)."""
import json
from typing import Optional
from .core import SelfhealClient, SelfhealError
from .mcp_params import _missing, stdio_params


def make_tools(client: Optional[SelfhealClient] = None):
    try:
        from agno.tools import tool
    except ImportError as e:
        raise _missing("Agno", "agno") from e
    c = client or SelfhealClient()

    @tool
    def run_tool(agent_id: str, tool: str, args_json: str = "{}") -> str:
        """Run a selfheal tool sandboxed (strike-tracked). args_json: JSON object string."""
        try:
            return json.dumps(c.run_tool(agent_id, tool, json.loads(args_json or "{}"),
                                          raise_on_failure=False))
        except SelfhealError as e:
            return json.dumps({"error": str(e), "exit_code": e.exit_code})

    @tool
    def heal_prompt(log_id: int) -> str:
        """Surgical healer prompt for a failed execution log id."""
        return json.dumps(c.heal_prompt(log_id))

    @tool
    def heal_verify(patch_id: int) -> str:
        """Verify a pending selfheal patch by re-execution (auto-revert on failure)."""
        try:
            return json.dumps(c.heal_verify(patch_id))
        except SelfhealError as e:
            return json.dumps({"error": str(e), "exit_code": e.exit_code, "payload": e.payload})

    return [run_tool, heal_prompt, heal_verify]


def make_mcp_tools(binary: str = "selfheal", db: Optional[str] = None):
    try:
        from agno.tools.mcp import MCPTools
    except ImportError as e:
        raise _missing("Agno MCP", "agno") from e
    p = stdio_params(binary, db)
    return MCPTools(command=f"{p['command']} " + " ".join(p["args"]))
