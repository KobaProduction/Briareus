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

fn names(owners: &[PathBuf]) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::new();
    for path in owners {
        let model = read(path).with_context(|| format!("Parse {}", path.display()))?;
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

fn owner_document_failures(root: &Path, owners: &[PathBuf]) -> Result<Vec<String>> {
    let mut failures = Vec::new();
    for path in owners {
        let directory = path
            .parent()
            .context("Deployment owner Compose path has no directory")?;
        if !directory.join("README.md").is_file() {
            failures.push(format!(
                "missing service owner README: {}",
                directory.strip_prefix(root).unwrap_or(directory).display()
            ));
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
    let owners = owner_directories(root)?;
    let names = names(&owners)?;
    let hands = names
        .iter()
        .filter(|name| !CORE.contains(&name.as_str()))
        .count();
    if CORE.iter().any(|name| !names.contains(*name)) {
        failures.push("Missing core deployment directory".to_string());
    }
    failures.extend(owner_document_failures(root, &owners)?);
    if !failures.is_empty() {
        bail!("DOCUMENTATION ERROR:\n{}", failures.join("\n"));
    }
    println!(
        "Documentation OK: all relative Markdown links resolve; {} source resources, {} core services and {} Hand owner documents verified.",
        names.len(),
        CORE.len(),
        hands
    );
    Ok(())
}

pub fn validate_locks(root: &Path) -> Result<()> {
    let mut native = 0;
    for path in owner_directories(root)? {
        let dir = path.parent().context("Compose owner has no directory")?;
        let relative = dir.strip_prefix(root).unwrap_or(dir).display();
        ensure!(
            !dir.join("pyproject.toml").exists() && !dir.join("uv.lock").exists(),
            "Python packaging is forbidden for Briareus service owner {relative}"
        );
        if dir.join("Cargo.toml").is_file() {
            ensure!(
                dir.join("Cargo.lock").is_file(),
                "Missing owned Rust manifest/lock: {relative}"
            );
            native += 1;
        }
    }
    ensure!(native > 0, "No native Rust service owners found");
    println!("Verified {native} native service-owned Cargo locks");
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
    fn native_lock_is_required_and_python_owners_are_rejected() {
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
        assert!(validate_locks(root).is_err());
        fs::write(service.join("Cargo.lock"), "").unwrap();
        validate_locks(root).unwrap();
        fs::write(service.join("pyproject.toml"), "[project]\nname='test'\n").unwrap();
        fs::write(service.join("uv.lock"), "").unwrap();
        assert!(validate_locks(root).is_err());
    }

    #[test]
    fn hand_owner_docs_are_discovered_without_a_static_hand_index_or_count() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        for name in ["alpha", "beta"] {
            let owner = root.join("services/hands").join(name);
            fs::create_dir_all(&owner).unwrap();
            fs::write(
                owner.join("docker-compose.yaml"),
                format!("services:\n  {name}-mcp-hand: {{}}\n"),
            )
            .unwrap();
            fs::write(owner.join("README.md"), format!("# {name} owner\n")).unwrap();
        }

        let owners = owner_directories(root).unwrap();
        assert_eq!(names(&owners).unwrap().len(), 2);
        assert!(owner_document_failures(root, &owners).unwrap().is_empty());

        fs::remove_file(root.join("services/hands/beta/README.md")).unwrap();
        assert_eq!(
            owner_document_failures(root, &owners).unwrap(),
            vec!["missing service owner README: services/hands/beta"]
        );
    }
}
