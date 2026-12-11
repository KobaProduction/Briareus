---
name: briareus-v1
description: "Use Briareus V1 MCP Hands or maintain the V1 platform and services."
---

# Briareus MCP usage and V1 platform

Use this Skill when working through any Briareus V1 MCP connection, even for
other projects. This is a Briareus-specific integration guide, not a universal
engineering workflow. AI Agent Workflow Skills, when installed, supply generic
Git, testing, development and deployment methods independently.

## For ordinary MCP tool use

1. Identify which Briareus Hand is relevant and inspect its available
   tools, descriptions, schemas, accounts, and effective permissions.
2. Load only the matching Hand's guidance. Prefer that Hand's local MCP
   Skill if supported, otherwise call its read_project_workflow tool.
   The source-specific reference maps in this package can also be read:
   - Server/files/terminal: references/docs/hands/server.md
   - GitHub and GitLab: references/docs/hands/source-control.md
   - Browser: references/docs/hands/browser.md
   - Analysis: references/docs/hands/analysis.md; then choose
     references/docs/hands/analysis/analyzer-r.md for Analyzer-R or
     references/docs/hands/analysis/analyzer-g.md for Analyzer-G.
     Before Analyzer-G script execution, read
     references/docs/hands/analysis/analyzer-g-scripting.md.
     Use public Analyzer-G tools, not direct external-engine calls.
   - Coolify and SigNoz: references/docs/hands/telemetry.md
   - Before a checkout, provider write/merge, OAuth reconnect, browser
     action, Coolify deploy or secret read: use
     references/docs/hands/troubleshooting/README.md and the relevant
     guide's preventive checks. On failure, classify client, Gateway,
     discovery, Hand and upstream/job errors before retry or recovery;
     never replay a possibly completed write or restart every service.
3. Read required guidance completely before dependent actions. Confirm
   credentials, working directory and actual remote/target state.
4. Respect user approval, tool boundaries, protected branches and secret
   handling. A visible tool does not grant its permission. A submitted
   deployment is not proof of a healthy resource.
5. Do not require a checkout of the Briareus repository or the independent
   AI Agent Workflow repository for ordinary MCP calls.

## Inline user approval in ChatGPT

**Reads never require approval.** For edits, deletion and other mutations,
ask inline only when the owner admin config enables it. Show the Hand,
account/resource, proposed change and configured deadline (Grafana: default
**one hour**), with **Approve** and **Decline**.

Grafana `approval_required` + `approval_mode:inline` + `executed:false`
is an unexecuted write proposal. Use its tool/target/minutes in a short
message. A button calls `GenUI.issueNewTurn` **synchronously on click** to
submit a real user-role turn; never call an MCP write from the button.
After approval, verify scope, deadline and current owner permissions before
proceeding. Re-ask for changed targets or expired decisions.

**Chat consent is not a trusted server grant.** Do not bypass owner
Ask/Deny, fabricate an approval or enable node-wide writes for an hour.
The native ChatGPT tool permission popup and MCP Apps remain independent.
See `references/docs/hands/inline-chat-approvals.md` and
`references/docs/hands/tool-catalog.md`.

## For modifying Briareus V1 itself

Read references/AGENTS.md, references/README.md and
references/docs/core/runtime.md in full. Follow their owner routing.
Discover deployable owners by their own docker-compose.yaml under services/.
Use the selected reference under references/services/ for its owner contract.
Operations and validation start from references/docs/operations/README.md;
Git and worktrees from references/docs/operations/git-and-worktrees.md.
Verify the active v1 branch and distinct V2 policies before making changes.

The project Skill and server-native Hand Skills are complementary; the
marketplace does not install or grant MCP connections. Universal engineering
Skills remain in their own AI Agent Workflow marketplace.
