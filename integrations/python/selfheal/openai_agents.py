"""OpenAI Agents SDK adapter: native MCPServerStdio server."""
from typing import Optional
from .mcp_params import _missing, stdio_params

def make_mcp_server(binary: str = "selfheal", db: Optional[str] = None,
                    timeout: float = 30.0):
    try:
        from agents.mcp import MCPServerStdio
    except ImportError as e:
        raise _missing("OpenAI Agents SDK", "openai-agents") from e
    p = stdio_params(binary, db)
    params = {"command": p["command"], "args": p["args"]}
    if "env" in p:
        params["env"] = p["env"]
    return MCPServerStdio(params=params, client_session_timeout_seconds=timeout)

# Usage:
#   Agent(name=..., instructions=..., mcp_servers=[make_mcp_server()])
