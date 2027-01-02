<h1 align="center">SpawnPoint</h1>

<p align="center">
  <strong>Give remote AI agents a Docker workspace you control.</strong>
</p>

<p align="center">
  <a href="#v1-workbench"><img alt="V1 workbench" src="https://img.shields.io/badge/V1-Workbench-8C4B13?style=flat-square&amp;logo=github&amp;logoColor=white"></a>
  <a href="https://modelcontextprotocol.io/"><img alt="MCP over Streamable HTTP" src="https://img.shields.io/badge/MCP-Streamable_HTTP-0F766E?style=flat-square&amp;logo=modelcontextprotocol&amp;logoColor=white"></a>
  <a href="https://www.docker.com/"><img alt="Docker on Linux" src="https://img.shields.io/badge/Docker-Linux-1D63ED?style=flat-square&amp;logo=docker&amp;logoColor=white"></a>
  <a href="https://rust-lang.org/"><img alt="Rust" src="https://img.shields.io/badge/Rust-000000?style=flat-square&amp;logo=rust&amp;logoColor=white"></a>
  <a href="LICENSE"><img alt="Apache License 2.0" src="https://img.shields.io/github/license/markhuangai/SpawnPoint?style=flat-square&amp;logo=apache&amp;logoColor=white&amp;label=License&amp;color=237354"></a>
  <br>
  <a href="#star-history"><img alt="GitHub stars" src="https://img.shields.io/github/stars/markhuangai/SpawnPoint?style=flat-square&amp;logo=github&amp;logoColor=white&amp;label=Stars&amp;color=B7791F"></a>
  <a href="https://github.com/markhuangai/SpawnPoint/forks"><img alt="GitHub forks" src="https://img.shields.io/github/forks/markhuangai/SpawnPoint?style=flat-square&amp;logo=github&amp;logoColor=white&amp;label=Forks&amp;color=52637A"></a>
  <a href="https://github.com/markhuangai/SpawnPoint/issues"><img alt="Open issues" src="https://img.shields.io/github/issues/markhuangai/SpawnPoint?style=flat-square&amp;logo=github&amp;logoColor=white&amp;label=Issues&amp;color=52637A"></a>
  <a href="https://github.com/markhuangai/SpawnPoint/commits/main/"><img alt="Last commit" src="https://img.shields.io/github/last-commit/markhuangai/SpawnPoint?style=flat-square&amp;logo=git&amp;logoColor=white&amp;label=Last%20commit&amp;color=475569"></a>
</p>

