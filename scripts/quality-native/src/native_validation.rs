//! Native V1 documentation and dependency lock validation.
//! Reuse the production Compose owner discovery, never a parallel registry.
use anyhow::{Context, Result, bail, ensure};
use briareus_compose::{owner_paths, read};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

const CORE: &[&str] = &[
    "control-panel-ui",
    "control-panel-api",
    "gateway",
    "dependencies",
];
const EXPECTED_HANDS: usize = 14;
const REQUIRED_DOCS: &[&str] = &[
    "AGENTS.md",
    "README.md",
    "docs/README.md",
    "docs/core/README.md",
    "docs/core/runtime.md",
    "docs/services/README.md",
    "docs/hands/README.md",
    "docs/operations/README.md",
];

fn owner_directories(root: &Path) -> Result<Vec<PathBuf>> {
    owner_paths(&root.join("services"))
}

fn names(root: &Path) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for path in owner_directories(root)? {
        let model = read(&path).with_context(|| format!("Parse {}", path.display()))?;
        let services = model["services"]
            .as_object()
            .context("Deployment owner must contain service mappings")?;
        ensure!(
            !services.is_empty(),
            "Empty deployment owner: {}",
            path.display()
        );
        let name = if services.len() == 1 {
            let key = services.keys().next().expect("checked non-empty");
            key.strip_suffix("-mcp-hand").unwrap_or(key).to_owned()
        } else {
            path.parent()
                .and_then(Path::file_name)
                .context("Deployment owner has no directory")?
                .to_string_lossy()
                .to_string()
        };
        ensure!(
            name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
                && name
                    .bytes()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-'),
            "Invalid deployment service name {name}"
        );
        ensure!(
            names.insert(name.clone()),
            "Duplicate deployment owner {name}"
        );
    }
    ensure!(!names.is_empty(), "No source deployment owners discovered");
    Ok(names)
}

fn markdown_links(line: &str) -> Vec<&str> {
    let mut links = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find("](") else {
            break;
        };
        if close == 0 || rest[..close].contains(']') {
            rest = &rest[close + 2..];
            continue;
        }
        rest = &rest[close + 2..];
        let Some(end) = rest.find(')') else {
            break;
        };
        links.push(&rest[..end]);
        rest = &rest[end + 1..];
    }
    links
}

