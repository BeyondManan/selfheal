"""LangChain / LangGraph / Deep Agents adapter.

Two routes: (a) native MCP tools via langchain-mcp-adapters `MultiServerMCPClient`
(async), (b) plain StructuredTools wrapping the core client (sync, no adapter dep
beyond langchain-core). Deep Agents additionally loads the skill dir: see
`deep_agents_skill_dir`."""
import json
from typing import Optional
from .core import SelfhealClient, SelfhealError
from .mcp_params import _missing, stdio_params


async def make_mcp_tools(binary: str = "selfheal", db: Optional[str] = None):
    try:
        from langchain_mcp_adapters.client import MultiServerMCPClient
    except ImportError as e:
        raise _missing("LangChain MCP adapters", "langchain-mcp-adapters") from e
    p = stdio_params(binary, db)
    client = MultiServerMCPClient({"selfheal": {**p, "transport": "stdio"}})
    return await client.get_tools()


def make_cli_tools(client: Optional[SelfhealClient] = None):
    """Sync StructuredTools (run/heal/report) — usable in LangGraph nodes directly."""
    try:
        from langchain_core.tools import StructuredTool
    except ImportError as e:
        raise _missing("LangChain core", "langchain-core") from e
    c = client or SelfhealClient()

    def _run(agent: str, tool: str, args_json: str = "{}") -> str:
        try:
            log = c.run_tool(agent, tool, json.loads(args_json or "{}"), raise_on_failure=False)
            return json.dumps(log)
        except SelfhealError as e:
            return json.dumps({"error": str(e), "exit_code": e.exit_code, "payload": e.payload})

    def _heal_prompt(log_id: int) -> str:
        return json.dumps(c.heal_prompt(log_id))

    def _heal_verify(patch_id: int) -> str:
        try:
            return json.dumps(c.heal_verify(patch_id))
        except SelfhealError as e:
            return json.dumps({"error": str(e), "exit_code": e.exit_code, "payload": e.payload})

    return [
        StructuredTool.from_function(_run, name="selfheal_run",
            description="Run a selfheal tool sandboxed (agent, tool, JSON args)."),
        StructuredTool.from_function(_heal_prompt, name="selfheal_heal_prompt",
            description="Get the surgical healer prompt for a failed log id."),
        StructuredTool.from_function(_heal_verify, name="selfheal_heal_verify",
            description="Verify a pending patch by re-executing the original failing call."),
    ]


def deep_agents_skill_dir() -> str:
    """Path to the bundled selfheal SKILL.md dir for create_deep_agent(skills=[...])."""
    import pathlib
    return str(pathlib.Path(__file__).parent / "skills" / "selfheal")