SpawnPoint is a self-hosted [Model Context Protocol (MCP)](https://modelcontextprotocol.io/) server that lets a cloud agent work in a Linux container on your machine. You choose the tools, files and services it can access.

> [!NOTE]
> **V1 is under development.** Build locally on Linux amd64. Public registry availability is pending release approval.

## V1 workbench

> Review this pull request. The cart count stays at zero after I add an item. Reproduce it in a separate worktree, fix it and run Playwright. Show me the diff before you push.

Suppose the bug only appears against your private test database. With Git and Playwright installed, the agent could start the app and test **Add to cart** inside Docker. You could review the diff and a Playwright trace of the count changing from 0 to 1 without publishing the test site. With your approval and repository access, the agent could commit and push the fix.

| Capability | Behavior |
| --- | --- |
| Workspace | Clone into the agent's home. Optionally mount a host folder to edit files locally and keep them across container replacements. |
| Terminal | Run a shell, install tools with Pixi and reconnect to a live session. |
| Commands | Wait up to five seconds for the result. If the command is still running, return its job ID and let it continue. |
| Jobs | Start a long job and get its ID immediately. Use any job ID to check results, follow logs or cancel work. |
| Files | Read new files as MCP resources. Upload and download larger files in verified chunks. |

Extend the image with FFmpeg or Blender and the same job controls could track a video transcode or a render.

## How it connects

```mermaid
flowchart TB
    A["Direct MCP client"] --> C["Rust controller"]
    H["Client via MCPHub"] --> C
    C --> W["Agent worker"]
    W --> F["Files and volumes"]
    W --> T["Shell and jobs"]
```

V1 supports direct MCP connections over Streamable HTTP. For remote access, an optional gateway such as [MCPHub](https://github.com/samanhappy/mcphub) can authenticate clients and reach the container over a private network.

A failed command returns its exit status and the service stays available. Losing the shared worker stops the service with a nonzero exit. Operators control Docker restart policies. Restarting never replays a command.

The controller keeps its credentials private. The worker runs under the Linux user and group you choose. **A writable mount lets commands change files on your host.** Share only the folders and credentials the work requires.

SpawnPoint marks status checks as read-only and commands as capable of making changes. Each AI platform decides which actions to allow or ask you to confirm.

## Local quickstart

For a reusable configuration, copy [config.example.json](config.example.json) to `config.json` and set `auth.value` to a token generated with `openssl rand -hex 32`. The server rejects the blank value. Git ignores the private copy. On Linux, set its mode to `0600`, export `SPAWNPOINT_CONFIG="$PWD/config.json"` and set `SPAWNPOINT_TOKEN` to the same token. Start at `docker compose build` below.

Use Docker with Compose 2.23.1 or later. On Docker Desktop use the volume instructions below instead. Run from the checkout on Linux. This example uses header authentication and a temporary config outside the build context. Keep the token private.

```bash
docker compose version
export SPAWNPOINT_CONFIG="$(mktemp)"
export SPAWNPOINT_TOKEN="$(openssl rand -hex 32)"
printf '{"auth":{"mode":"header","name":"X-SpawnPoint","value":"%s"}}\n' "$SPAWNPOINT_TOKEN" > "$SPAWNPOINT_CONFIG"
docker compose build
docker run --rm --entrypoint /bin/chown -v "$SPAWNPOINT_CONFIG:/config" spawnpoint:local 60000:60000 /config
docker compose up -d --wait
curl --fail --silent --show-error http://127.0.0.1:8080/mcp \
  -H "X-SpawnPoint: $SPAWNPOINT_TOKEN" -H 'Content-Type: application/json' \
  -H 'Accept: application/json, text/event-stream' -H 'MCP-Protocol-Version: 2025-11-25' \
  -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"quickstart","version":"1"}}}'
```

Look for the protocol version and tools capability in the JSON response. Configure your client with the same URL and header. Use `docker compose logs spawnpoint` for failures. Stop with `docker compose down`. Keep the protected config for subsequent starts. Compose keeps the named volumes by default.

### Docker Desktop config volume

Some Desktop bind mounts expose private files with broader permissions. Keep the startup checks enabled. With Compose 2.24.4+ use a dedicated Docker volume. Run the following instead of the Linux setup, then use the same curl request above.

```bash
export COMPOSE_FILE=compose.yaml:compose.desktop.yaml
export SPAWNPOINT_CONFIG="$(docker volume create)"
export SPAWNPOINT_TOKEN="$(openssl rand -hex 32)"
docker compose build
printf '{"auth":{"mode":"header","name":"X-SpawnPoint","value":"%s"}}\n' "$SPAWNPOINT_TOKEN" | docker run --rm -i --entrypoint /bin/sh -v "$SPAWNPOINT_CONFIG:/settings" spawnpoint:local -ec 'umask 077; cat > /settings/config.json; chown 60000:60000 /settings/config.json'
docker compose up -d --wait
```

Save the volume name for later starts. For token rotation stop the service, generate a new token, repeat the config write and start again. On Linux create a fresh protected file and recreate the container. Keep the Desktop volume separate from agent home and job history. After `docker compose down`, remove the external volume with `docker volume rm "$SPAWNPOINT_CONFIG"` only when you intend to discard that configuration.

## Operating the workbench

**Upgrading from v1.0.0-rc.0** — Remove the top-level `hosts` field from your private configuration when switching to the new image. Older images require it. The new image rejects unknown settings. If you relied on hostname filtering, configure it at your reverse proxy before upgrading.

- **Access**. Use direct Streamable HTTP at `/mcp`. The 2026-07-28 protocol uses per-request metadata and matching MCP headers. Discovery is optional. Clients on 2025-11-25 can initialize first. SpawnPoint accepts any valid HTTP `Host` without registration and rejects requests carrying an `Origin` header. Compose publishes on loopback by default. Protect cross-machine traffic with TLS or an encrypted private network. Keep the service off the public internet.
- **Settings**. Mount JSON at `/etc/spawnpoint/config.json` read-only, owned by 60000 with mode 0600. Header names are Authorization or X-prefixed. Only explicitly isolated routes should use `"auth":{"mode":"none"}`. Startup refuses missing settings, worker-readable credentials and colliding IDs. Mount only the settings file or a dedicated read-only settings volume. Never mount the Docker socket.
- **Accounts**. Startup needs root to prepare the account and mount roots. The controller drops to 60000 and the worker to `SPAWNPOINT_UID` and `SPAWNPOINT_GID` (both default to 1000). Use free nonzero IDs. The service changes ownership of the mount roots only. Use a dedicated home. A bind mount at `/home/agent` exposes host edits immediately. Persist `/var/lib/spawnpoint` separately and exclusively for SQLite history and logs. Back it up as sensitive data.
- **Trust**. All clients and programs in a worker share one trust boundary. They can modify mounted files, use network access and disclose anything they can read. Ordinary container environment variables are shared. To inject a named variable, add a protected top-level `grants` map such as `{"SAMPLE":"example"}` and pass `"grants":["SAMPLE"]` to a command. Only the command and its descendants receive it automatically. Other same-user processes may observe secrets. Never put controller credentials in grants or environment variables. Use separate containers for separate trust groups.
- **Limits**. Configure CPU, memory, disk and network limits externally. Jobs have no service timeout or total output quota. Monitor log growth and terminal memory. Treat unfamiliar repositories as untrusted and use disposable mounts. No SSH, public preview, scheduling or AI inference is included.

### MCP examples

Call `environment` to discover the workspace ID, home, chunk size and grant names. Use `tools/list` for schemas. Relative paths start at the agent home. A client can use these arguments for `run`:

```json
{"reference":"cart-test-1","argv":["sh","-c","pwd && ls"]}
```

Supply either `argv` or `shell` and optionally `cwd`. Within five seconds a finished command returns exit status and output. Otherwise check the returned ID with `job_status`, `job_log` and `job_list`. `background` skips the wait for completion. For lost replies, repeat the same tool and arguments including the reference. A changed request conflicts. A new reference may repeat side effects. References last only as long as the workspace store. Replacement interrupts processes and never replays a job. Check external state before retrying uncertain work.

Page stdout and stderr independently with byte `offset`, starting at zero. Use `next` and base64 `data` for lossless reads. A command can finish while a descendant still holds an output pipe. The exit status is available immediately and logs are marked incomplete until the pipe drains. A capture failure can leave incomplete logs even if the command succeeded. If the database also fails, the live controller retains the exit status and retries saving it on lookup. Replacing it first can lose that result. `job_cancel` targets the active process group. Tracking ends when the command exits and both output pipes close. A background child with redirected output can keep running after that point, even in the same group. Detached processes can also survive cancellation.

For a cancellable website, call `background` with `{"reference":"site-1","argv":["npm","start"]}` and keep the returned ID. Run the server in the foreground of that command. With `npm start >server.log 2>&1 &` the shell can exit immediately and close both pipes. A later `job_cancel` then reports `job not active` and the server needs separate cleanup.

Use `terminal_open` for a live shell. Supply the terminal ID to `terminal_write` (include a newline or Ctrl-C), `terminal_read`, `terminal_resize`, `terminal_reattach` and `terminal_close`. Start the byte cursor at zero. Never replay uncertain input automatically. For exact output, decode each base64 `data` page and concatenate the bytes before decoding UTF-8. Terminal writes accept either `text` or base64 `data` and report decoded bytes accepted. Resume with only the remaining bytes in `data`, even when the split is inside a character. Terminal handles expire on shell exit, closure or replacement.

Use `list`, `read` and `search` for directories and small text files. For `list` and `search`, pass each non-null `next` as `cursor`. Restart pagination if the directory or file changes. `edit` replaces one exact section including whitespace. Reread if the match count differs from one. `write` replaces the entire file, including with empty text. Edits, writes and uploads follow symbolic links and preserve the link itself. A write or upload can create a missing target in an existing directory. An edit requires an existing target. If a link points elsewhere at upload finish, start a new upload after checking the path. Coordinate competing writers externally.

A resource template such as `spawnpoint://<workspace>/{+path}` serves new files directly. For files above 256 KiB use `download_start` then `download_chunk`, and verify the size and SHA-256. For writes use `upload_start` with the size and SHA-256, send base64 `upload_chunk` calls with decoded byte offsets, and call `upload_finish`. By default, `replace_existing` is false. An upload refuses to overwrite a file, including one created while chunks were in flight. To allow atomic replacement after verification, set `"replace_existing":true` in `upload_start`. This can overwrite intervening changes. Replacing a regular file keeps its ordinary permission bits and strips setuid, setgid and sticky bits. Newly uploaded files use `0600`. Retry identical chunks or finish with the same live handle. Use `transfer_abort` to discard staging or release a handle. Transfer handles are temporary.

### Extend the runtime

```dockerfile
FROM spawnpoint:local
RUN apt-get update && apt-get install -y --no-install-recommends git ffmpeg
```

Keep the startup entrypoint. For worker-level tools try `pixi global install -c conda-forge jq`, then `jq --version` in another command. Workload dependencies and access to their package sources are operator choices.

## Development and delivery

Install Rust via rustup, Docker, Python 3.12+, Git, actionlint 1.7.7 and crane 0.22.1. The toolchain file pins Rust 1.101.0. Install coverage with `cargo install --locked cargo-llvm-cov --version 0.9.4`. Run `./scripts/check all` from the checkout. The individual stages are `unit`, `image`, `integration`, `e2e` and `release`. Source unit tests must cover at least 90% of production lines. Image checks need package network access. Integration and browser tests consume the built image. The release test uses a local registry and temporary Git history.

Every PR and main push runs the suite. Trusted PRs use `ghcr.io/markhuangai/spawnpoint-e2e:test-<PR>` by digest. Read-only PRs run locally on one runner. After a product change passes on main, the release workflow checks CodeQL and copies the tested main digest to `ghcr.io/markhuangai/spawnpoint` starting at `v1.0.0-rc.0`. Verify the first live candidate, repository linkage, package permissions, source and matching digests before dispatching **Promote Workbench** from main. Only stable promotion updates `latest`. Retry partial releases with matching evidence. Stop on conflicts. Roll back deployments by pinning the previous known-good digest.

Public package visibility requires separate explicit approval. After publication, verify an anonymous pull and downstream builds using `FROM ghcr.io/markhuangai/spawnpoint:v1.0.0` and its digest-pinned equivalent.

## Help shape V1

What can you run on your machine that your remote agent can't run today? [Open an issue](https://github.com/markhuangai/SpawnPoint/issues) with the task, the tools it needs and the result you'd want back. Leave out credentials and private data.

## Star history

<details>
<summary>View the live GitHub star chart</summary>

<a href="https://www.star-history.com/?repos=markhuangai%2FSpawnPoint&amp;type=date&amp;legend=top-left">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://api.star-history.com/chart?repos=markhuangai/SpawnPoint&amp;type=date&amp;theme=dark&amp;legend=top-left">
    <img alt="SpawnPoint GitHub stars over time" src="https://api.star-history.com/chart?repos=markhuangai/SpawnPoint&amp;type=date&amp;legend=top-left" width="560">
  </picture>
</a>

</details>

[Star History](https://www.star-history.com/?repos=markhuangai%2FSpawnPoint&type=date&legend=top-left) · [Tags](https://github.com/markhuangai/SpawnPoint/tags) · [Apache 2.0](LICENSE)