pub(crate) fn decode_percent(value: &str) -> String {
    let mut decoded = Vec::with_capacity(value.len());
    let bytes = value.as_bytes();
    let mut offset = 0;
    while offset < bytes.len() {
        if bytes[offset] == b'%'
            && offset + 2 < bytes.len()
            && let (Some(a), Some(b)) = (
                (bytes[offset + 1] as char).to_digit(16),
                (bytes[offset + 2] as char).to_digit(16),
            )
        {
            decoded.push(((a << 4) + b) as u8);
            offset += 3;
        } else {
            decoded.push(bytes[offset]);
            offset += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn broken_links(root: &Path, doc: &Path) -> Result<Vec<String>> {
    let content = fs::read_to_string(doc).with_context(|| format!("Read {}", doc.display()))?;
    let mut failures = Vec::new();
    let mut fenced = false;
    for (index, line) in content.lines().enumerate() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("\u{60}\u{60}\u{60}") || trimmed.starts_with("~~~") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        for raw in markdown_links(line) {
            let raw = raw.split(' ').next().unwrap_or("").trim_matches(['<', '>']);
            if raw.is_empty()
                || ["#", "/", "https:", "http:", "mailto:", "data:"]
                    .iter()
                    .any(|prefix| raw.starts_with(prefix))
            {
                continue;
            }
            let target = decode_percent(raw.split('#').next().unwrap_or(""));
            if !target.is_empty()
                && !doc
                    .parent()
                    .expect("document has a directory")
                    .join(target)
                    .exists()
            {
                failures.push(format!(
                    "{}:{}: missing {raw}",
                    doc.strip_prefix(root).unwrap_or(doc).display(),
                    index + 1
                ));
            }
        }
    }
    Ok(failures)
}

pub fn check_docs(root: &Path) -> Result<()> {
    let mut failures = Vec::new();
    for relative in REQUIRED_DOCS {
        if !root.join(relative).is_file() {
            failures.push(format!("missing required entrypoint: {relative}"));
        }
    }
    let docs = crate::git(
        root,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
            "--",
            "*.md",
        ],
    )?;
    for candidate in docs
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
    {
        let relative = std::str::from_utf8(candidate)?;
        let path = root.join(relative);
        if path.is_file() {
            failures.extend(broken_links(root, &path)?);
        }
    }
    let names = names(root)?;
    let hands: BTreeSet<_> = names
        .iter()
        .filter(|name| !CORE.contains(&name.as_str()))
        .collect();
    if CORE.iter().any(|name| !names.contains(*name)) {
        failures.push("Missing core deployment directory".to_string());
    }
    if names.len() != CORE.len() + EXPECTED_HANDS || hands.len() != EXPECTED_HANDS {
        failures.push(format!(
            "deployment count changed to {} resources/{} Hands; update the owner documentation and deployment contract",
            names.len(), hands.len()
        ));
    }
    let owner_index = fs::read_to_string(root.join("docs/hands/README.md"))?;
    let documented: BTreeSet<&str> = owner_index
        .split('\u{60}')
        .enumerate()
        .filter_map(|(i, part)| if i % 2 == 1 { Some(part) } else { None })
        .collect();
    for hand in hands {
        if !documented.contains(hand.as_str()) {
            failures.push(format!("docs/hands/README.md: missing Hand {hand}"));
        }
    }
    if !failures.is_empty() {
        bail!("DOCUMENTATION ERROR:\n{}", failures.join("\n"));
    }
    println!(
        "Documentation OK: all relative Markdown links resolve; {} source resources, {} core services and {} documented Hands.",
        names.len(),
        CORE.len(),
        EXPECTED_HANDS
    );
    Ok(())
}

pub fn validate_locks(root: &Path, project: Option<&Path>) -> Result<()> {
    let mut python = Vec::new();
    for path in owner_directories(root)? {
        let dir = path.parent().context("Compose owner has no directory")?;
        if dir.join("Cargo.toml").is_file() {
            ensure!(
                dir.join("Cargo.lock").is_file(),
                "Missing owned manifest/lock: {}",
                dir.strip_prefix(root).unwrap_or(dir).display()
            );
        } else if dir.join("pyproject.toml").is_file() {
            ensure!(
                dir.join("uv.lock").is_file(),
                "Missing owned manifest/lock: {}",
                dir.strip_prefix(root).unwrap_or(dir).display()
            );
            python.push(dir.canonicalize()?);
        }
    }
    if let Some(selected) = project {
        let requested = root.join(selected).canonicalize()?;
        ensure!(
            python.contains(&requested),
            "Selected project must belong to an owned Python image"
        );
        let status = std::process::Command::new("uv")
            .args(["lock", "--check", "--offline"])
            .current_dir(&requested)
            .status()?;
        ensure!(
            status.success(),
            "Frozen project lock does not match manifest"
        );
    }
    println!(
        "Verified {} service-owned Python dependency locks",
        python.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn inline_links_skip_fenced_code_and_external_origins() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        fs::write(root.join("a b.md"), "").unwrap();
        let doc = root.join("README.md");
        fs::write(
            &doc,
            "[local](a%20b.md#anchor) [web](https://example.test/a)\n\
             \u{60}\u{60}\u{60}md\n[ignored](missing.md)\n\u{60}\u{60}\u{60}\n\
             [broken](deleted.md) [mail](mailto:a@example.test)\n",
        )
        .unwrap();
        assert_eq!(
            broken_links(root, &doc).unwrap(),
            vec!["README.md:5: missing deleted.md"]
        );
        assert_eq!(decode_percent("a%20b.md"), "a b.md");
        assert_eq!(markdown_links("[x](a.md) [y](b.md)"), ["a.md", "b.md"]);
    }

    #[test]
    fn owned_lock_is_required_and_existing_python_lock_can_be_inspected() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let service = root.join("services/hands/test");
        fs::create_dir_all(&service).unwrap();
        fs::write(
            service.join("docker-compose.yaml"),
            "services:\n  test-mcp-hand: {}\n",
        )
        .unwrap();
        fs::write(
            service.join("Cargo.toml"),
            "[package]\nname=\"test\"\nversion=\"1.0.0\"\n",
        )
        .unwrap();
        assert!(validate_locks(root, None).is_err());
        fs::write(service.join("Cargo.lock"), "").unwrap();
        validate_locks(root, None).unwrap();
        fs::remove_file(service.join("Cargo.toml")).unwrap();
        fs::write(service.join("pyproject.toml"), "[project]\nname='test'\n").unwrap();
        fs::write(service.join("uv.lock"), "").unwrap();
        validate_locks(root, None).unwrap();
        assert!(validate_locks(root, Some(Path::new("services/hands/test"))).is_err());
    }
}
