"""MCP connection parameters for selfheal, framework-shaped but dep-free.

Each framework has a slightly different way to describe an MCP server;
these helpers return the plain dicts/objects those frameworks accept, or
raise a clear install hint when the framework isn't installed.
"""
from __future__ import annotations

from typing import Optional


def _missing(framework: str, pkg: str) -> ImportError:
    return ImportError(
        f"selfheal adapter for {framework} needs the framework installed: "
        f"pip install {pkg}  (core client in selfheal.core works without it)")


def stdio_params(binary: str = "selfheal", db: Optional[str] = None) -> dict:
    """Generic stdio server params {command, args, env?}."""
    params = {"command": binary, "args": ["mcp"]}
    if db:
        params["env"] = {"SELFHEAL_DB": db}
    return params


def http_params(url: str = "http://127.0.0.1:7337/mcp", token: Optional[str] = None) -> dict:
    """Generic streamable-HTTP params for remote/cloud harnesses."""
    params = {"url": url}
    if token:
        params["headers"] = {"Authorization": f"Bearer {token}"}
    return params
