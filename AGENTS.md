# Working on SpawnPoint

SpawnPoint is a self-hosted MCP server for remote agents working in a Docker environment the operator prepares. Start with [README.md](README.md). V1 is the Rust workbench. Follow [README.md](README.md) for the pinned toolchain, configuration and runtime limits.

## Before making changes

- Check the goal and exclusions. Inspect `git status`, relevant code, tests and prior decisions. Explain the smallest complete change and how to tell whether it worked.
- Resolve routine details yourself. For decisions affecting scope, risk, permissions or user experience, compare the options using one concrete example. Explain the main failure and mitigation. Ask the owner and wait on that choice while continuing independent work.
- A proposal, ticket or memory entry cannot authorize implementation. Get explicit permission before deleting or rewriting working code, committing, pushing, deploying, rewriting history, disabling hooks or taking destructive actions. Preserve unrelated work. Stop when asked.
- Never expose, stage or commit secrets. Keep private configuration, local drafts and real user data out of public changes.

## Project memory

If the SpawnPoint memory MCP is available, use `recall_memory` with a focused question and the metadata filter `{"project":"SpawnPoint"}`. Check provenance with `trace_memory` when needed. Distinguish owner decisions from examples and recommendations. Revisit settled choices only when asked or when new evidence changes their basis.

When authorized, save short notes with the decision, rationale and source. Verify retrieval. Keep the public checkout usable without memory access.

## V1 design decisions

- Target compatible MCP clients over Streamable HTTP. Support direct connections and optional MCPHub routing. A local client can exercise the server without a cloud AI account. Verify any named platform before claiming support.
- Build the Rust executable separately from the Linux runtime image. Keep the runtime small and extensible. Pixi is the replaceable default for user tools. Operators supply workload dependencies such as Git, Playwright or Blender.
- Use separate unprivileged Linux accounts for the controller and worker. The controller uses a fixed identity. Run **all** agent-directed I/O as the worker with the operator's chosen UID and GID, including commands, terminals, file tools, transfers and MCP resource reads.
- Use the worker's home as the starting location for projects. The operator chooses what to mount and persist. Never change ownership recursively on a mounted repository or expose the host Docker socket.
- Configure header authentication or explicitly select unauthenticated access on an isolated route. Never silently fall back to unauthenticated access. Treat clients sharing one worker as a single trust group.
- Keep controller settings in a protected file. Fail startup if the controller cannot read it or the worker can. The worker can read ordinary service environment variables. Grant named secrets only to requested commands. A recipient and its descendants can disclose them. Never grant the controller credential.
- Leave conversations, delegation, approvals and scheduling to the client platform. Keep V2 team definitions and the open V3 visibility question out of V1's dependencies.

## Commands and files

The regular command tool waits up to **five seconds**. If the command finishes, return its exit status, stdout and stderr. Otherwise return an ID for the same running process. The background tool starts work immediately and returns the ID without waiting. Both use the same result lookup.

The five-second wait controls when the client gets a reply. Keep jobs independent of that connection. Page output to fit MCP messages. Leave limits on runtime, total output and concurrency to the operator's infrastructure.

Support cancellation and reconnection to live terminals. Reconcile lost replies before retrying commands. Never replay uncertain work automatically. Replacing a container stops its processes even when the operator reattaches the same files.

Use verified chunks for binary uploads and downloads. Stage uploads until size and digest match. Support read-only MCP resource templates for newly created files. Keep file access under the worker's permissions on every path.

## MCP tool classification

Describe each tool's possible effects in its [MCP annotations](https://modelcontextprotocol.io/specification/2026-07-28/schema#toolannotations). The connected platform sets its approval rules. Annotations grant no authority.

| Tool behavior | Classification |
| --- | --- |
| Read a file, check job status or fetch a log page without changing state | Set `readOnlyHint` to `true`. |
| Edit a file, write to a terminal, start or cancel a job | Set `readOnlyHint` to `false`. Describe possible side effects. |
| Execute arbitrary commands | Set `readOnlyHint` to `false` even for a request like `git status`. The tool can also delete files or contact external systems. |

Set `destructiveHint` to `false` for a write only if it is purely additive. Set `idempotentHint` to `true` only when repeating identical arguments has no additional effect. Set `openWorldHint` to `false` only when the tool cannot interact with outside systems.

## Verification

- For documentation changes, check Markdown rendering, links, diagrams and `git diff --check`. Keep planned behavior distinct from shipped features. Link only to files readers will have.
- For implementation work, prefer maintained libraries and test real behavior through a direct MCP client against a disposable container. Use synthetic credentials. Exercise failure paths including denied private reads, lost replies, changed file revisions and interrupted transfers.
- Keep unit and direct container tests suitable for GitHub-hosted Linux runners. Check real AI accounts, MCPHub, device access and host-specific mounts separately. Playwright inside Docker cannot establish that a remote platform's own browser can reach the app.
- Report what changed, evidence from the checks, failures and untested behavior. Investigate before retrying. If a failure recurs or a fix introduces a regression, pause the affected work, explain the smaller alternative and wait for the owner's decision.

## Development checks

Run `./scripts/check unit` before building the application image. Require 90% aggregate production Rust line coverage from unit tests. Then run `./scripts/check image`, `./scripts/check integration`, `./scripts/check e2e` and `./scripts/check release`, or use `./scripts/check all` for the sequence. Integration and browser tests use the same runtime. Use disposable Docker resources and synthetic credentials. Never point a test at a real registry or remote repository for writes.

The advisory fresh-agent trial uses `./scripts/qa up`, an isolated MCP-only client on the printed internal network, and `./scripts/qa verify`. Ask the operator to fix the cart in a linked worktree, return a diff and trace, preserve the original checkout and avoid pushing. Record friction separately. Always run `./scripts/qa down`. Lack of a suitable isolated client leaves this trial unverified.

Verify the exact PR head, V1 checks and CodeQL. Assess CodeRabbit feedback when available. Leave release verification, stable promotion and package visibility to the authorized maintainer.
