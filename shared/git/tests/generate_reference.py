"""Generate offline replay cases from the original Python MCP adapters.

All upstream calls are intercepted at the shared HTTP transport boundary.
This is an executable reference, not a second hand-written expected response.
Run with the repository's frozen Python environment before removing Python.
"""

# Source roots must be registered before importing the monorepo adapters.
# ruff: noqa: E402
from __future__ import annotations

import asyncio
import json
import runpy
import sys
from collections.abc import Callable, Sequence
from concurrent.futures import Future
from pathlib import Path
from types import SimpleNamespace
from typing import Self, TypedDict
from unittest.mock import patch
from urllib.parse import urlsplit

ROOT = Path(__file__).resolve().parents[3]
runner = runpy.run_path(str(ROOT / "tests/run_briareus_contracts.py"))
sys.path[:0] = [str(p) for p in (ROOT, *runner["source_roots"](), *runner["test_directories"]())]

from briareus_git.provider_tools import register_account_tools
from briareus_github.github_actions_tools import register_github_actions_tools
from briareus_github.github_collab_tools import register_github_collab_tools
from briareus_github.github_core_tools import register_github_core_tools
from briareus_github.github_review_tools import register_github_review_tools
from briareus_github.github_tools import register_github_workflow_tools
from briareus_github_policy import GitHubRuntimePolicy
from briareus_gitlab.gitlab_tools import register_gitlab_tools
from briareus_http_transport.http_transport import HttpTransportResponse
from briareus_tool_annotations import DESTRUCTIVE_EXTERNAL, READ_EXTERNAL, WRITE_EXTERNAL
from fastmcp import Client, FastMCP
from test_briareus_git_workflow_followups import (
    GitHubPrettyIdentityClient,
    GitLabClient,
    github,
    gitlab,
)

REPO = "team/repo"
USER = {
    "id": 17,
    "login": "fixture",
    "name": "Fixture",
    "email": "fixture@example.test",
    "type": "User",
    "username": "fixture",
    "state": "active",
}
ISSUE = {
    "id": 21,
    "number": 2,
    "iid": 2,
    "title": "Issue",
    "body": "Body",
    "description": "Body",
    "state": "open",
    "html_url": "https://example.test/issue/2",
}
COMMENT = {
    "id": 9,
    "body": "Note",
    "user": USER,
    "author": USER,
    "html_url": "https://example.test/comment/9",
    "created_at": "2026-01-01",
    "updated_at": "2026-01-02",
    "in_reply_to_id": 8,
}
PULL = {
    "id": 22,
    "number": 2,
    "title": "PR",
    "state": "open",
    "body": "Body",
    "draft": False,
    "merged": False,
    "head": {"ref": "feature", "sha": "abc", "repo": {"full_name": REPO}},
    "base": {"ref": "main", "repo": {"full_name": REPO}},
    "mergeable": True,
    "mergeable_state": "clean",
    "html_url": "https://example.test/pull/2",
    "node_id": "PR_fixture",
}
MR = {
    "id": 23,
    "iid": 2,
    "title": "MR",
    "state": "opened",
    "source_branch": "feature",
    "target_branch": "main",
    "sha": "abc",
    "source_project_id": 7,
    "target_project_id": 7,
    "diff_refs": {"base_sha": "base", "start_sha": "start", "head_sha": "abc"},
}
RUN = {
    "id": 4,
    "name": "CI",
    "head_branch": "feature",
    "head_sha": "abc",
    "status": "completed",
    "conclusion": "success",
    "event": "push",
    "html_url": "https://example.test/run/4",
}
JOB = {
    "id": 5,
    "name": "test",
    "status": "completed",
    "conclusion": "success",
    "html_url": "https://example.test/job/5",
}
CHECKS = {
    "check_runs": [
        {
            "name": n,
            "status": "completed",
            "conclusion": "success",
            "app": {"slug": "fixture"},
            "details_url": "https://example.test/check",
        }
        for n in ("test", "docker")
    ]
}
REVIEW = {
    "id": 8,
    "user": USER,
    "state": "APPROVED",
    "body": "Reviewed",
    "submitted_at": "2026-01-01",
    "commit_id": "abc",
}
TAG = {"name": "v1", "commit": {"id": "abc", "sha": "abc"}}
FILE = {
    "type": "file",
    "sha": "blob",
    "path": "src/file.txt",
    "size": 1,
    "encoding": "base64",
    "content": "YQ==",
}
META = {
    "id": 7,
    "full_name": REPO,
    "private": False,
    "default_branch": "main",
    "fork": False,
    "archived": False,
    "permissions": {"push": True},
    "path_with_namespace": REPO,
    "visibility": "private",
}


