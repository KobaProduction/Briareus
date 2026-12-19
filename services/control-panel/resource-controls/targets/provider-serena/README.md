# Provider Serena resource editor: target boundary

The editor target is the external `provider-serena`, not the Briareus
`Hand / Serena` client. Resolve the node and target in the authenticated
server. Do not accept a Coolify UUID, filesystem path, provider URL or arbitrary
process command from the browser.

The provider's checked Compose defines `mem_limit: 16g`, drops capabilities,
uses `no-new-privileges`, runs as UID/GID 1000 and keeps two external named
volumes: the shared workspace and isolated Serena state. There is no explicit
CPU quota, PID cap, SHM size or swap option in this recipe. A declared fallback,
past diagnostic log line or saved value is **not** a fresh effective limit.
Do not start a project, read workspace data, or invoke the Server terminal
to manufacture a live readback of this different container.

Until a trusted private resource controller can confirm which instance it
updated, all four effective fields are unknown. Drafts are not live-applied;
memory defaults (including any implicit swap allowance) remain untouched.
Do not remove the cap, invent a live CPU/PID/SHM limit or label an unverified
value “unlimited”. A future adapter must bind an immutable deployment owner
to this node, request only the four typed knobs and read back effective values.
A generic Docker socket, shell endpoint or broad Coolify account in the Panel
is not that adapter.

SHM recreation and shrinking memory/PIDs require a workload-aware check;
in-flight language-server calls must not silently be killed. A future rollout
must preserve the workspace, state volume, networking and container identity
constraints. The ordinary logging and language-server settings are not resource
limits and are outside this editor.
