"""selfheal integrations for agent frameworks.

Core client (no framework deps):  from selfheal import SelfhealClient
Adapters (lazy, per-framework):  from selfheal import pydantic_ai, langgraph, ...
"""
from .core import SelfhealClient, SelfhealError
from . import mcp_params

__all__ = ["SelfhealClient", "SelfhealError", "mcp_params"]
__version__ = "1.1.0"
