from __future__ import annotations

import unittest
from unittest.mock import patch

from briareus_github.github_agent import GitHubAgentError, GitHubRequestError
from briareus_github.github_identity import GitHubPrettyIdentityClient
from briareus_gitlab.errors import GitLabError
from briareus_gitlab.gitlab_client import GitLabClient
from briareus_gitlab.models import GitLabProfile, GitLabResponse
from briareus_http_transport.http_transport import HttpTransportError, HttpTransportResponse


def github(*, app: bool = False) -> GitHubPrettyIdentityClient:
    return GitHubPrettyIdentityClient(
        account_id="fixture", token="" if app else "fixture-token",
        app_id="123" if app else "", private_key="fixture-only",
        auth_type="github_app" if app else "github_token",
    )


def gitlab(*, anonymous: bool = False) -> GitLabClient:
    profile = GitLabProfile(
        account_id="fixture", alias="fixture", base_url="https://gitlab.example",
        auth_type="private_token",
    )
    profile.bind_token("fixture-token")
    return GitLabClient(profile, anonymous_only=anonymous)


class ForkContracts(unittest.TestCase):
    def test_github_fork_user_and_organization(self) -> None:
        for destination in ("me", "team"):
            client = github()
            with (
                self.subTest(destination=destination),
                patch.object(client, "_token_identity", return_value={"login": "me"}),
                patch.object(client, "_request", return_value=(202, {
                    "fork": True, "full_name": f"{destination}/copy", "id": 5,
                    "private": False,
                })) as request,
            ):
                result = client.fork_repository("upstream/repo", destination, "copy")
                self.assertIs(result["accepted"], True)
                self.assertIs(result["ready"], False)
                request.assert_called_once()
                self.assertEqual(request.call_args.args,
                                 ("POST", "https://api.github.com/repos/upstream/repo/forks"))
                self.assertEqual(request.call_args.kwargs["token"], "fixture-token")
                self.assertEqual(request.call_args.kwargs["payload"].get("organization"),
                                 destination if destination == "team" else None)

    def test_github_fork_app_checks_source_and_destination(self) -> None:
        client = github(app=True)
        with (
            patch.object(client, "_installation_id", return_value=42) as source,
            patch.object(client, "_creation_owner_installation",
                         return_value=("Organization", 43)) as destination,
            patch.object(client, "_installation_token_for_id",
                         return_value="fixture-installation-token") as token,
            patch.object(client, "_request", return_value=(202, {
                "fork": True, "full_name": "team/copy",
            })) as request,
        ):
            result = client.fork_repository("upstream/repo", "team", "copy")
        self.assertIs(result["accepted"], True)
        source.assert_called_once_with("upstream/repo")
        destination.assert_called_once_with("team", require_all_repositories=True)
        token.assert_called_once_with(42)
        request.assert_called_once()
        self.assertEqual(request.call_args.kwargs["payload"]["organization"], "team")

    def test_github_fork_rejects_selected_only_destination_installation(self) -> None:
        client = github(app=True)
        with (
            patch.object(client, "_installation_id", return_value=42),
            patch.object(client, "_app_jwt", return_value="fixture-jwt"),
            patch.object(client, "_installation_token_for_id") as token,
            patch.object(client, "_request", return_value=(200, {
                "id": 43, "repository_selection": "selected",
                "account": {"login": "team", "type": "User"},
            })) as request,
            self.assertRaisesRegex(GitHubRequestError, "all repositories"),
        ):
            client.fork_repository("upstream/repo", "team", "copy")
        request.assert_called_once()
        self.assertEqual(request.call_args.args[0], "GET")
        token.assert_not_called()

    def test_invalid_fork_does_not_dispatch(self) -> None:
        client = github()
        with patch.object(client, "_request") as request:
            for source, target, name in [
                ("upstream/repo", "upstream", "repo"),
                ("upstream/..", "me", "copy"),
                ("upstream/repo", "bad/namespace", "copy"),
            ]:
                with self.assertRaises(GitHubRequestError):
                    client.fork_repository(source, target, name)
            client.public_only = True
            with self.assertRaises(GitHubRequestError):
                client.fork_repository("upstream/repo", "me", "copy")
            request.assert_not_called()
        gl = gitlab(anonymous=True)
        with patch.object(gl, "request") as request:
            with self.assertRaises(GitLabError):
                gl.fork_repository("upstream/repo", "team", "copy")
            request.assert_not_called()

    def test_github_mismatch_never_retries(self) -> None:
        client = github()
        with (
            patch.object(client, "_token_identity", return_value={"login": "me"}),
            patch.object(client, "_request", return_value=(202, {
                "fork": True, "full_name": "other/copy",
            })) as request,
            self.assertRaisesRegex(GitHubAgentError, "inspect remote state"),
        ):
            client.fork_repository("upstream/repo", "me", "copy")
        request.assert_called_once()

    def test_gitlab_nested_namespace_and_import_status(self) -> None:
        client = gitlab()
        for state in ("scheduled", "finished"):
            with (
                self.subTest(state=state),
                patch.object(client, "request", side_effect=[
                    GitLabResponse(status=200, headers={},
                                   data={"id": 8, "full_path": "team/sub"}),
                    GitLabResponse(status=201, headers={}, data={
                        "id": 10, "path_with_namespace": "team/sub/copy",
                        "visibility": "private", "import_status": state,
                    }),
                ]) as request,
            ):
                result = client.fork_repository("upstream/repo", "team/sub", "copy")
                self.assertEqual(result["ready"], state == "finished")
                self.assertEqual(request.call_args_list[0].args,
                                 ("GET", "/namespaces/team%2Fsub"))
                self.assertEqual(request.call_args_list[1].args,
                                 ("POST", "/projects/upstream%2Frepo/fork"))
                self.assertEqual(request.call_args.kwargs["payload"],
                                 {"namespace_id": 8, "name": "copy", "path": "copy",
                                  "visibility": "private"})

    def test_gitlab_wrong_namespace_or_visibility(self) -> None:
        client = gitlab()
        with (
            patch.object(client, "request", return_value=GitLabResponse(
                status=200, headers={}, data={"id": 8, "full_path": "other"},
            )) as request,
            self.assertRaisesRegex(GitLabError, "did not match"),
        ):
            client.fork_repository("upstream/repo", "team/sub", "copy")
        request.assert_called_once()
        with (
            patch.object(client, "_creation_namespace_id", return_value=8),
            patch.object(client, "request", return_value=GitLabResponse(
                status=201, headers={}, data={
                    "path_with_namespace": "team/sub/copy", "visibility": "public",
                },
            )) as request,
            self.assertRaisesRegex(GitLabError, "inspect remote state"),
        ):
            client.fork_repository("upstream/repo", "team/sub", "copy")
        request.assert_called_once()


