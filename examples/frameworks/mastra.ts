// Mastra (TypeScript) + selfheal. npm i @mastra/core @mastra/mcp
// MCPClient connects the stdio selfheal server; its tools become agent tools.
import { Agent } from "@mastra/core/agent";
import { MCPClient } from "@mastra/mcp";

const mcp = new MCPClient({
  servers: {
    selfheal: { command: "selfheal", args: ["mcp"] },
  },
});

const toolsets = await mcp.getToolsets();

export const healer = new Agent({
  name: "healer",
  instructions:
    "Run tools via selfheal_run_tool. On healing_required: heal_prompt -> heal_propose -> heal_verify. Never edit tool code directly.",
  model: "anthropic/claude-sonnet-4-5",
  tools: toolsets,
});

// Usage: await healer.generate("Run add_tool a=1 b=2 (agent t); heal if needed.");