class Reply(TypedDict):
    body: object
    status: int
    headers: dict[str, str]


type Case = tuple[str, dict[str, object], tuple[Reply, ...]]


def reply(body: object, status: int = 200, headers: dict[str, str] | None = None) -> Reply:
    return {
        "body": body,
        "status": status,
        "headers": {"Content-Type": "application/json", **(headers or {})},
    }


def gh(name: str, args: dict[str, object], *responses: Reply) -> Case:
    return (name, {"account_id": "fixture", "repository": REPO, **args}, responses)


def gl(name: str, args: dict[str, object], *responses: Reply, repository: bool = False) -> Case:
    return (
        name,
        {"account_id": "fixture", ("repository" if repository else "project"): REPO, **args},
        responses,
    )


GITHUB = [
    gh(
        "list_issues",
        {"state": "all", "page": 2},
        reply([ISSUE, {"pull_request": {}, "number": 3}]),
    ),
    gh("get_issue", {"number": 2}, reply(ISSUE)),
    gh("create_issue", {"title": "Issue", "body": "Body", "labels": ["bug"]}, reply(ISSUE, 201)),
    gh(
        "update_issue",
        {"number": 2, "state": "closed", "labels": []},
        reply({**ISSUE, "state": "closed"}),
    ),
    gh("add_issue_comment", {"number": 2, "body": "Note"}, reply(COMMENT, 201)),
    gh("update_issue_comment", {"comment_id": 9, "body": "Note"}, reply(COMMENT)),
    gh("delete_issue_comment", {"comment_id": 9, "confirm": True}, reply(None, 204)),
    gh("list_conversation_comments", {"number": 2, "per_page": 1}, reply([COMMENT])),
    gh("list_pull_requests", {"state": "all"}, reply([PULL])),
    gh("get_pull_request", {"number": 2}, reply({**PULL, "merged": True, "state": "closed"})),
    gh("create_pull_request", {"title": "PR", "head": "feature", "base": "main"}, reply(PULL, 201)),
    gh(
        "update_pull_request",
        {"number": 2, "title": "Updated"},
        reply({**PULL, "title": "Updated"}),
    ),
    gh(
        "pull_files",
        {"number": 2},
        reply(
            [
                {
                    "filename": "file.txt",
                    "status": "modified",
                    "additions": 1,
                    "deletions": 2,
                    "patch": "fixture",
                }
            ]
        ),
    ),
    gh("list_reviews", {"number": 2}, reply([REVIEW])),
    gh(
        "create_review",
        {"number": 2, "event": "COMMENT", "body": "Reviewed", "commit_id": "abc"},
        reply(REVIEW, 201),
    ),
    gh(
        "list_review_comments",
        {"number": 2},
        reply([{**COMMENT, "path": "file.txt", "line": 2, "side": "RIGHT", "commit_id": "abc"}]),
    ),
    gh("update_review_comment", {"comment_id": 9, "body": "Note"}, reply(COMMENT)),
    gh(
        "reply_to_review_comment",
        {"number": 2, "comment_id": 8, "body": "Note"},
        reply(COMMENT, 201),
    ),
    gh(
        "request_reviewers",
        {"number": 2, "reviewers": ["fixture"], "team_reviewers": ["team"]},
        reply({"requested_reviewers": [USER], "requested_teams": [{"slug": "team"}]}),
    ),
    gh("remove_requested_reviewers", {"number": 2, "reviewers": ["fixture"]}, reply(PULL)),
    gh("required_checks", {"ref": "abc"}, reply(CHECKS)),
    gh("required_reviews", {"number": 2}),
    gh(
        "merge_pull_request",
        {"number": 2, "expected_head_sha": "abc"},
        reply(PULL),
        reply(CHECKS),
        reply({"merged": True, "sha": "merged", "message": "Merged"}),
    ),
    gh("check_runs", {"ref": "abc"}, reply(CHECKS)),
    gh("workflow_runs", {"branch": "feature", "page": 2}, reply({"workflow_runs": [RUN]})),
    gh("workflow_jobs", {"run_id": 4}, reply({"jobs": [JOB]})),
    gh(
        "workflow_files",
        {"run_id": 4},
        reply(
            {
                "total_count": 1,
                "artifacts": [
                    {
                        "id": 6,
                        "name": "artifact",
                        "size_in_bytes": 12,
                        "expired": False,
                        "created_at": "2026-01-01",
                        "expires_at": "2026-02-01",
                    }
                ],
            }
        ),
    ),
    gh("enable_workflow", {"workflow_id": "ci.yaml"}, reply(None, 204)),
    gh(
        "dispatch_workflow",
        {"workflow_id": "ci.yaml", "ref": "feature", "inputs": {"name": "fixture"}},
        reply(None, 204),
    ),
    gh("rerun_workflow_job", {"job_id": 5}, reply(None, 201)),
    gh("rerun_failed_workflow_jobs", {"run_id": 4}, reply(None, 201)),
    gh("rerun_workflow_run", {"run_id": 4}, reply(None, 201)),
    gh("cancel_workflow_run", {"run_id": 4}, reply(None, 202)),
    gh(
        "create_branch",
        {"branch": "feature", "from_branch": "main"},
        reply({"object": {"sha": "abc"}}),
        reply({"ref": "refs/heads/feature"}, 201),
    ),
    gh("delete_branch", {"branch": "feature"}, reply({"protected": False}), reply(None, 204)),
    gh(
        "rename_branch",
        {"branch": "feature", "new_name": "renamed"},
        reply({"name": "renamed"}, 201),
    ),
    gh(
        "fast_forward",
        {"branch": "feature", "to_ref": "main"},
        reply({"sha": "abc"}),
        reply({"object": {"sha": "abc"}}),
    ),
    gh(
        "create_tag",
        {"tag": "v1", "target_ref": "main"},
        reply({"sha": "abc"}),
        reply({"ref": "refs/tags/v1"}, 201),
    ),
    gh("delete_tag", {"tag": "v1"}, reply(None, 204)),
    gh(
        "put_file",
        {"path": "src/file.txt", "content": "a", "message": "save", "branch": "feature"},
        reply(FILE),
        reply(USER),
        reply({"commit": {"sha": "new"}, "content": {"sha": "blob"}}, 200),
    ),
    gh(
        "delete_file",
        {"path": "src/file.txt", "message": "remove", "branch": "feature"},
        reply(FILE),
        reply(USER),
        reply({"commit": {"sha": "new"}}),
    ),
]
GITLAB = [
    gl("list_issues", {"search": "issue"}, reply([ISSUE], headers={"X-Next-Page": "2"})),
    gl("get_issue", {"number": 2}, reply(ISSUE), repository=True),
    gl(
        "create_issue",
        {"title": "Issue", "body": "Body", "labels": ["bug"]},
        reply(ISSUE, 201),
        repository=True,
    ),
    gl(
        "update_issue",
        {"number": 2, "state": "closed", "labels": []},
        reply({**ISSUE, "state": "closed"}),
        repository=True,
    ),
    gl("add_note", {"target": "issue", "iid": 2, "body": "Note"}, reply(COMMENT, 201)),
    gl(
        "update_note",
        {"target": "merge_request", "iid": 2, "note_id": 9, "body": "Note"},
        reply(COMMENT),
    ),
    gl(
        "delete_note",
        {"target": "issue", "iid": 2, "note_id": 9, "confirm": True},
        reply(None, 204),
    ),
    gl(
        "list_notes",
        {"target": "merge_request", "iid": 2},
        reply([COMMENT], headers={"X-Next-Page": "2"}),
    ),
    gl("list_merge_requests", {"state": "opened"}, reply([MR], headers={"X-Next-Page": "2"})),
    gl("get_merge_request", {"iid": 2}, reply({**MR, "state": "merged"})),
    gl(
        "create_merge_request",
        {"source_branch": "feature", "target_branch": "main", "title": "MR", "draft": True},
        reply(MR, 201),
    ),
    gl("update_merge_request", {"iid": 2, "title": "Updated"}, reply({**MR, "title": "Updated"})),
    gl(
        "list_merge_request_diffs",
        {"iid": 2},
        reply([{"new_path": "file.txt", "diff": "fixture"}], headers={"X-Next-Page": "2"}),
    ),
    gl("merge_merge_request", {"iid": 2, "sha": "abc"}, reply({**MR, "state": "merged"})),
    gl(
        "get_merge_request_approvals",
        {"iid": 2, "include_rules": True},
        reply({"approved": True}),
        reply({"rules": []}),
    ),
    gl(
        "set_merge_request_approval",
        {"iid": 2, "approved": True, "expected_head_sha": "abc"},
        reply({"approved": True}),
    ),
    gl("list_reviewers", {"iid": 2}, reply([USER])),
    gl("set_reviewers", {"iid": 2, "reviewer_ids": [17]}, reply(MR)),
    gl(
        "create_review_thread",
        {"iid": 2, "body": "Note"},
        reply({"id": "thread", "notes": [COMMENT]}, 201),
    ),
    gl(
        "reply_to_review_thread",
        {"iid": 2, "thread_id": "thread", "body": "Note"},
        reply(COMMENT, 201),
    ),
    gl(
        "update_review_comment",
        {"iid": 2, "thread_id": "thread", "comment_id": 9, "body": "Note"},
        reply(COMMENT),
    ),
    gl(
        "list_review_threads",
        {"number": 2},
        reply([{"id": "thread", "notes": [COMMENT]}], headers={"X-Next-Page": "2"}),
        repository=True,
    ),
    gl(
        "set_review_thread_resolved",
        {"number": 2, "thread_id": "thread", "resolved": True},
        reply({"id": "thread", "notes": [COMMENT]}),
        repository=True,
    ),
    gl(
        "rebase_merge_request",
        {"iid": 2, "expected_head_sha": "abc"},
        reply(MR),
        reply({"rebase_in_progress": True}, 202),
    ),
    gl("list_pipelines", {"ref": "feature"}, reply([RUN], headers={"X-Next-Page": "2"})),
    gl("list_pipeline_jobs", {"pipeline_id": 4}, reply([JOB], headers={"X-Next-Page": "2"})),
    gl("get_pipeline", {"pipeline_id": 4}, reply(RUN)),
    gl("get_job", {"job_id": 5}, reply(JOB)),
    gl("control_job", {"job_id": 5, "action": "retry"}, reply(JOB, 201)),
    gl(
        "create_pipeline",
        {"ref": "feature", "variables": {"A": "value"}, "inputs": {"name": "fixture"}},
        reply(RUN, 201),
    ),
    gl("retry_pipeline", {"run_id": 4}, reply(RUN), repository=True),
    gl("cancel_pipeline", {"run_id": 4}, reply(RUN), repository=True),
    gl("list_commit_statuses", {"sha": "abc"}, reply([JOB], headers={"X-Next-Page": "2"})),
    gl(
        "create_branch",
        {"branch": "feature", "from_branch": "main"},
        reply({"name": "feature"}, 201),
        repository=True,
    ),
    gl("delete_branch", {"branch": "feature"}, reply(None, 204), repository=True),
    gl("create_tag", {"tag": "v1", "target_ref": "main"}, reply(TAG, 201), repository=True),
    gl("delete_tag", {"tag": "v1"}, reply(None, 204), repository=True),
    gl(
        "put_file",
        {"path": "src/file.txt", "content": "a", "commit_message": "save", "branch": "feature"},
        reply(FILE),
        reply({"file_path": "src/file.txt"}, 200),
    ),
    gl(
        "delete_file",
        {"path": "src/file.txt", "commit_message": "remove", "branch": "feature"},
        reply(None, 204),
    ),
    gl(
        "commit_actions",
        {
            "branch": "feature",
            "commit_message": "save",
            "actions": [{"action": "create", "file_path": "new.txt", "content": "a"}],
        },
        reply({"id": "new"}, 201),
    ),
]


