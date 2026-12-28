"""Pydantic AI adapter: native MCPServerStdio toolset."""
from typing import Optional

from .mcp_params import _missing, stdio_params


def make_toolset(binary: str = "selfheal", db: Optional[str] = None):
    try:
        from pydantic_ai.mcp import MCPServerStdio
    except ImportError as e:
        raise _missing("Pydantic AI", "pydantic-ai") from e
    p = stdio_params(binary, db)
    return MCPServerStdio(p["command"], args=p["args"], env=p.get("env"))


# Usage:
#   Agent("anthropic:claude-sonnet-4-5", toolsets=[make_toolset("selfheal", db)], ...)
