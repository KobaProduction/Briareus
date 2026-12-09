# External Chromium dependency

This image contains Debian Chromium, Xvfb, nginx and upstream Supervisor only.
Its build context is this directory: it neither copies nor imports Briareus
services/shared packages, and has no application Python manifest or lock.

**Python-free runtime gap (verified on Tambov, 2026-12-08):** Debian's
`supervisor` package is a Python application. In the deployed Chromium image,
`/usr/bin/python3 /usr/bin/supervisord` is PID 1 (Python 3.11.2); Chromium,
Xvfb and nginx run as its children. The absence of a Python source manifest
does not mean this infrastructure container is Python-free. The Playwright
Hand depends on Supervisor's authenticated XML-RPC `/RPC2` methods
`getProcessInfo`, `startProcess`, and `stopProcess` for the `chromium`
program, with the established state/fault codes and protected control token.
Replace that lifecycle implementation with a native, contract-tested manager
before removing Python/Supervisor or deploying a replacement image. Preserve
the existing profile, runtime arguments, CDP origin, process-group cleanup and
fail-closed outcomes; do not make a running-browser restart part of an audit.

- CDP and health are private on port 9222; nginx handles Chromium's loopback
  binding and CDP discovery authority without an application proxy.
- Supervisor XML-RPC is private on port 9001 at `/RPC2`. User `browser` uses the
  required runtime `BROWSER_CONTROL_TOKEN`; no credential is included in the image.
- The Web service owns browser authorization, policy, extensions and lifecycle
  requests. It may write `/browser/launch-arguments.json` before an explicit
  start/restart. The generic launcher reads that data once, without watching it.
- Restarting/rebuilding Web or shared code does not stop the running browser.
  A Supervisor stop is explicit; the persistent profile remains on `/browser`.
- Workspace and download mounts are runtime data, never build/source inputs.

The Debian image index is pinned by digest. Updates to this infrastructure
recipe are deliberate dependency deployments, independent of application code.

Completed native downloads use `BROWSER_DOWNLOADS_PATH`, default
`/workspace/browser/downloads`, on the same runtime workspace mount as Server.
Chromium Preferences are updated only at a deliberate browser process start.
Web may also persist its Playwright-managed transfer into that directory.