class MergeAndBranchContracts(unittest.TestCase):
    def test_github_merge_pins_head_and_only_advises_after_success(self) -> None:
        client = github()
        sha = "a" * 40
        pull = {
            "head": {"repo": {"full_name": "owner/repo"}, "ref": "feature", "sha": sha},
            "base": {"repo": {"full_name": "owner/repo"}, "ref": "main"},
        }
        for merged in (False, True):
            with (
                self.subTest(merged=merged),
                patch.object(
                    client, "assert_required_reviews", return_value={"status": "not_configured"}
                ),
                patch.object(client, "assert_required_checks"),
                patch.object(client, "_repo_request",
                             side_effect=[(200, pull), (200, {"merged": merged})]) as request,
            ):
                result = client.merge_pull_request("owner/repo", 1)
                self.assertEqual(result["merged"], merged)
                self.assertEqual("Merge confirmed." in str(result["branch_cleanup_reminder"]),
                                 merged)
                self.assertEqual(request.call_args.kwargs["payload"]["sha"], sha)
                self.assertEqual([call.args[1] for call in request.call_args_list], ["GET", "PUT"])

    def test_merge_rejects_head_changed_since_required_review(self) -> None:
        client = github()
        pull = {
            "head": {"repo": {"full_name": "owner/repo"}, "ref": "feature", "sha": "b" * 40},
            "base": {"repo": {"full_name": "owner/repo"}, "ref": "main"},
        }
        with (
            patch.object(client, "assert_required_reviews", return_value={"head_sha": "a" * 40}),
            patch.object(client, "_repo_request", return_value=(200, pull)) as request,
            self.assertRaisesRegex(GitHubAgentError, "head changed"),
        ):
            client.merge_pull_request("owner/repo", 1)
        request.assert_called_once()
        self.assertEqual(request.call_args.args[1], "GET")

    def test_merged_request_read_also_reminds_after_asynchronous_merge(self) -> None:
        client = gitlab()
        with patch.object(client, "request", return_value=GitLabResponse(
            status=200, headers={}, data={
                "state": "merged", "source_branch": "feature", "target_branch": "main",
            },
        )):
            result = client.get_merge_request("team/repo", 1)
        self.assertIn("Merge confirmed.", str(result["branch_cleanup_reminder"]))

    def test_gitlab_queued_merge_is_not_confirmed(self) -> None:
        client = gitlab()
        for state in ("opened", "merged", "closed"):
            with (
                self.subTest(state=state),
                patch.object(client, "request", return_value=GitLabResponse(
                    status=200, headers={}, data={
                        "state": state, "source_branch": "feature", "target_branch": "main",
                    },
                )) as request,
            ):
                result = client.merge_merge_request("team/repo", 1)
                self.assertEqual("Merge confirmed." in str(result["branch_cleanup_reminder"]),
                                 state == "merged")
                request.assert_called_once()
                self.assertNotIn("should_remove_source_branch", request.call_args.kwargs["payload"])

    def test_no_implicit_main_master_reservation_and_explicit_override(self) -> None:
        client = github()
        with patch.object(client, "_repo_request", return_value=(200, {"protected": False})):
            for name in ("main", "master", "feature"):
                self.assertTrue(client._branch_policy("owner/repo", name)["mutation_allowed"])
                self.assertEqual(client._assert_branch_mutation_allowed("owner/repo", name), name)
            client.protected_branches = frozenset({"main"})
            with self.assertRaisesRegex(GitHubAgentError, "reserved"):
                client._assert_branch_mutation_allowed("owner/repo", "main")
        with patch.object(client, "_repo_request", return_value=(200, {"protected": True})):
            policy = client._branch_policy("owner/repo", "master")
            self.assertTrue(policy["github_protected"])
            self.assertEqual(policy["provider_authorization"], "enforced_by_github")


