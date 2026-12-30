#[derive(Clone, Copy, Debug)]
pub(super) enum Exclusion {
    Name(&'static str),
    Prefix(&'static str),
    Suffix(&'static str),
    DirectorySuffix(&'static str),
    Directory(&'static str),
    PythonBytecode,
}
impl Exclusion {
    fn glob(&self) -> String {
        match self {
            Self::Name(s) | Self::Directory(s) => s.to_string(),
            Self::Prefix(s) => format!("{s}*"),
            Self::Suffix(s) | Self::DirectorySuffix(s) => format!("*{s}"),
            Self::PythonBytecode => "*.py[cod]".into(),
        }
    }

    pub(super) fn lines(&self) -> Vec<String> {
        // Coolify v4.7.12 consumes the slash following **, so use a literal slash class.
        let base = format!("!**[/]{}", self.glob());
        let nested = format!("{base}/**");
        if matches!(self, Self::Directory(_) | Self::DirectorySuffix(_)) {
            vec![nested]
        } else {
            vec![base, nested]
        }
    }

    pub(super) fn hits(&self, path: &str) -> bool {
        let mut parts = path.split('/').peekable();
        while let Some(part) = parts.next() {
            if self.matches_part(part, parts.peek().is_some()) {
                return true;
            }
        }
        false
    }

    fn matches_part(&self, part: &str, has_child: bool) -> bool {
        match self {
            Self::Name(s) => part == *s,
            Self::Prefix(s) => part.starts_with(s),
            Self::Suffix(s) => part.ends_with(s),
            Self::DirectorySuffix(s) => has_child && part.ends_with(s),
            Self::Directory(s) => has_child && part == *s,
            Self::PythonBytecode => [".pyc", ".pyo", ".pyd"].iter().any(|s| part.ends_with(s)),
        }
    }
}

pub(super) fn drop_patterns(python: bool) -> Vec<Exclusion> {
    use Exclusion::{Directory, Name, Prefix, PythonBytecode, Suffix};
    let mut list = vec![
        Name(".env"),
        Prefix(".env."),
        Suffix(".pem"),
        Suffix(".key"),
        Directory("secrets"),
        Directory("target"),
    ];
    if python {
        list.extend([Name("__pycache__"), PythonBytecode]);
    }
    list
}

pub(super) const RUST_TESTS: &[&str] = &[
    "**/tests/**",
    "**/tests.rs",
    "**/*_tests.rs",
    "**/*_tests/**",
    "**/acceptance.rs",
    "**/acceptance/**",
];

pub(super) fn production_patterns(python: bool) -> Vec<Exclusion> {
    use Exclusion::{Directory, Name, Suffix};
    let mut list = drop_patterns(python);
    list.extend([
        Directory("tests"),
        Name("tests.rs"),
        Suffix("_tests.rs"),
        Exclusion::DirectorySuffix("_tests"),
        Name("acceptance.rs"),
        Directory("acceptance"),
    ]);
    list
}

#[cfg(test)]
mod tests {
    use super::super::{EXCLUDES, IgnorePolicy, exclusion_policy};
    use super::*;

    fn model(tail: &[&str]) -> String {
        format!("**\n!src/**\n{}\n{}", EXCLUDES.join("\n"), tail.join("\n"))
    }

    #[test]
    fn production_requires_an_exact_terminal_exclusion_set() {
        let expected = IgnorePolicy {
            python: false,
            tests: true,
        };
        assert_eq!(exclusion_policy(&model(RUST_TESTS)), Some(expected));
        assert!(!exclusion_policy(&model(&[])).unwrap().tests);
        for drift in [
            &RUST_TESTS[..2],
            &["**/tests/**", "**/*_tests.rs", "**/tests.rs"],
            &[
                "**/tests/**",
                "**/tests.rs",
                "**/*_tests.rs",
                "!src/tests.rs",
            ],
        ] {
            assert_eq!(exclusion_policy(&model(drift)), None);
        }
    }

    #[test]
    fn rust_test_filters_are_exact_and_match_docker_patterns() {
        let filters = production_patterns(false);
        let actual: Vec<_> = filters
            .iter()
            .skip(drop_patterns(false).len())
            .flat_map(Exclusion::lines)
            .collect();
        let expected = [
            "!**[/]tests/**",
            "!**[/]tests.rs",
            "!**[/]tests.rs/**",
            "!**[/]*_tests.rs",
            "!**[/]*_tests.rs/**",
            "!**[/]*_tests/**",
            "!**[/]acceptance.rs",
            "!**[/]acceptance.rs/**",
            "!**[/]acceptance/**",
        ];
        assert_eq!(actual, expected);
    }
}
