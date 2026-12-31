use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

const SHARED_INPUTS: &[&str] = &[
    "git/src",
    "git/Cargo.toml",
    "git/owner_build.rs",
    "hand-required/hand-core/src",
    "hand-required/hand-core/Cargo.toml",
    "hand-required/mcp-runtime/src",
    "hand-required/mcp-runtime/Cargo.toml",
    "hand-required/service-discovery/src",
    "hand-required/service-discovery/Cargo.toml",
    "telemetry/src",
    "telemetry/Cargo.toml",
    "provider-accounts/src",
    "provider-accounts/Cargo.toml",
    "contracts/guidance/src",
    "contracts/guidance/Cargo.toml",
];

fn files(root: &Path, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(root).expect("owned source directory") {
        let entry = entry.expect("owned source entry");
        let path = entry.path();
        if entry.file_type().expect("source entry type").is_dir() {
            files(&path, out);
        } else if matches!(
            path.extension().and_then(|v| v.to_str()),
            Some("rs" | "md" | "json" | "toml" | "lock")
        ) {
            out.push(path);
        }
    }
}

fn digest_file(hash: &mut Sha256, root: &Path, path: &Path) {
    hash.update(
        path.strip_prefix(root)
            .unwrap_or(path)
            .to_string_lossy()
            .as_bytes(),
    );
    hash.update([0]);
    hash.update(fs::read(path).expect("owned source file"));
    hash.update([0]);
}

fn digest_root(hash: &mut Sha256, root: &Path) {
    println!("cargo:rerun-if-changed={}", root.display());
    let mut paths = Vec::new();
    if root.is_dir() {
        files(root, &mut paths);
    } else {
        paths.push(root.into());
    }
    paths.sort();
    for path in paths {
        digest_file(hash, root, &path);
    }
}

fn main() {
    let owner = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let shared = owner.join("../../../../shared");
    let mut hash = Sha256::new();
    for path in ["src", "Cargo.toml", "Cargo.lock", "build.rs"] {
        digest_root(&mut hash, &owner.join(path));
    }
    for path in SHARED_INPUTS {
        digest_root(&mut hash, &shared.join(path));
    }
    print_digest(hash);
}

fn print_digest(hash: Sha256) {
    let value = hash
        .finalize()
        .iter()
        .map(|v| format!("{v:02x}"))
        .collect::<String>();
    println!(
        "cargo:rustc-env=BRIAREUS_SOURCE_VERSION=src-{}",
        &value[..12]
    );
}
