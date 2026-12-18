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
        let name = deployment_name(path)?;
        ensure!(valid_name(&name), "Invalid deployment service name {name}");
        ensure!(
            names.insert(name.clone()),
            "Duplicate deployment owner {name}"
        );
    }
    ensure!(!names.is_empty(), "No source deployment owners discovered");
    Ok(names)
}

fn valid_name(name: &str) -> bool {
    name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && name
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
}

fn deployment_name(path: &Path) -> Result<String> {
    let model = read(path).with_context(|| format!("Parse {}", path.display()))?;
    let services = model["services"]
        .as_object()
        .context("Deployment owner must contain service mappings")?;
    ensure!(
        !services.is_empty(),
        "Empty deployment owner: {}",
        path.display()
    );
    if services.len() == 1 {
        let key = services.keys().next().expect("checked non-empty");
        return Ok(key.strip_suffix("-mcp-hand").unwrap_or(key).to_owned());
    }
    deployment_directory_name(path)
}

fn deployment_directory_name(path: &Path) -> Result<String> {
    Ok(path
        .parent()
        .and_then(Path::file_name)
        .context("Deployment owner has no directory")?
        .to_string_lossy()
        .to_string())
}

fn markdown_links(line: &str) -> Vec<&str> {
    let mut links = Vec::new();
    let mut rest = line;
    while let Some(open) = rest.find('[') {
        rest = &rest[open + 1..];
        let Some(close) = rest.find("](") else { break };
        if close == 0 || rest[..close].contains(']') {
            rest = &rest[close + 2..];
            continue;
        }
        rest = &rest[close + 2..];
        let Some(end) = rest.find(')') else { break };
        links.push(&rest[..end]);
        rest = &rest[end + 1..];
    }
    links
}

pub(crate) fn decode_percent(value: &str) -> String {
    let mut decoded = Vec::with_capacity(value.len());
    let bytes = value.as_bytes();
    let mut offset = 0;
    while let Some(&byte) = bytes.get(offset) {
        if let Some(escaped) = percent_byte(&bytes[offset..]) {
            decoded.push(escaped);
            offset += 3;
        } else {
            decoded.push(byte);
            offset += 1;
        }
    }
    String::from_utf8_lossy(&decoded).into_owned()
}

fn percent_byte(bytes: &[u8]) -> Option<u8> {
    let [b'%', a, b, ..] = bytes else { return None };
    let a = (*a as char).to_digit(16)?;
    let b = (*b as char).to_digit(16)?;
    Some(((a << 4) + b) as u8)
}

fn broken_links(root: &Path, doc: &Path) -> Result<Vec<String>> {
    let content = fs::read_to_string(doc).with_context(|| format!("Read {}", doc.display()))?;
    let mut failures = Vec::new();
    for (index, line) in prose_lines(&content) {
        failures.extend(markdown_links(line).into_iter().filter_map(|raw| {
            let raw = raw.split(' ').next().unwrap_or("").trim_matches(['<', '>']);
            broken_target(doc, raw).then(|| {
                format!(
                    "{}:{}: missing {raw}",
                    doc.strip_prefix(root).unwrap_or(doc).display(),
                    index + 1
                )
            })
        }));
    }
    Ok(failures)
}

fn prose_lines(content: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut fenced = false;
    content.lines().enumerate().filter(move |(_, line)| {
        let trimmed = line.trim_start();
        if trimmed.starts_with("\u{60}\u{60}\u{60}") || trimmed.starts_with("~~~") {
            fenced = !fenced;
            return false;
        }
        !fenced
    })
}

fn broken_target(doc: &Path, raw: &str) -> bool {
    let ignored = ["#", "/", "https:", "http:", "mailto:", "data:"];
    if raw.is_empty() || ignored.iter().any(|prefix| raw.starts_with(prefix)) {
        return false;
    }
    let target = decode_percent(raw.split('#').next().unwrap_or(""));
    !target.is_empty()
        && !doc
            .parent()
            .expect("document has a directory")
            .join(target)
            .exists()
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

fn markdown_paths(root: &Path) -> Result<Vec<u8>> {
    crate::git(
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
    )
}

fn check_links(root: &Path) -> Result<Vec<String>> {
    let docs = markdown_paths(root)?;
    let mut failures = Vec::new();
    for relative in docs
        .split(|byte| *byte == 0)
        .filter(|path| !path.is_empty())
    {
        let path = root.join(std::str::from_utf8(relative)?);
        if path.is_file() {
            failures.extend(broken_links(root, &path)?);
        }
    }
    Ok(failures)
}

fn entrypoint_failures(root: &Path) -> Vec<String> {
    REQUIRED_DOCS
        .iter()
        .filter(|relative| !root.join(relative).is_file())
        .map(|relative| format!("missing required entrypoint: {relative}"))
        .collect()
}

pub fn check_docs(root: &Path) -> Result<()> {
    let mut failures = entrypoint_failures(root);
    failures.extend(check_links(root)?);
    let owners = owner_directories(root)?;
    let names = names(&owners)?;
    if CORE.iter().any(|name| !names.contains(*name)) {
        failures.push("Missing core deployment directory".to_string());
    }
    failures.extend(owner_document_failures(root, &owners)?);
    if !failures.is_empty() {
        bail!("DOCUMENTATION ERROR:\n{}", failures.join("\n"));
    }
    report_docs(&names);
    Ok(())
}

fn report_docs(names: &BTreeSet<String>) {
    let hands = names
        .iter()
        .filter(|name| !CORE.contains(&name.as_str()))
        .count();
    println!(
        "Documentation OK: all relative Markdown links resolve; {} source resources, {} core services and {} Hand owner documents verified.",
        names.len(),
        CORE.len(),
        hands
    );
}

pub fn validate_locks(root: &Path) -> Result<()> {
    let mut native = 0;
    for path in owner_directories(root)? {
        native += usize::from(native_lock_present(root, &path)?);
    }
    ensure!(native > 0, "No native Rust service owners found");
    println!("Verified {native} native service-owned Cargo locks");
    Ok(())
}

fn native_lock_present(root: &Path, path: &Path) -> Result<bool> {
    let dir = path.parent().context("Compose owner has no directory")?;
    let relative = dir.strip_prefix(root).unwrap_or(dir).display();
    ensure!(
        !dir.join("pyproject.toml").exists() && !dir.join("uv.lock").exists(),
        "Python packaging is forbidden for Briareus service owner {relative}"
    );
    let native = dir.join("Cargo.toml").is_file();
    ensure!(
        !native || dir.join("Cargo.lock").is_file(),
        "Missing owned Rust manifest/lock: {relative}"
    );
    Ok(native)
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

    fn write_owner(dir: &Path, name: &str) {
        fs::create_dir_all(dir).unwrap();
        fs::write(
            dir.join("docker-compose.yaml"),
            format!("services:\n  {name}-mcp-hand: {{}}\n"),
        )
        .unwrap();
    }

    #[test]
    fn native_lock_is_required_and_python_owners_are_rejected() {
        let dir = TempDir::new().unwrap();
        let root = dir.path();
        let service = root.join("services/hands/test");
        write_owner(&service, "test");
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
            write_owner(&owner, name);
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
