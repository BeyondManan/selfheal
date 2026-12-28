"""CrewAI adapter: BaseTool wrappers over the core client."""
import json
from typing import Optional, Type
from .core import SelfhealClient, SelfhealError
from .mcp_params import _missing


def _bases():
    try:
        from crewai.tools import BaseTool
        from pydantic import BaseModel, Field
    except ImportError as e:
        raise _missing("CrewAI", "crewai") from e
    return BaseTool, BaseModel, Field


def make_tools(client: Optional[SelfhealClient] = None):
    BaseTool, BaseModel, Field = _bases()
    c = client or SelfhealClient()

    class RunInput(BaseModel):
        agent: str = Field(description="selfheal agent id or name")
        tool: str = Field(description="tool name")
        args_json: str = Field(default="{}", description="JSON args object")

    class RunTool(BaseTool):
        name: str = "selfheal_run"
        description: str = "Run a selfheal tool sandboxed; returns the JSON execution log."
        args_schema: Type[BaseModel] = RunInput
        def _run(self, agent: str, tool: str, args_json: str = "{}") -> str:
            try:
                return json.dumps(c.run_tool(agent, tool, json.loads(args_json or "{}"),
                                               raise_on_failure=False))
            except SelfhealError as e:
                return json.dumps({"error": str(e), "exit_code": e.exit_code})

    class VerifyInput(BaseModel):
        patch_id: int = Field(description="pending patch id")

    class VerifyTool(BaseTool):
        name: str = "selfheal_heal_verify"
        description: str = "Verify a pending selfheal patch (re-runs original call; auto-reverts on failure)."
        args_schema: Type[BaseModel] = VerifyInput
        def _run(self, patch_id: int) -> str:
            try:
                return json.dumps(c.heal_verify(patch_id))
            except SelfhealError as e:
                return json.dumps({"error": str(e), "exit_code": e.exit_code, "payload": e.payload})

    return [RunTool(), VerifyTool()]
