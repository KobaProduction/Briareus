//! Safe in-memory tar.gz ingestion. The one top-level GitHub archive root is
//! stripped exactly once; nonregular entries never become imported content.
use super::*;
use flate2::read::GzDecoder;
use std::io::{Cursor, Read};

#[derive(Default)]
struct ArchiveTree {
    root: Option<String>,
    entry_count: usize,
    files: BTreeMap<String, Vec<u8>>,
}

impl ArchiveTree {
    fn record_path(&mut self, path: &str) -> Result<String> {
        relative_path(path)?;
        let (root, relative) = path.split_once('/').unwrap_or((path, ""));
        match self.root.as_deref() {
            Some(existing) if existing != root => return Err(SkillError::InvalidSource),
            None => self.root = Some(root.to_owned()),
            _ => {}
        }
        Ok(relative.to_owned())
    }

    fn import_entry<R: Read>(&mut self, entry: &mut tar::Entry<'_, R>) -> Result<()> {
        let kind = entry.header().entry_type();
        if kind.is_pax_global_extensions() {
            return Ok(());
        }
        self.entry_count += 1;
        if self.entry_count > MAX_FILES {
            return Err(SkillError::Limit);
        }
        let path = std::str::from_utf8(&entry.path_bytes())
            .map_err(|_| SkillError::InvalidSource)?
            .trim_end_matches('/')
            .to_owned();
        let relative = self.record_path(&path)?;
        if kind.is_dir() {
            return Ok(());
        }
        self.import_file(entry, kind, relative)
    }

    fn import_file<R: Read>(
        &mut self,
        entry: &mut tar::Entry<'_, R>,
        kind: tar::EntryType,
        path: String,
    ) -> Result<()> {
        if !kind.is_file() || path.is_empty() {
            return Err(SkillError::InvalidSource);
        }
        if entry.size() > MAX_FILE_BYTES as u64 {
            return Err(SkillError::Limit);
        }
        let mut bytes = Vec::new();
        entry
            .read_to_end(&mut bytes)
            .map_err(|_| SkillError::Manifest)?;
        if bytes.len() > MAX_FILE_BYTES || self.files.insert(path, bytes).is_some() {
            return Err(SkillError::Manifest);
        }
        Ok(())
    }
}

fn decompressed_archive(compressed: &[u8]) -> Result<Vec<u8>> {
    if compressed.len() > MAX_COMPRESSED {
        return Err(SkillError::Limit);
    }
    let mut bytes = Vec::new();
    GzDecoder::new(compressed)
        .take(MAX_ARCHIVE_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| SkillError::Manifest)?;
    if bytes.len() > MAX_ARCHIVE_BYTES {
        return Err(SkillError::Limit);
    }
    Ok(bytes)
}

pub(super) fn archive_files(compressed: &[u8]) -> Result<BTreeMap<String, Vec<u8>>> {
    let raw = decompressed_archive(compressed)?;
    let mut tar = tar::Archive::new(Cursor::new(raw));
    let mut tree = ArchiveTree::default();
    for entry in tar.entries().map_err(|_| SkillError::Manifest)? {
        tree.import_entry(&mut entry.map_err(|_| SkillError::Manifest)?)?;
    }
    Ok(tree.files)
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::io::Write;

    fn archive_entry(builder: &mut tar::Builder<Vec<u8>>, name: &str, data: &[u8]) {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, name, data).unwrap();
    }

    fn compressed_fixture(paths: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, data) in paths {
            archive_entry(&mut builder, path, data);
        }
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&builder.into_inner().unwrap()).unwrap();
        encoder.finish().unwrap()
    }

    #[test]
    fn importer_strips_one_archive_prefix_without_disk_extraction() {
        let bytes = compressed_fixture(&[
            ("snapshot-abc/one.txt", b"first"),
            ("snapshot-abc/nested/two.txt", b"second"),
        ]);
        let files = archive_files(&bytes).unwrap();
        assert_eq!(files["one.txt"], b"first");
        assert_eq!(files["nested/two.txt"], b"second");
    }

    #[test]
    fn mixed_archive_roots_and_duplicate_files_are_rejected() {
        let mixed = compressed_fixture(&[
            ("snapshot-a/one.txt", b"one"),
            ("snapshot-b/one.txt", b"two"),
        ]);
        assert_eq!(archive_files(&mixed), Err(SkillError::InvalidSource));
        let duplicates = compressed_fixture(&[
            ("snapshot-a/same.txt", b"one"),
            ("snapshot-a/same.txt", b"two"),
        ]);
        assert_eq!(archive_files(&duplicates), Err(SkillError::Manifest));
    }
}
