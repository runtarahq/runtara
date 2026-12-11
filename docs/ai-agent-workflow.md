# The AI agent as a workflow

An AI agent in Runtara is an ordinary workflow:
[`docs/examples/ai-agent.rt`](examples/ai-agent.rt). Copy it into a workflow
of your own, publish it as a workflow agent, and call it like any agent. A
test compiles and runs that very file
(`crates/runtara-workflows/tests/lisp_component/ai_agent_template.rs`), so
what is shown here is what runs.

It asks a model in turns. Between turns, it calls the tools the model asked
for and gives it their answers. It ends when the model answers, or when its
turns run out.

## Its tools

- **MCP toolsets.** Each one is offered to the model as two tools,
  `<toolset>_search` and `<toolset>_invoke`, and the tools themselves are
  found at run time. What a toolset may call is its connection's
  `tool_scope`, checked on every search and every invocation.
- **Workflows of your tenant**, the ones the `scope` input admits. The agent
  asks for them with `control/list-workflows` and offers each to the model
  with its description and input schema. When the model asks for one, it is
  started as a child run (`control/start`). The agent parks until every tool
  it started has finished, holding no runner and no concurrency slot. A
  workflow the scope did not admit is never started, even if the model names
  it.

### Scope

```clojure
{:allow {:spaces ["<space id>"] :tags ["<space id>"] :ids ["<workflow id>"]}
 :deny  {:spaces [] :tags [] :ids []}}
```

- `spaces` admit a workflow placed in a space or below it, or tagged with
  one; `tags` admit only a tag; `ids` admit exactly those workflows.
- `deny` wins, and an empty `allow` admits nothing.
- A convention that works well is a tag dimension with an `ai-tool` value:
  tagging a workflow then puts it in front of the agents whose scope names
  that tag.

The scope chooses what a model is offered. It is not a security boundary: a
run holds its tenant's authority, so a workflow the agent starts can start
other workflows (`docs/run-permissions.md`).

## Its inputs

| Input | |
| --- | --- |
| `system`, `user` | The prompts. |
| `llm`, `model` | An AI connection (OpenAI, Mistral, any OpenAI-compatible API, Anthropic, Bedrock or Gemini) and a model id of that provider. Changing these two changes the provider; nothing else does. |
| `scope` | Which workflows are tools. Without it, no workflow is. |
| `mcp` | `[{:toolset "crm" :connection <an MCP connection>}]` |
| `memory` | `{:connection <a postgres connection> :conversationId "…" :maxMessages 50}`: the conversation, kept between runs. |
| `outputSchema` | A JSON schema the answer must follow. |
| `maxIterations` | Turns at most (default 10). |
| `toolActiveTimeoutMs` | A tool's limit on its active time (default 1 hour). Time it spends parked, waiting for a person, a signal or its own children, does not count. |
| `toolDeadlineMs` | Optional: answer by then, whatever the tools are doing. Tools still running are cancelled, and the model is told they did not finish. |
| `turnTimeoutMs` | One turn's limit (default 5 minutes). |

It answers `{response, iterations, toolCalls, memorySaved}`.

## Time

- A tool's run gets `executionTimeoutMs`, the agent's `toolActiveTimeoutMs`,
  when it starts. The engine enforces the lower of that and the tool
  workflow's own `:execution-timeout-ms`. A tool that runs out of time fails,
  and the model is told so; the agent does not fail.
- The agent's own `:max-lifetime` (`30d` in the template) bounds it, parked
  time included. A run that waits days for an approval needs a long
  lifetime; parked time never counts against its `:execution-timeout-ms`.

## Memory

The conversation is kept in a table of your own database (a `postgres`
connection):

```sql
CREATE TABLE ai_agent_memory (
    conversation_id TEXT PRIMARY KEY,
    messages        JSONB NOT NULL,
    version         BIGINT NOT NULL
);
```

The agent loads the conversation at the start and saves the last
`maxMessages` messages at the end, but only over the version it loaded. A
run that parked for hours may find that another run of the same
conversation saved in the meantime. It then reloads and adds its own
messages to that run's, once, rather than overwriting them.

## Publishing and calling it

1. Create a workflow with the template's source, and give it a slug.
2. Publish it as a workflow agent (`POST /api/runtime/workflows/{id}/publish-agent`,
   or the MCP tool `publish_workflow_agent`).
3. Call it from another workflow like any agent:

   ```clojure
   (ns workflow.support
     (:require [ai-agent :as ai]))

   (defn run [data]
     (ai/run {:system "You help with orders."
              :user (:question data)
              :llm "openai_api_key:prod"
              :model "gpt-4.1"
              :scope {:allow {:tags ["ai-tool"]}}}
             {:timeout-ms 86400000}))
   ```

A call of a published workflow agent runs it as a child run of the caller.
The caller's run view shows one step; the agent's own run shows each turn,
and each tool's run below it.

## Recipes

- **An approval as a tool.** Write a workflow that waits for a person
  (`wf/wait-for-signal`, with `:on-wait` to notify a channel), and tag it
  `ai-tool`. When the model asks for it, the agent parks until the person
  answers, which may take days.
- **Read-only tools.** Give the agent a scope that names only workflows that
  read, by `ids` or by a tag such as `ai-read-only`.
- **Another provider.** Change `llm` and `model`. A feature the provider
  cannot do fails with `AI_TOOLS_UNSUPPORTED_FEATURE`; nothing is emulated.
- **A planner and a critic.** The loop is yours: add a turn before the first
  that asks for a plan, or one after the last that checks the answer against
  `outputSchema`, as further `ai/chat-turn` calls.