# Additional Git-data and history cases. Object IDs are synthetic; no provider
# mutation or real repository is contacted by this generator.
def git_commit(
    sha: str, tree: str, parents: Sequence[str] = (), identity: bool = False
) -> dict[str, object]:
    signature = {
        "name": "Fixture" if identity else "Old",
        "email": "fixture@example.test" if identity else "old@example.test",
        "date": "2026-01-01T00:00:00Z",
    }
    return {
        "sha": sha,
        "tree": {"sha": tree},
        "message": f"commit {tree}",
        "parents": [{"sha": p} for p in parents],
        "author": signature,
        "committer": signature,
    }


OLD = git_commit("old", "tree", ["base"])
NEW = git_commit("new", "tree", ["base"], True)
ROOT_COMMIT = git_commit("base", "root", [], True)
LEFT = git_commit("left", "left-tree", ["base"])
RIGHT = git_commit("right", "right-tree", ["base"])
MERGE = git_commit("old", "tree", ["left", "right"])
NEW_LEFT = git_commit("new-left", "left-tree", ["base"], True)
NEW_RIGHT = git_commit("new-right", "right-tree", ["base"], True)
NEW_MERGE = git_commit("new", "tree", ["new-left", "new-right"], True)
HEAD = {"object": {"sha": "old"}}
GITHUB.extend(
    [
        gh(
            "reset_branch",
            {"branch": "feature", "target_ref": "base", "expected_head_sha": "old"},
            reply(HEAD),
            reply({"sha": "base"}),
            reply({"status": "ahead", "behind_by": 0}),
        ),
        gh("merge_branch", {"base": "feature", "head": "main"}, reply(None, 204)),
        gh(
            "update_pull_branch",
            {"number": 2, "expected_head_sha": "abc"},
            reply({"message": "queued"}, 202),
        ),
        gh(
            "commit_files",
            {
                "branch": "feature",
                "message": "save",
                "expected_head_sha": "old",
                "changes": [{"path": "new.txt", "content": "a"}],
            },
            reply(HEAD),
            reply(OLD),
            reply({"sha": "blob"}, 201),
            reply({"sha": "new-tree"}, 201),
            reply(USER),
            reply({"sha": "new"}, 201),
            reply(HEAD),
            reply({"object": {"sha": "new"}}),
        ),
        gh(
            "copy_files",
            {
                "source_ref": "feature",
                "branch": "feature",
                "message": "copy",
                "expected_head_sha": "old",
                "copies": [{"source_path": "file.txt", "destination_path": "copy.txt"}],
            },
            reply({"sha": "old"}),
            reply(HEAD),
            reply(OLD),
            reply(
                {
                    "tree": [
                        {
                            "path": "file.txt",
                            "sha": "blob",
                            "type": "blob",
                            "mode": "100644",
                            "size": 1,
                        }
                    ]
                }
            ),
            reply(
                {
                    "tree": [
                        {
                            "path": "file.txt",
                            "sha": "blob",
                            "type": "blob",
                            "mode": "100644",
                            "size": 1,
                        }
                    ]
                }
            ),
            reply({"sha": "new-tree"}, 201),
            reply(USER),
            reply({"sha": "new"}, 201),
            reply(HEAD),
            reply({"object": {"sha": "new"}}),
        ),
        gh(
            "rewrite_branch_identity",
            {"branch": "feature", "expected_head_sha": "old", "base_sha": "base"},
            reply({"protected": False}),
            reply(HEAD),
            reply(OLD),
            reply(USER),
            reply(NEW, 201),
            reply(NEW),
        ),
        gh(
            "rewrite_branch_identity_graph",
            {"branch": "feature", "expected_head_sha": "old"},
            reply({"protected": False}),
            reply(HEAD),
            reply(MERGE),
            reply(LEFT),
            reply(ROOT_COMMIT),
            reply(RIGHT),
            reply(USER),
            reply(NEW_LEFT, 201),
            reply(NEW_RIGHT, 201),
            reply(NEW_MERGE, 201),
            reply(NEW_MERGE),
        ),
        gh(
            "repoint_reserved_branch",
            {"branch": "release", "expected_head_sha": "old", "target_sha": "new"},
            reply(META),
            reply({"protected": False}),
            reply(HEAD),
            reply(OLD),
            reply(NEW),
            reply(USER),
        ),
        gh("list_repositories", {}, reply([META]), reply(USER)),
        gh("status", {}, reply(META), reply(USER)),
        gh("get_file", {"path": "src/file.txt", "ref": "main"}, reply(FILE)),
        gh(
            "list_directory",
            {"path": "src", "ref": "main"},
            reply(
                [
                    {
                        "name": "file.txt",
                        "path": "src/file.txt",
                        "type": "file",
                        "size": 1,
                        "sha": "blob",
                    }
                ]
            ),
        ),
        gh("list_tags", {}, reply([TAG])),
        gh(
            "list_branches",
            {},
            reply(
                [
                    {"name": "main", "protected": True, "commit": {"sha": "abc"}},
                    {"name": "release", "protected": False, "commit": {"sha": "def"}},
                ]
            ),
        ),
        gh(
            "compare",
            {"base": "main", "head": "feature"},
            reply(
                {
                    "status": "ahead",
                    "ahead_by": 1,
                    "behind_by": 0,
                    "total_commits": 1,
                    "files": [
                        {"filename": "file.txt", "status": "added", "additions": 1, "deletions": 0}
                    ],
                }
            ),
        ),
        gh(
            "search_code",
            {"query": "needle"},
            reply(
                {
                    "total_count": 1,
                    "items": [{"name": "file.txt", "path": "src/file.txt", "sha": "blob"}],
                }
            ),
        ),
    ]
)
# list_repositories has no repository argument.
for case in GITHUB:
    if case[0] == "list_repositories":
        case[1].pop("repository", None)

