use sha2::{Digest, Sha256};
use std::{fs, path::Path};
fn hash_source(root: &Path, path: &Path, hash: &mut Sha256) {
    hash.update(
        path.strip_prefix(root)
            .unwrap()
            .to_string_lossy()
            .as_bytes(),
    );
    hash.update([0]);
    hash.update(fs::read(path).unwrap());
    hash.update([0]);
}

fn fingerprinted(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|extension| extension.to_str()),
        Some("rs" | "json" | "md")
    )
}

fn sources(root: &Path, dir: &Path, hash: &mut Sha256) {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .expect("source directory")
        .map(|entry| entry.expect("source entry").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            sources(root, &path, hash);
        } else if fingerprinted(&path) {
            hash_source(root, &path, hash);
        }
    }
}
fn main() {
    println!("cargo:rerun-if-changed=src");
    let mut hash = Sha256::new();
    sources(Path::new("src"), Path::new("src"), &mut hash);
    println!(
        "cargo:rustc-env=SERVER_FINGERPRINT=src-{}",
        &format!("{:x}", hash.finalize())[..12]
    );
}
