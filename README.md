# Gauge

Gauge shows remaining Codex, Claude and Cursor quotas in the macOS menu bar.
Click Gauge to see when each limit resets and how many tokens Codex and
Claude Code have used on this Mac. Optional hooks show requests that need
your attention while you work in another app.

## Install

Install the Homebrew release and open the app.

```sh
brew install manuu-r/tap/gauge
open "$(brew --prefix gauge)/Gauge.app"
```

The Homebrew release can lag behind this README. To run the current checkout,
install Rust and build the app from the repository root. Quit any running
copy of Gauge first.

```sh
./packaging/build-app.sh
open dist/Gauge.app
```

Sign in to the agents you use. Open **Settings** from the gear icon to
switch off unused providers, change the quota refresh interval or turn on
**Open at login**. Settings take effect immediately. The default quota
refresh interval is two minutes.

## Read your usage

Each quota row shows the percentage **remaining**, the local reset time and
a countdown. **Not reported** means the provider omitted the reset time.
Gauge checks for fresh quota just after the next reset, even if you use a
longer refresh interval. The menu bar summarizes the regular Codex quota,
Claude’s short window and Cursor’s included plan usage. Open Gauge for
longer windows and separate model limits such as Codex Spark. **Refresh now**
checks quotas, token history and pending requests. Hover over a token total
to see its exact count.

| Provider | Where Gauge reads quota | Local token history |
| --- | --- | --- |
| Codex | `account/rateLimits/read` through `codex app-server --stdio` | `~/.codex/sessions` and `~/.codex/archived_sessions` |
| Claude | Claude Code’s existing sign-in and Anthropic’s `/api/oauth/usage` | `~/.claude/projects`, including subagent logs |
| Cursor | Cursor’s existing sign-in and `GetCurrentPeriodUsage` | Quota only |

Gauge looks for the Codex CLI on `PATH` and in the usual Homebrew locations.
If Claude’s sign-in has expired, start `claude` to refresh it. Run
`gauge --json` to see provider errors alongside successful results.

### Token history

Under **Tokens**, **Today** starts at midnight, **Week** starts on Monday,
and **Month** starts on the first day of the month. All three use your Mac’s
local time. Provider quota windows can reset on a different schedule.

Select **History ›** to open Activity. Choose a period, including **All Time**,
to see input, output, response counts and usage by model. The chart shows
the last 14 days. Gauge scans local logs in the background, then checks for
changes every 15 seconds.

Totals count new input plus output. Reading cached context adds no new
input. Reasoning tokens are included in output and counted once. Deleted
logs and sessions without a local transcript are missing from these totals.
Older logs without stable response IDs can yield approximate counts.

## Optional agent reviews

Quota and token tracking work without hooks. To see permission requests and
supported questions from Codex and Claude Code, open **Settings** and choose
**Manage agent hooks…** under **Alerts and approvals**. One setup configures
both agents.

- **Alerts only** shows the requests in Gauge. Answer in the agent. Choosing
  this mode again turns off tray approvals.
- **Tray approvals** adds **Review…** to eligible live permission requests.
  Check the session, working directory, tool and full input. **Approve once**
  applies only to this invocation. **Use agent** is the default when you
  press Return.

### Finish setup

1. Start a new `codex` session in Terminal. At the Codex prompt, enter
   `/hooks`.
2. Review the path to your Gauge executable and the `--hook codex` arguments.
   Only the `PermissionRequest` handler in tray approval mode should also have
   `--tray-approval`. Trust only the Gauge entries you recognize. Codex skips
   untrusted hooks. Check `/hooks` again after changes.
3. Restart Claude Code sessions to load the hooks. Keep Gauge running on the
   same Mac as the agents.

Gauge checks notices every half second. When a request appears, click the
menu-bar badge and select **Open ›** to see all pending requests. **Dismiss**
hides a notice locally without answering it. Requests clear on matching
completion events, new prompts or session endings. A notice can remain
until a tool finishes. Abandoned notices expire after an hour.

A live permission hook can wait up to 25 seconds. The review window closes
when the hook stops waiting. If time runs out, Gauge is closed, or the request
needs a text answer, respond in the original agent. Large or ambiguous
requests also stay with the agent. Ordinary questions written in chat do
not trigger a hook.

### Manage hooks

Setup saves timestamped backups beside existing `~/.codex/hooks.json` and
`~/.claude/settings.json` files and preserves other handlers. Gauge honors
`CODEX_HOME` and `CLAUDE_CONFIG_DIR` for hooks and transcripts when set in its
launch environment. Rerun setup after moving the app or switching between
source and Homebrew builds. Use the same build for the menu bar and hooks.

Switching a provider off hides its requests and stops Gauge from checking
its quota or reading its transcripts. The installed hooks remain in place.
To uninstall them, remove only the Gauge commands with `--hook codex` or
`--hook claude` from the two agent files, including any with `--tray-approval`.

For troubleshooting, see the [Codex hook trust guide](https://learn.chatgpt.com/docs/hooks#review-and-trust-hooks),
[Claude Code hooks](https://code.claude.com/docs/en/hooks) and
[Gauge’s data handling notes](SECURITY.md).

## Command line

```sh
gauge                    # One-line summary of remaining quota
gauge --json             # Quota windows, reset times and errors
gauge --tray             # Start the menu-bar app
gauge --stats            # Local token history and pending requests as JSON
gauge --settings         # Open the settings file in an editor
gauge --install-hooks    # Set up both agents in Alerts only mode
gauge --version          # Print the version
```

For a source build, use `./target/release/gauge` in place of `gauge`.
To install hooks for the app bundle, use its **Settings** window so that
the hook paths match the running app.

The one-line summary reports the lowest remaining percentage across each
provider’s main quota windows. In `--json`, each entry in `providers[].limits[]`
has a `label`, `used_percent`, `remaining_percent` and `resets_at`. The reset
time is a Unix timestamp in seconds, or `null` if unknown.

In `--stats`, `tokens.providers` contains period totals and `tokens.daily`
breaks usage down by date, provider and model. Check `attention.requests`
for sensitive text before sharing this output.

## Startup and updates

**Open at login** manages `~/Library/LaunchAgents/dev.gauge.tray.plist`.
Homebrew users can use `brew services start gauge` instead. Choose one
startup method to avoid running two copies. Use `brew services stop gauge`
to disable the service.

To upgrade, run `brew update && brew upgrade manuu-r/tap/gauge` and reopen
Gauge, or run `brew services restart gauge` if using the service. Settings
live at `~/Library/Application Support/Gauge/config.json`.

## Tests

```sh
cargo test
cargo clippy --all-targets -- -D warnings
./packaging/build-app.sh
```