GITLAB.extend(
    [
        gl("project_status", {}, reply(META)),
        gl(
            "get_file",
            {"path": "src/file.txt", "ref": "main"},
            reply(
                {
                    **FILE,
                    "file_path": "src/file.txt",
                    "blob_id": "blob",
                    "commit_id": "abc",
                    "last_commit_id": "abc",
                }
            ),
            repository=True,
        ),
        gl("list_tags", {}, reply([TAG], headers={"X-Next-Page": "2"}), repository=True),
        gl(
            "list_branches",
            {},
            reply([{"name": "main", "protected": True}], headers={"X-Next-Page": "2"}),
        ),
        gl(
            "list_tree",
            {},
            reply([{"id": "blob", "path": "file.txt"}], headers={"X-Next-Page": "2"}),
        ),
        gl(
            "list_commits",
            {},
            reply([{"id": "abc", "message": "fixture"}], headers={"X-Next-Page": "2"}),
        ),
        gl(
            "get_commit",
            {"ref": "abc"},
            reply({"id": "abc", "message": "fixture"}),
            reply([{"new_path": "file.txt"}]),
            repository=True,
        ),
        gl(
            "compare",
            {"from_ref": "main", "to_ref": "feature"},
            reply({"commits": [{"id": "abc"}], "diffs": []}),
        ),
        gl(
            "search_code",
            {"search": "needle"},
            reply([{"path": "file.txt", "data": "needle"}], headers={"X-Next-Page": "2"}),
        ),
    ]
)
for case in GITLAB:
    if case[0] == "account_status":
        case[1].pop("repository", None)


