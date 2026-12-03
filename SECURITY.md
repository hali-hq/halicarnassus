# Security

Halicarnassus runs coding agents on your machine, loads WebAssembly plugins, accepts
connections from paired phones and computers, and updates itself. A flaw in any of those
can reach your files, so please report it privately rather than in a public issue.

## Reporting a vulnerability

Use **Report a vulnerability** on the repository's Security tab (GitHub's private
vulnerability reporting). Include what you found, how to reproduce it, and the version
(Settings → About, or `hal whoami`).

You'll get an answer as soon as someone has looked at it. Once a fix is released, the
report can be published with credit to you, if you'd like.

## In scope

- Remote access: pairing, the LAN and Tailscale listeners, and what a paired device can do.
- The plugin sandbox: a plugin reaching beyond the capabilities it was granted.
- The updater: anything that could make the app install a build that isn't an official release.
- Secrets the app handles (pairing secrets, tokens) leaking to logs, screenshots or plugins.

Bugs in the coding agents themselves (Claude Code, Codex, Antigravity, local models) belong
with their own projects.
