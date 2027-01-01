<h1 align="center">SpawnPoint</h1>

<p align="center">
  <strong>Give remote AI agents a Docker workspace you control.</strong>
</p>

<p align="center">
  <a href="#v1-workbench"><img alt="V1 in design" src="https://img.shields.io/badge/V1-In_design-8C4B13?style=flat-square&amp;logo=github&amp;logoColor=white"></a>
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

We're building SpawnPoint, a self-hosted [Model Context Protocol (MCP)](https://modelcontextprotocol.io/) server that lets a cloud agent work in a Linux container on your machine. You choose the tools, files and services it can access.

> [!NOTE]
> **V1 is in design.** There is no server or Docker image to install yet.

## V1 workbench

> Review this pull request. The cart count stays at zero after I add an item. Reproduce it in a separate worktree, fix it and run Playwright. Show me the diff before you push.

Suppose the bug only appears against your private test database. With Git and Playwright installed, the agent could start the app and test **Add to cart** inside Docker. You could review the diff and a Playwright trace of the count changing from 0 to 1 without publishing the test site. With your approval and repository access, the agent could commit and push the fix.

| Capability | Planned behavior |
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

V1 will support direct MCP connections over Streamable HTTP. For remote access, an optional gateway such as [MCPHub](https://github.com/samanhappy/mcphub) can authenticate clients and reach the container over a private network.

The controller keeps its credentials private. The worker runs under the Linux user and group you choose. **A writable mount lets commands change files on your host.** Share only the folders and credentials the work requires.

SpawnPoint will mark status checks as read-only and commands as capable of making changes. Each AI platform decides which actions to allow or ask you to confirm.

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
