# Briareus V1 — optional future directions

**Status: ideas for possible future development, not an approved roadmap or target architecture.** These concepts were discussed in the retired V2 prototype. They are preserved only where useful for later consideration. None is mandatory, selected for implementation, or a prerequisite for V1. Individual ideas may be changed, deferred indefinitely or rejected. Any implementation requires a separate product decision, an owner, a concrete V1 contract and an acceptance scope.

The **implemented V1 state is defined by the current [runtime architecture](runtime.md) and service/Hand owner documentation**. Do not repeat existing V1 capabilities here or treat a V2 proposal as evidence that a feature already exists.

## Optional: Teams, Projects and human roles

One possible collaboration model is to organize Projects inside Teams, with people receiving access through Team membership, direct Project membership, or both. Possible human roles could include Project administrator, Team administrator and installation-wide/root administrator.

The actual hierarchy, role set, membership inheritance and storage of authorization data are open. A system-wide administrator, if introduced, would be a verified human role—not Linux root, a container user or an AI agent. Assignment and recovery would need explicit, auditable human authority; first sign-in or an agent must never acquire it automatically. External OIDC remains the existing human authentication authority; whether membership and domain roles belong in identity-provider claims or Briareus state requires a separate design.

A logical Project could become a collaboration and access scope. It must not be confused with a current Server `workspace_id`, Git repository, worktree, browser session or task. One possible identity model is a stable logical Project UUID across Node placements, with a Node UUID + Project UUID identifying each independent local placement. That would not imply shared files, credentials, permissions or automatic replication. Team membership must not silently expose every Project, and Project membership must not imply administration of an entire Node.

## Optional: centralized view of independent Nodes

Current V1 installations remain independently deployed and operated. A future Control Panel might offer a unified view of several Nodes. A Node could be associated with a Team or deliberately made available more broadly under an explicit policy. A future management connection could be initiated by the Control Panel or by a Node; connection direction alone would not grant access or change which side owns local execution state.

A future logical Project might have placements on one or more Nodes. Each Node would retain its own local workspace, module selection, runtime state and last applied resources; a central management view could reconcile observed state without becoming the execution authority or a synchronous dependency for every operation. The same logical identity would not imply shared filesystems, replicated credentials, inherited permissions or automatic synchronization. Node/Project placement, offline behavior, registration and revocation all need separate decisions. A management channel might be initiated by either side; connection direction alone must not confer authority. Automated Node provisioning is not required: the existing per-node deployment and Coolify workflow may remain appropriate.

## Optional: platform-wide AgentSessions and granular operation access

**Already implemented in V1:** Playwright owns named managed External browser sessions, per-session/tab rights and administrator-controlled consent for creating those browser sessions. Grafana owns its `Deny / Ask / Allow` tool policy and optional one-use inline approval for eligible writes; the reusable `shared/tool-permissions` decision kernel is currently consumed by Grafana. These are Hand-specific capabilities and policies, not a platform-wide human/agent identity or grant system.

**Optional V2-derived direction:** a platform-wide `AgentSession` could identify an agent execution context separately from the human who administers or approves work. It might be scoped to a Node and logical Project, independent of one MCP connection, and usable across several Hands on that Node within the same Project. One MCP client could create multiple independent sessions; a new session would inherit no grants or approval authority. A session ID, model name, chat title or self-declared agent name is not proof of a distinct real-world identity. Creating a session would not itself grant protected operations.

A future access model could distinguish human authority, agent execution context, operation admission and explicit approve/deny decisions with audit. Policies would still be enforced by the Hand that owns the operation; a shared decision type would not create a global permission service. Reads should not acquire unnecessary prompts. Routine writes might be allowed by explicit policy, while sensitive operations could support one-use approval.

The V2 ideas of **enforced** and **auto-approved** session modes are only options to evaluate, not a selected V1 feature. In an enforced mode, protected operations might require a grant/approval for the exact operation and resource. In an auto-approved mode, a valid session might perform allowed actions inside its own Project without a separate human approval for each operation. Both modes must preserve active-session checks, operation validation, audit and unconditional Project isolation. Only an appropriately scoped human administrator could change the mode. An agent must not grant itself access, appoint its own approver, approve its own privilege escalation or change a human-managed policy. A delegated approver session, if introduced, would be explicitly appointed by a human and scoped to a Node/Project/resource; it could not appoint other approvers, approve its own requesting session or gain human/Control Panel administration. Session lifetime, operation lifetime, grant expiry and explicit cancellation remain separate design questions, not contracts already adopted by V1.

## Optional: resources, secrets and file movement

Provider credentials currently remain under their owning V1 capability contracts. A future multi-Node product might need an explicit way to expose, deliver or migrate selected accounts and resources. A possible design could keep source credentials on their owning Nodes, deliver scoped/versioned material to a destination and reconcile missed updates after reconnect. The Control Panel should not become a per-operation credential broker or expose plaintext secrets. Source of truth, storage, revocation behavior and delivery transport remain undecided.

If logical Projects are introduced, their filesystem/runtime isolation would need a real boundary, not only a Project ID or UI filter. One possible model is for Files, terminal and browser capabilities operating in the same Project to use that Project's scoped workspace, while module-private analysis databases and browser profiles remain private. A separately shared Node-wide directory is another optional collaboration idea; one possible rule is that all authorized local Projects can read/write its contents without per-entry grants, while actions remain attributable for audit. It must remain distinct from private Project workspaces, credentials and module databases. Node-managed system toolchains could also be considered separately: agents might execute protected system installations read-only while keeping Project-local dependencies and environments writable.

Cross-Node or cross-Project file transfer could be an explicit capability. Such a flow would need source and destination authorization, bounded transfer, integrity verification and a separately authorized source deletion after destination confirmation. It would not imply automatic workspace replication or transfer of agent permissions.

## Optional: communication and delivery mechanisms

Keep the semantics of **events, bidirectional commands/results, file streaming and public MCP** distinct. They have different delivery, replay, identity and failure requirements. V1 currently uses its documented event transport; alternatives such as SSE, WebSocket, WSS with Protobuf or gRPC may be compared against real requirements. No V2 transport choice is mandatory, and no frontend rewrite follows from these concepts.

## What is not being ported from V2

- No V2 Python source, runtime, dependencies, scripts or Python-specific architecture. Briareus-owned backend and Hands use **Rust**; apply idiomatic Rust types, traits, ownership and error handling within existing V1 owners.
- No V2 Rauthy identity implementation or second human identity provider.
- No copied Node Access/Cedar runtime or mandatory global session/grant service. Cedar remains only a possible future evaluation.
- No separate Files/Terminal Hands where V1 Server already owns those capabilities.
- No mandatory gRPC/WSS-Protobuf control plane, central Resources service/database or V2 source-folder topology.
- No V2 deployment, migration, rollout or historical implementation workflow.

The separate [V1 architecture principles](architecture-principles.md) describe how to apply useful Clean Architecture/DDD ideas to the existing Rust and TypeScript codebase. They do not require copying V2's Python examples or directory structure.
