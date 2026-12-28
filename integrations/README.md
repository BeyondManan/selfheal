# selfheal × agent frameworks

For the 12 agent frameworks (not coding harnesses — those use `harness install`).
Two transports, one core: native MCP (`selfheal mcp` stdio, or `--http`) where the
framework supports it, else the stdlib-only core client over `selfheal --json`.

| Framework | Module | Native | Fallback |
|---|---|---|---|
| Pydantic AI | `selfheal.pydantic_ai` | `MCPServerStdio` | core |
| OpenAI Agents | `selfheal.openai_agents` | `MCPServerStdio` | core |
| LangChain/LangGraph | `selfheal.langchain_tools` | `MultiServerMCPClient` | `StructuredTool`s |
| Deep Agents | `langchain_tools.deep_agents_skill_dir()` | skill dir + MCP | cli tools |
| CrewAI | `selfheal.crewai` | `BaseTool` (CLI-backed) | — |
| AutoGen | `selfheal.autogen` | `mcp_server_tools` | callables |
| Google ADK | `selfheal.google_adk` | `MCPToolset` | `FunctionTool`s |
| Semantic Kernel | `selfheal.semantic_kernel` | kernel plugin (CLI-backed) | — |
| Agno | `selfheal.agno` | `@tool` / `MCPTools` | — |
| LlamaIndex | `selfheal.llamaindex` | `FunctionTool` / MCP spec | — |
| Mastra (TS) | `integrations/typescript/selfheal.ts` | `@mastra/mcp` client | CLI tools |

Adapters import lazily: without the framework installed, calling a factory raises
a hint naming the exact pip extra (`pyproject.toml` declares them). The core client
needs no framework at all.

Orchestration (shared, framework-independent): planner posts to `board`, enqueues
kind-tagged `handoff`s, workers claim atomically (`--kind heal|task|plan`), heal
loop = prompt/auto-fix → propose → verify. See `examples/frameworks/` for
per-framework snippets; `tests/frameworks_e2e.py` exercises the core transport.
