"""Semantic Kernel adapter: native plugin over the core client."""
from typing import Optional
from .core import SelfhealClient, SelfhealError
from .mcp_params import _missing


def make_plugin(client: Optional[SelfhealClient] = None):
    try:
        import semantic_kernel as sk
        from semantic_kernel.functions import kernel_function
    except ImportError as e:
        raise _missing("Semantic Kernel", "semantic-kernel") from e
    c = client or SelfhealClient()

    class SelfhealPlugin:
        @kernel_function(name="run_tool", description="Run a selfheal tool sandboxed; returns JSON log.")
        def run_tool(self, agent: str, tool: str, args_json: str = "{}") -> str:
            import json
            try:
                return json.dumps(c.run_tool(agent, tool, json.loads(args_json or "{}"),
                                              raise_on_failure=False))
            except SelfhealError as e:
                return json.dumps({"error": str(e), "exit_code": e.exit_code})

        @kernel_function(name="heal_verify", description="Verify a pending selfheal patch by re-execution.")
        def heal_verify(self, patch_id: int) -> str:
            import json
            try:
                return json.dumps(c.heal_verify(patch_id))
            except SelfhealError as e:
                return json.dumps({"error": str(e), "exit_code": e.exit_code, "payload": e.payload})

    return SelfhealPlugin()
