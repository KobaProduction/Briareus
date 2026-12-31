use briareus_git::workflow::Presentation;

pub const HAND: Presentation = Presentation {
    display_name: "GitLab",
    instructions: "Call get_help({}) for GitLab project discovery, checkout, review and publishing guidance. Check account access and existing Server projects. Prefer direct push to main when permitted; use MR only on confirmed block or request. Use canonical projects/<repo>, never dated or duplicate clones.",
    advice: briareus_git::workflow::Advice {
        local_first: "Koba GitLab workflow: for substantial source changes, prefer one local-first cycle: checkout with mode='git' into the persistent Terminal workspace, authorize the checkout before creating commits, edit and validate locally, commit locally, then publish once with push_local_git. Push to the requested branch if GitLab permits it; create a merge request only when repository rules require one or the user requests one. Avoid repeated per-file GitLab API mutations; issues, merge requests, notes and pipelines remain control-plane operations. If Terminal Git lacks credentials, inspect GitLab accounts and call authorize_local_git(account_id, repository, destination), then retry. Check connected MCP authorization before asking the user for terminal credentials.",
        remote_disabled: "Remote GitLab source/history mutations are disabled by policy. Use checkout_repository with mode='git', perform source work in Terminal, authorize_local_git, and publish with push_local_git. Issues, merge requests, notes and pipeline controls remain available.",
        local_disabled: "Local Git transport is disabled by policy. Enable it in Version Control → GitLab → Settings before authorizing or pushing a local checkout.",
        checkout: "Preferred entry point for substantial source work. Use mode='git', continue in Terminal, then authorize and push the local checkout.",
        after_checkout: None,
        overview: "Call get_help for source-control guidance.",
        schema_hint: "Use get_help for the provider's source-control workflow and published tool schemas.",
    },
    catalog: include_str!("tools.json"),
    publishing: include_str!("skills/source-control-publishing/SKILL.md"),
    skill: "gitlab-repository-workflow",
    uri: "skill://gitlab-repository-workflow/SKILL.md",
};