class CreationFailureContracts(unittest.TestCase):
    def test_403_with_remaining_quota_preserves_evidence(self) -> None:
        client = github()
        response = HttpTransportResponse(
            status=403, body=b'{"message":"Rate Limit Exceeded"}', will_close=False,
            headers={"X-RateLimit-Remaining": "6848", "X-RateLimit-Resource": "core",
                     "X-GitHub-Request-Id": "ABCD:1234"},
        )
        with (
            patch.object(client, "_token_identity", return_value={"login": "me"}),
            patch.object(client._transport, "request", return_value=response) as request,
            self.assertRaisesRegex(
                GitHubAgentError, "exact cause unconfirmed.*remaining=6848.*request_id=ABCD:1234",
            ),
        ):
            client.create_repository("me", "copy")
        request.assert_called_once()
        self.assertEqual(request.call_args.kwargs["reconnect_retries"], 0)

    def test_creation_transport_error_does_not_replay_post(self) -> None:
        client = github()
        with (
            patch.object(client, "_token_identity", return_value={"login": "me"}),
            patch.object(client._transport, "request",
                         side_effect=HttpTransportError("fixture response lost")) as request,
            self.assertRaises(GitHubAgentError),
        ):
            client.create_repository("me", "copy")
        request.assert_called_once()
        self.assertEqual(request.call_args.kwargs["reconnect_retries"], 0)
        self.assertTrue(request.call_args.kwargs["fresh_connection"])
