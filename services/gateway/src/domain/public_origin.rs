//! A validated public origin; the HTTP Host is derived from the same value.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct PublicOrigin {
    url: String,
    host: String,
}

impl PublicOrigin {
    pub(crate) fn parse(value: &str) -> anyhow::Result<Self> {
        let parsed = url::Url::parse(value)?;
        let local = parsed.host_str().is_some_and(|host| {
            matches!(host, "localhost" | "127.0.0.1" | "[::1]") || host.ends_with(".localhost")
        });
        anyhow::ensure!(
            (parsed.scheme() == "https" || (parsed.scheme() == "http" && local))
                && parsed.host().is_some()
                && parsed.username().is_empty()
                && parsed.password().is_none()
                && parsed.query().is_none()
                && parsed.fragment().is_none()
                && parsed.path() == "/"
                && value.is_ascii()
                && value.trim() == value
                && !value.bytes().any(|c| c.is_ascii_whitespace() || c < 32)
                && !value.contains(['*', ',', '%'])
                && !value.trim_end_matches('/').ends_with(':'),
            "Gateway requires one validated HTTPS public origin"
        );
        let without_slash = value.trim_end_matches('/');
        let host = without_slash
            .strip_prefix(&format!("{}://", parsed.scheme()))
            .ok_or_else(|| anyhow::anyhow!("Invalid canonical origin"))?;
        anyhow::ensure!(!host.is_empty(), "Empty canonical public host");
        Ok(Self {
            url: without_slash.to_owned(),
            host: host.to_owned(),
        })
    }
    pub(crate) fn url(&self) -> &str {
        &self.url
    }
    pub(crate) fn host(&self) -> &str {
        &self.host
    }
}

#[cfg(test)]
mod public_origin_tests {
    use super::PublicOrigin;

    #[test]
    fn accepts_only_one_exact_canonical_origin() {
        for (value, host) in [
            ("https://node.example", "node.example"),
            ("https://node.example:8443", "node.example:8443"),
            ("http://localhost:18080", "localhost:18080"),
            ("http://127.0.0.1:18080", "127.0.0.1:18080"),
        ] {
            assert_eq!(
                {
                    let origin = PublicOrigin::parse(value).unwrap();
                    (origin.url().to_owned(), origin.host().to_owned())
                },
                (value.into(), host.into())
            );
        }
        for value in [
            "http://node.example",
            "https://node.example/path",
            "https://user:pass@node.example",
            "https://node.example?query=yes",
            "https://node.example#fragment",
            "https://*.example",
            "https://node.example:invalid-port",
            "https://node.example:",
            "https://node.example,https://attacker.example",
            "",
        ] {
            assert!(PublicOrigin::parse(value).is_err(), "{value}");
        }
    }
}
