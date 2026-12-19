# Node container resource editor

Panel → Settings → Container resources exposes Provider Chromium, Hand Server and Provider Serena for the authenticated Gateway's node. Only an authenticated node administrator's panel session is accepted. PUT/POST require the verified browser Origin. The node and actor come from Gateway, never from a path/query/body chosen by the browser.

## Available now (when this candidate is installed)

- GET returns the last saved draft, its revision, and separately observed values. Missing data means unknown, not unlimited, zero, or a guessed site default.
- PUT requires all four bounded integer fields: CPU in millicores (1,000 per CPU), memory and /dev/shm in MiB, and the process-count ceiling. SHM cannot exceed memory. It appends an immutable record including actor, timestamp, node, target and revision. A stale revision yields 409; no runtime configuration is changed. The saved draft survives service restarts.
- PostgreSQL keeps drafts in `control_panel_resources.drafts`, isolated from the core schema. The service database role must be able to create/own its dedicated schema and table; if it cannot, the feature fails closed. Production provisioning should scope access to this owner. SQLite uses an independent file next to the configured Panel DB. The ephemeral SQLite test mode is not production persistence.
- Only Hand Server supplies an existing, authenticated source of observed CPU, memory and process limits. No telemetry or deployment fallback is inferred for an unavailable observation. None of the four fields is labeled applied based on a PUT or a commit.

## Explicitly not connected: runtime Apply

Apply is disabled in the editor. A direct POST with a valid saved revision returns 503; an outdated revision returns 409. This is intentional: no sanctioned controller that can write these deployment settings is installed. There is no Docker socket, shell command, generic manifest editor, general-purpose Git token, external callback, or newly exposed administration port.

A future node-local writer must implement the typed interface: fixed workload IDs, trusted node and authenticated actor, fixed numeric limits, expected revision, and a correlated submission receipt. It must atomically compare the bound revision at the real destination and record actions. A remote acceptance or configuration write is **not** running-state verification. A separate narrow observation must establish any later effective state. Changing SHM requires a controlled recreate with existing mounts/profile and service routing intact; no such action runs here.

The editor does not change current Chromium/Server/Serena settings, profiles, credentials, networks, processes, or Auto Deploy.
