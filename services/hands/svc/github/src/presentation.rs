use briareus_git::workflow::Presentation;

pub const HAND: Presentation = Presentation {
    display_name: "GitHub",
    instructions: "Call get_help({}) for GitHub repository discovery, checkout, review and publishing guidance. Check accounts and existing Server projects first. Prefer direct push to main when permitted; use PR only on confirmed block or request. Use canonical projects/<repo>, never projects/<task>/repo.",
    advice: briareus_git::workflow::Advice {
        local_first: "Koba GitHub workflow: for substantial source changes, prefer one local-first cycle: checkout/clone into the persistent Terminal workspace, authorize the checkout before creating commits, edit and test locally, create local commits as needed, then publish once with an authenticated Git push or one batched atomic GitHub commit. Push to the requested branch if GitHub permits it; create a PR only when repository rules require one or the user requests one. Avoid repeated GitHub API mutations; they waste API quota and fragment history. If Terminal Git lacks credentials, inspect accounts and call authorize_local_git(account_id, repository, destination), then retry. Check connected MCP authorization before asking the user for terminal credentials.",
        remote_disabled: "Remote GitHub source/history mutations are disabled by policy. Use checkout_repository with mode='git', perform source work in Terminal, and publish through the configured Git transport. Use authorize_local_git to connect the selected MCP account to Terminal Git. PR/review/issues/Actions control-plane tools remain available.",
        local_disabled: "Local Git transport is disabled in application settings; enable it after review.",
        checkout: "Preferred entry point for substantial source work. Checkout with mode='git', continue in the persistent Terminal workspace, and publish once after validation.",
        after_checkout: Some(
            "Local-first workflow selected. Continue substantial edits/tests in Terminal and publish once.",
        ),
        overview: "Call get_help for source-control guidance.",
        schema_hint: "Use get_help for the provider's source-control workflow and published tool schemas.",
    },
    catalog: include_str!("tools.json"),
    publishing: include_str!("skills/source-control-publishing/SKILL.md"),
    skill: "github-repository-workflow",
    uri: "skill://github-repository-workflow/SKILL.md",
};
