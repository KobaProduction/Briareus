use super::ProxyKind;
use axum::http::Method;
use std::time::Duration;

fn restart_path(path: &str) -> bool {
    path.strip_prefix("/api/analysis/workers/")
        .and_then(|suffix| suffix.strip_suffix("/recover"))
        .is_some_and(|id| {
            !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && id.parse::<u32>().is_ok()
        })
}

pub(super) fn upstream_header_timeout(kind: ProxyKind, method: &Method, path: &str) -> Duration {
    if !matches!(kind, ProxyKind::Api) || *method != Method::POST {
        return Duration::from_secs(30);
    }
    match path {
        "/api/appium/profiles/verify" => Duration::from_secs(300),
        // The Hand may need a 60s flush and 30s to verify the replacement JVM.
        path if restart_path(path) => Duration::from_secs(100),
        _ => Duration::from_secs(30),
    }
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
    fn only_a_numeric_worker_restart_gets_the_extended_timeout() {
        let path = "/api/analysis/workers/12/recover";
        let timeout = upstream_header_timeout(ProxyKind::Api, &Method::POST, path);
        assert_eq!(timeout, Duration::from_secs(100));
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
