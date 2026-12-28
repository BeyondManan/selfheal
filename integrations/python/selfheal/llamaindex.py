"""LlamaIndex adapter: FunctionTool wrappers + MCPToolSpec route."""
import json
from typing import Optional
from .core import SelfhealClient, SelfhealError
from .mcp_params import _missing, stdio_params


def make_function_tools(client: Optional[SelfhealClient] = None):
    try:
        from llama_index.core.tools import FunctionTool
    except ImportError as e:
        raise _missing("LlamaIndex", "llama-index-core") from e
    c = client or SelfhealClient()

    def run_tool(agent: str, tool: str, args_json: str = "{}") -> str:
        """Run a selfheal tool sandboxed. args_json: JSON object string."""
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

    return [FunctionTool.from_defaults(fn=run_tool, name="selfheal_run"),
            FunctionTool.from_defaults(fn=heal_verify, name="selfheal_heal_verify")]


def make_mcp_spec(binary: str = "selfheal", db: Optional[str] = None):
    try:
        from llama_index.tools.mcp import BasicMCPClient
    except ImportError as e:
        raise _missing("LlamaIndex MCP tools", "llama-index-tools-mcp") from e
    p = stdio_params(binary, db)
    return BasicMCPClient(f"{p['command']} " + " ".join(p["args"]))
