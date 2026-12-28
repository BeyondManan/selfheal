"""Semantic Kernel (Python) + selfheal. pip install semantic-kernel
Two routes: (a) native plugin wrapping the CLI (below, version-proof),
(b) MCP client plugin where your SK build supports it."""
import json, subprocess
import semantic_kernel as sk
from semantic_kernel.functions import kernel_function

class SelfhealPlugin:
    @kernel_function(name="run_tool", description="Run a selfheal tool sandboxed; returns JSON log.")
    def run_tool(self, agent: str, tool: str, args_json: str = "{}") -> str:
        p = subprocess.run(["selfheal", "--json", "run", "--agent", agent, "--tool", tool,
                            "--args", args_json], capture_output=True, text=True)
        return p.stdout or p.stderr

    @kernel_function(name="heal_verify", description="Verify a pending selfheal patch by re-execution.")
    def heal_verify(self, patch_id: int) -> str:
        p = subprocess.run(["selfheal", "--json", "heal", "verify", "--patch", str(patch_id)],
                           capture_output=True, text=True)
        return p.stdout or p.stderr

kernel = sk.Kernel()
kernel.add_plugin(SelfhealPlugin(), plugin_name="selfheal")
print("registered selfheal plugin:", list(kernel.plugins))
