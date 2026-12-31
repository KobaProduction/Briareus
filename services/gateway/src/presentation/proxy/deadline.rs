use super::ProxyKind;
use axum::http::Method;
use std::time::Duration;

const PROGRAM_READS: &[&str] = &[
    "program",
    "program/functions",
    "program/function",
    "program/function/comments",
    "program/function/annotation",
];

const PROGRAM_WRITES: &[&str] = &[
    "open",
    "release",
    "program/open",
    "program/save",
    "program/label",
    "program/function/comments",
    "program/function/annotation",
    "program/function/prototype",
    "program/function/variable",
    "program/function/variable/rename",
    "program/function/rename-at",
];

fn worker_timeout(method: &Method, route: &str) -> u64 {
    let (id, action) = route.split_once('/').unwrap_or((route, ""));
    if !id.bytes().all(|b| b.is_ascii_digit()) || id.parse::<u32>().is_err() {
        return 30;
    }
    match (method, action) {
        // Recovery allows 155s for the owner and 180s for optional project reopen.
        (&Method::POST, "recover") => 345,
        (&Method::PUT, "") if route == id => 190,
        (&Method::PUT, "heap") | (&Method::POST, "hard-stop") => 190,
        _ => 30,
    }
}

fn project_timeout(method: &Method, route: &str) -> u64 {
    let (id, action) = route.split_once('/').unwrap_or((route, ""));
    if id.is_empty()
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return 30;
    }
    match *method {
        // Project details perform session, files and open-program reads in sequence.
        Method::GET if route == id => 3 * 180 + 10,
        Method::GET if PROGRAM_READS.contains(&action) => 190,
        Method::POST if PROGRAM_WRITES.contains(&action) => 190,
        _ => 30,
    }
}

pub(super) fn upstream_header_timeout(kind: ProxyKind, method: &Method, path: &str) -> Duration {
    if !matches!(kind, ProxyKind::Api) {
        return Duration::from_secs(30);
    }
    let seconds = if let Some(route) = path.strip_prefix("/api/analysis/projects/") {
        project_timeout(method, route)
    } else if let Some(route) = path.strip_prefix("/api/analysis/workers/") {
        worker_timeout(method, route)
    } else if *method == Method::POST && path == "/api/appium/profiles/verify" {
        300
    } else {
        30
    };
    Duration::from_secs(seconds)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_default_timeout(kind: ProxyKind, method: Method, path: &str) {
        assert_eq!(
            upstream_header_timeout(kind, &method, path),
            Duration::from_secs(30)
        );
    }

    fn assert_non_verification_timeouts() {
        for (kind, method, path) in [
            (ProxyKind::Api, Method::GET, "/api/appium/profiles/verify"),
            (
                ProxyKind::Api,
                Method::POST,
                "/api/appium/profiles/verify-other",
            ),
            (ProxyKind::Api, Method::POST, "/api/appium/profiles"),
            (ProxyKind::Ui, Method::POST, "/api/appium/profiles/verify"),
        ] {
            assert_default_timeout(kind, method, path);
        }
    }

    #[test]
    fn appium_verification_gets_a_bounded_private_timeout_only_on_the_exact_route() {
        assert_eq!(
            upstream_header_timeout(ProxyKind::Api, &Method::POST, "/api/appium/profiles/verify"),
            Duration::from_secs(300),
        );
        assert_non_verification_timeouts();
    }

    #[test]
    fn workbench_deadline_is_scoped_to_the_owner_and_operation() {
        for (method, action) in [
            (Method::GET, "program/function"),
            (Method::GET, "program/functions"),
            (Method::GET, "program/function/annotation"),
            (Method::POST, "program/function/annotation"),
            (Method::POST, "program/save"),
            (Method::POST, "program/function/variable/rename"),
            (Method::POST, "release"),
        ] {
            let path = format!("/api/analysis/projects/ghp_abc/{action}");
            assert_eq!(
                upstream_header_timeout(ProxyKind::Api, &method, &path),
                Duration::from_secs(190)
            );
            assert_default_timeout(ProxyKind::Ui, method, &path);
        }
    }

    #[test]
    fn project_details_allow_three_sequential_hand_calls() {
        let path = "/api/analysis/projects/ghp_abc";
        let timeout = upstream_header_timeout(ProxyKind::Api, &Method::GET, path);
        assert_eq!(timeout, Duration::from_secs(550));
        assert_default_timeout(ProxyKind::Ui, Method::GET, path);
        assert_default_timeout(ProxyKind::Api, Method::POST, path);
    }

    #[test]
    fn unrelated_project_routes_keep_the_default_deadline() {
        for (method, suffix) in [
            (Method::GET, ""),
            (Method::GET, "id/"),
            (Method::GET, "a%2fb"),
            (Method::GET, "id/program/save"),
            (Method::POST, "id/program/functions"),
            (Method::DELETE, "id/program/function/annotation"),
            (Method::POST, "/program/save"),
            (Method::POST, "id/extra/program/save"),
            (Method::GET, "id/program/function/"),
            (Method::GET, "id/statistics"),
        ] {
            let path = format!("/api/analysis/projects/{suffix}");
            assert_default_timeout(ProxyKind::Api, method, &path);
        }
    }

    #[test]
    fn worker_writes_that_flush_pending_changes_allow_a_full_hand_request() {
        for (method, suffix) in [
            (Method::PUT, "1"),
            (Method::PUT, "2/heap"),
            (Method::POST, "3/hard-stop"),
        ] {
            let path = format!("/api/analysis/workers/{suffix}");
            let timeout = upstream_header_timeout(ProxyKind::Api, &method, &path);
            assert_eq!(timeout, Duration::from_secs(190));
            assert_default_timeout(ProxyKind::Api, Method::GET, &path);
            assert_default_timeout(ProxyKind::Ui, method, &path);
        }
    }

    #[test]
    fn malformed_and_unrelated_worker_routes_keep_the_default_deadline() {
        for (method, suffix) in [
            (Method::PUT, "1/"),
            (Method::POST, "1"),
            (Method::PUT, "1/hard-stop"),
            (Method::POST, "1/heap"),
            (Method::PUT, "1/heap/"),
            (Method::POST, "-1/hard-stop"),
            (Method::PUT, "4294967296"),
        ] {
            let path = format!("/api/analysis/workers/{suffix}");
            assert_default_timeout(ProxyKind::Api, method, &path);
        }
    }

    #[test]
    fn only_a_numeric_worker_restart_gets_the_extended_timeout() {
        let path = "/api/analysis/workers/12/recover";
        let timeout = upstream_header_timeout(ProxyKind::Api, &Method::POST, path);
        assert_eq!(timeout, Duration::from_secs(345));
        assert_default_timeout(ProxyKind::Api, Method::GET, path);
        assert_default_timeout(ProxyKind::Ui, Method::POST, path);
        for suffix in [
            "3/start",
            "/recover",
            "bad/recover",
            "0/recover/",
            "0/recover-all",
            "1/2/recover",
            "+1/recover",
        ] {
            let path = format!("/api/analysis/workers/{suffix}");
            assert_default_timeout(ProxyKind::Api, Method::POST, &path);
        }
    }
}
