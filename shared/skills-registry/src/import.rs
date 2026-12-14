//! Import bounded GitHub-authored skills without disk extraction or execution.
//! The importer admits only a pinned commit, regular archive files and one
//! internally consistent local-plugin marketplace.
use super::*;

mod archive;
mod frontmatter;
mod github;
mod package;
pub(super) use frontmatter::parse_skill;
pub use github::fetch_github_archive;
pub(super) use github::{fetch_github_head, fetch_github_head_ref};

const MAX_COMPRESSED: usize = 16 * 1024 * 1024;

fn validate_pinned_source(source: &SourceSpec, commit: &str) -> Result<()> {
    source.validate()?;
    if source.kind != SourceKind::Github || !git_commit(commit) {
        return Err(SkillError::InvalidSource);
    }
    Ok(())
}

/// Trusted transport provides a pinned source archive; reject unsafe paths and
/// types without writing any files. Archive root is stripped exactly once.
pub fn import_archive(source: SourceSpec, commit: String, compressed: &[u8]) -> Result<Snapshot> {
    validate_pinned_source(&source, &commit)?;
    import_files(source, commit, archive::archive_files(compressed)?)
}

/// A validated regular-file tree is the same input for fixtures and archives.
pub fn import_files(
    source: SourceSpec,
    commit: String,
    files: BTreeMap<String, Vec<u8>>,
) -> Result<Snapshot> {
    validate_pinned_source(&source, &commit)?;
    package::validate_file_tree(&files)?;
    let packages = package::import_packages(&source, &files)?;
    Ok(Snapshot {
        source,
        commit: Some(commit),
        packages,
    })
}
