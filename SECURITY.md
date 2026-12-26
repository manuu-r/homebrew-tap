# Security

## Reporting a vulnerability

Report security issues through a private
[GitHub security advisory](https://github.com/manuu-r/homebrew-tap/security/advisories/new).

## Quota and token data

Gauge uses existing sign-ins to check quota for enabled providers. It sends
no analytics.

- **Codex** handles its own sign-in. Gauge asks the local `codex app-server`
  for rate limits over standard input and output.
- **Claude** uses the OAuth token stored by Claude Code in the macOS Keychain
  or `~/.claude/.credentials.json`. Gauge requests usage from
  `https://api.anthropic.com/api/oauth/usage`.
- **Cursor** uses the access token from Cursor’s local state database, opened
  read-only. Gauge requests current plan usage from `api2.cursor.sh`.

Gauge passes Claude and Cursor credentials to `curl` through standard input
to keep them out of command-line arguments. Gauge does not store or refresh
these credentials.

Gauge computes token totals locally from Codex and Claude Code session logs.
Transcript contents stay on the Mac. The `--stats` export can include model
names, project paths, session IDs and pending requests. Review it before
sharing.

## Agent reviews

Hooks are optional. Setup updates `~/.codex/hooks.json` and
`~/.claude/settings.json` or their configured equivalents. It saves
owner-only backups of existing files alongside them. Backups can contain
sensitive settings.

- **Alerts only** records notices. **Tray approvals** adds `--tray-approval`
  to the two `PermissionRequest` handlers. Gauge only returns an allow
  decision after an explicit **Approve once**. It does not execute the
  requested command, modify its input or grant lasting permissions.
- The hook and tray communicate over a Unix socket in a private directory.
  Both check the macOS user and the Gauge executable path. Use the same
  trusted build for both, and protect the executable and agent settings
  from modification.
- The hook checks the request ID, provider and session before answering.
  A decision applies to one live request. **Use agent**, **Dismiss**,
  timeouts and disconnections grant no permission.
- The full review travels in memory. Gauge saves notices in owner-only
  files under `~/Library/Application Support/Gauge/attention`. These may
  include command text or a question. Dismissing a notice removes its
  message and project while keeping matching metadata. Gauge cleans up
  resolved notices and expires abandoned entries after an hour when
  checking for pending requests.

Turning off a provider disables its tray approvals and hides its notices.
Installed hooks can still record events. See [Manage hooks](README.md#manage-hooks)
for removal instructions.
