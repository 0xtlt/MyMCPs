# `mymcp` CLI

`mymcp` is a standalone, cross-platform command-line client for MyMCPs gateways. Use it to sign in to your MyMCPs instance from any terminal and let humans or AI agents list, search, inspect, and invoke MCP tools even in environments where native MCP connections are unavailable.

## Install

### macOS and Linux

```sh
curl -fsSL https://raw.githubusercontent.com/0xtlt/MyMCPs/main/scripts/install.sh | sh
```

The installer downloads the prebuilt binary for your OS and architecture (`aarch64-apple-darwin`, `x86_64-apple-darwin`, `x86_64-unknown-linux-gnu`, or `aarch64-unknown-linux-gnu`), verifies its SHA-256 checksum, and installs `mymcp` to `~/.local/bin` (override with `MYMCP_INSTALL_DIR` or pin a release with `MYMCP_VERSION`).

### Windows (PowerShell)

```powershell
irm https://raw.githubusercontent.com/0xtlt/MyMCPs/main/scripts/install.ps1 | iex
```

### From source

```sh
cargo install --git https://github.com/0xtlt/MyMCPs mymcp
```

Prebuilt archives and SHA-256 checksums are also attached to every stable and nightly release on [GitHub Releases](https://github.com/0xtlt/MyMCPs/releases).

## Sign in

### OAuth (recommended)

```sh
mymcp auth login https://mcp.example.com
```

This discovers your instance's OAuth 2.1 metadata, opens your browser to approve the connection (with PKCE and a local loopback callback), and saves the token privately in `~/.config/mymcp/credentials.json` (`%APPDATA%\mymcp\credentials.json` on Windows, override with `MYMCP_CONFIG_DIR`). Expired access tokens are refreshed automatically using the stored refresh token.

Useful flags:

- `--name <profile>`: save under a custom profile name (defaults to the server hostname).
- `--manage`: also request the `mcps:manage` scope to manage MCPs from the CLI.
- `--no-browser`: print the authorization URL instead of opening a browser (useful over SSH).
- `--port <port>`: bind the loopback callback listener to a fixed port instead of an ephemeral one.

### Manual access token

For local HTTP instances (where OAuth is disabled) or CI/headless environments, create a manual access token in the MyMCPs dashboard and pass it via stdin:

```sh
printf '%s' "$MYMCP_TOKEN" | mymcp auth login http://localhost:3333 --token-stdin
```

You can also run any command without saving credentials by setting `MYMCP_URL` and `MYMCP_TOKEN` (or `--url` and `--token`).

### Multiple profiles

```sh
mymcp auth list
mymcp auth status
mymcp auth switch work
mymcp auth logout work
```

## Using `mymcp` (humans and AI agents)

Every command accepts `--json` for structured machine-readable output.

```sh
# 1. Check connectivity and list available MCP servers
mymcp ping
mymcp mcps --json

# 2. Discover tools (list all, filter by MCP, or search lazily)
mymcp tools
mymcp tools strava --json
mymcp search strava "activities" --limit 5 --json

# 3. Inspect a tool's exact JSON input schema
mymcp inspect strava get_activities --json
mymcp inspect strava__get_activities

# 4. Invoke a tool
mymcp call strava get_activities --arg limit=5
mymcp call strava__get_activities --input '{"limit": 5}' --json
echo '{"limit": 5}' | mymcp call strava get_activities --stdin --json
```

Notes for AI agents:

- `--arg key=value` parses valid JSON literals (`true`, `false`, `null`, numbers, arrays, objects) and falls back to strings; use `--raw-arg key=value` to force a literal string.
- When an upstream tool returns `isError: true` (including when MyMCPs holds a call for human approval), `mymcp call` prints the tool's message (or JSON with `--json`) and exits with a non-zero status code.
- Namespaced calls (`mymcp call <mcp> <tool>` or `mymcp call <mcp>__<tool>`) use MyMCPs's lazy mode (`X-MyMCPs-Tool-Mode: lazy`) so the server does not have to enumerate unrelated MCPs.

### MCP servers that keep a session

Some HTTP MCP servers remember what was done earlier in the same MCP session, and refuse a tool until another one was called. MyMCPs keeps that session between calls, so it also works when each call is a command of its own:

```sh
mymcp call notes read_guide
mymcp call notes list_notes   # same upstream session
```

- The session belongs to one access token (or OAuth connection) and one MCP. Clients that share an access token share it too: give each agent its own token to keep them apart.
- It is kept in the memory of the server only. It ends after 30 minutes without a call, after 8 hours, when MyMCPs restarts, and when the URL, the tailnet or the credentials of the MCP change, a renewed OAuth access token included.
- A new session starts from nothing: whatever was selected in the last one, such as a project or a workspace, is no longer selected, and nothing says so when the session ended between two calls. When a tool takes the project as an argument, pass it in every call rather than rely on what the session selected.
- Before each call MyMCPs asks the server whether it still knows the session (`ping`), and opens another one if the server answers that it does not. A server that is busy or waking up has 30 seconds to answer, on top of the [tool call timeout](../README.md#tool-call-timeouts) of the MCP. If it is too busy to say (no answer by then, HTTP 429 or 5xx), the call is not sent, the session is kept, and `mymcp call` fails with a message that says so: run the command again in a moment. This is what happens with a server that handles one request at a time, when another call of the same token keeps it busy for longer than that.
- MyMCPs never sends a tool call twice. A call that fails (a timeout, HTTP 429 or 5xx, an error of the tool) keeps the session, and may have had an effect: check before you run it again. If the server ends the session under a call, the call fails with a message that says so: repeat what the session needs, then call again.
- A session gives no access: the token, the MCPs it may use and [tool approvals](tool-approvals.md#calls-that-depend-on-earlier-ones) are checked at every call.

## Updates and `mymcp upgrade`

In interactive terminals, `mymcp` checks GitHub Releases at most once every 24 hours (cached in `<config_dir>/update-check.json`) and prints a short notice on `stderr` when a newer version is available. To keep CI pipelines, scripts, and AI agents predictable, startup checks are **automatically disabled** whenever:

- a CI environment variable is set (`CI`, `GITHUB_ACTIONS`, `GITLAB_CI`, `BUILDKITE`, `JENKINS_URL`, `CIRCLECI`, `TF_BUILD`),
- `--json` is passed,
- `stdout` or `stderr` is not a TTY (piped or redirected), or `TERM=dumb`,
- `MYMCP_NO_UPDATE_CHECK=1` is set.

Startup checks never block `stdin`, never write to `stdout`, and silently ignore network errors.

To upgrade `mymcp` in place (with SHA-256 checksum verification):

```sh
mymcp upgrade              # upgrade to the latest stable release
mymcp upgrade --check      # check for updates without modifying the binary
mymcp upgrade --version v0.6.0
mymcp upgrade --force      # reinstall the target version
```