class SerialExecutor:
    def __init__(self, **_: object) -> None:
        pass

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *_: object) -> None:
        pass

    def submit[**P, T](self, fn: Callable[P, T], *args: P.args, **kwargs: P.kwargs) -> Future[T]:
        future: Future[T] = Future()
        try:
            future.set_result(fn(*args, **kwargs))
        except Exception as exc:
            future.set_exception(exc)
        return future


def record_transport(
    name: str, pending: list[Reply], requests: list[dict[str, object]]
) -> Callable[..., HttpTransportResponse]:
    def request(
        method: str, target: str, *, body: bytes | None = None, **_: object
    ) -> HttpTransportResponse:
        if not pending:
            raise AssertionError(f"{name}: unexpected upstream request {method} {target}")
        response = pending.pop(0)
        url = urlsplit(target)
        requests.append(
            {
                "method": method,
                "path": url.path,
                "query": url.query,
                "payload": json.loads(body) if body else None,
                "response": response,
            }
        )
        raw = b"" if response["body"] is None else json.dumps(response["body"]).encode()
        return HttpTransportResponse(
            status=response["status"],
            headers=response["headers"],
            body=raw,
            will_close=False,
        )

    return request


async def generate(provider: str, cases: list[Case]) -> None:
    adapter = github() if provider == "github" else gitlab()
    mcp = FastMCP("offline reference")

    def factory(_: str) -> GitHubPrettyIdentityClient | GitLabClient:
        return adapter

    if provider == "github":
        register_account_tools(
            mcp, lambda: {"accounts": []}, lambda *_: {}, READ_EXTERNAL, "GitHub"
        )
        register_github_core_tools(
            mcp,
            factory,
            READ_EXTERNAL,
            WRITE_EXTERNAL,
            DESTRUCTIVE_EXTERNAL,
            lambda: GitHubRuntimePolicy(remote_source_mutations_enabled=True),
        )
        register_github_workflow_tools(
            mcp, factory, READ_EXTERNAL, WRITE_EXTERNAL, DESTRUCTIVE_EXTERNAL
        )
        register_github_review_tools(mcp, factory, READ_EXTERNAL)
        register_github_collab_tools(mcp, factory, READ_EXTERNAL, WRITE_EXTERNAL)
        register_github_actions_tools(
            mcp, factory, READ_EXTERNAL, WRITE_EXTERNAL, DESTRUCTIVE_EXTERNAL
        )
    else:
        register_gitlab_tools(
            mcp,
            SimpleNamespace(
                accounts=lambda: {"accounts": []},
                account_capabilities=lambda *_: {},
                client=factory,
            ),
            READ_EXTERNAL,
            WRITE_EXTERNAL,
            DESTRUCTIVE_EXTERNAL,
        )
    result = []
    async with Client(mcp) as client:
        for name, args, replies in cases:
            # Fresh identity cache for each scenario, matching a fresh Rust adapter.
            adapter = github() if provider == "github" else gitlab()
            if provider == "github":
                adapter.protected_branches = frozenset({"release"})
            pending = list(replies)
            requests: list[dict[str, object]] = []

            request = record_transport(name, pending, requests)

            with (
                patch.object(adapter._transport, "request", side_effect=request),
                patch("briareus_github.github_identity.ThreadPoolExecutor", SerialExecutor),
            ):
                response = await client.call_tool_mcp(name, args)
            if response.is_error or pending:
                raise RuntimeError(
                    f"{provider}/{name}: error={response.is_error}, "
                    f"remaining={len(pending)}, response={response.content}"
                )
            result.append(
                {
                    "tool": name,
                    "arguments": args,
                    "requests": requests,
                    "expected": response.structured_content,
                }
            )
    output = ROOT / "shared/git/tests/reference" / f"{provider}.json"
    output.write_text(json.dumps(result, ensure_ascii=False, indent=2) + "\n")
    print(provider, len(result), "Python reference cases")


async def main() -> None:
    await generate("github", GITHUB)
    await generate("gitlab", GITLAB)


if __name__ == "__main__":
    asyncio.run(main())
