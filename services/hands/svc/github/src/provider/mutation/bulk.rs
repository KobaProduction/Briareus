use super::*;

fn atomic_blob_payload(change: &AtomicChange) -> Result<Value, HandError> {
    if let Some(encoded) = change.content_base64.as_deref() {
        encode_content(encoded, FileEncoding::Base64)?;
        Ok(json!({"content":encoded,"encoding":"base64"}))
    } else {
        Ok(json!({"content":change.content,"encoding":"utf-8"}))
    }
}

impl Api<'_> {
    async fn pinned_source(
        &self,
        reference: &str,
        cache: &mut BTreeMap<String, String>,
    ) -> Result<String, HandError> {
        if let Some(sha) = cache.get(reference) {
            return Ok(sha.clone());
        }
        let sha = self.commit_sha(reference).await?;
        cache.insert(reference.into(), sha.clone());
        Ok(sha)
    }

    async fn copied_blob(
        &self,
        change: &AtomicChange,
        cache: &mut BTreeMap<String, String>,
    ) -> Result<Value, HandError> {
        let path = file_path(
            change
                .source_path
                .as_deref()
                .ok_or(HandError::InvalidResponse)?,
        )?;
        let reference = change.source_ref.as_deref().unwrap_or_default().trim();
        let pinned = self.pinned_source(reference, cache).await?;
        let source = self.contents(&path, &pinned).await?;
        if source["type"] != "file" {
            return Err(invalid("copy source is not a regular file"));
        }
        Ok(json!(required_sha(&source["sha"])?))
    }

    async fn fresh_blob(&self, change: &AtomicChange) -> Result<Value, HandError> {
        let payload = atomic_blob_payload(change)?;
        let response = self
            .call(
                Method::POST,
                &[Literal("git"), Literal("blobs")],
                &[],
                Some(&payload),
            )
            .await?;
        Ok(json!(required_sha(&response.body["sha"])?))
    }

    pub(super) async fn atomic_entry(
        &self,
        change: &AtomicChange,
        cache: &mut BTreeMap<String, String>,
    ) -> Result<Value, HandError> {
        let path = file_path(&change.path)?;
        let sha = match change.operation {
            AtomicOperation::Delete => Value::Null,
            AtomicOperation::Copy => self.copied_blob(change, cache).await?,
            _ => self.fresh_blob(change).await?,
        };
        Ok(json!({"path":path,"mode":change.mode,"type":"blob","sha":sha}))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TransferKind {
    Copy,
    Move,
}

impl TransferKind {
    pub(super) fn parse(value: &str) -> Result<Self, HandError> {
        match value.trim().to_lowercase().as_str() {
            "copy" => Ok(Self::Copy),
            "move" => Ok(Self::Move),
            _ => Err(invalid("invalid copy operation or empty copies")),
        }
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Copy => "copy",
            Self::Move => "move",
        }
    }
}

pub(super) struct CopyBatch {
    source_tree: String,
    destination_tree: String,
    pub(super) kind: TransferKind,
    overwrite: bool,
    sources: BTreeSet<String>,
    destinations: BTreeSet<String>,
    pub(super) entries: Vec<Value>,
    pub(super) processed: Vec<Value>,
}

impl CopyBatch {
    pub(super) fn new(
        source_tree: String,
        destination_tree: String,
        kind: TransferKind,
        overwrite: bool,
    ) -> Self {
        Self {
            source_tree,
            destination_tree,
            kind,
            overwrite,
            sources: BTreeSet::new(),
            destinations: BTreeSet::new(),
            entries: Vec::new(),
            processed: Vec::new(),
        }
    }

    fn reserve(&mut self, source: &str, destination: &str) -> Result<(), HandError> {
        if source == destination
            || !self.destinations.insert(destination.into())
            || (!self.sources.insert(source.into()) && self.kind == TransferKind::Move)
        {
            return Err(invalid("duplicate or identical copy path"));
        }
        Ok(())
    }

    async fn source_blob(&self, api: &Api<'_>, source: &str) -> Result<Value, HandError> {
        api.tree_entry(&self.source_tree, source)
            .await?
            .filter(|value| value["type"] == "blob")
            .ok_or_else(|| invalid("source path is not a Git blob"))
    }

    async fn target_allowed(&self, api: &Api<'_>, path: &str) -> Result<(), HandError> {
        if api
            .tree_entry(&self.destination_tree, path)
            .await?
            .is_some_and(|existing| !self.overwrite || existing["type"] != "blob")
        {
            return Err(invalid("destination already exists or is not a blob"));
        }
        Ok(())
    }

    fn append(
        &mut self,
        source: &str,
        destination: &str,
        blob: &Value,
        mode: &str,
    ) -> Result<(), HandError> {
        let sha = required_sha(&blob["sha"])?;
        let old_mode = required_sha(&blob["mode"])?;
        self.entries
            .push(json!({"path":destination,"mode":mode,"type":"blob","sha":sha}));
        if self.kind == TransferKind::Move {
            self.entries
                .push(json!({"path":source,"mode":old_mode,"type":"blob","sha":null}));
        }
        self.processed
            .push(json!({"source_path":source,"destination_path":destination,
            "sha":sha,"mode":mode,"size":blob["size"].as_i64().unwrap_or_default()}));
        Ok(())
    }

    pub(super) async fn add(&mut self, api: &Api<'_>, spec: CopySpec) -> Result<(), HandError> {
        let source = file_path(&spec.source_path)?;
        let destination = file_path(&spec.destination_path)?;
        self.reserve(&source, &destination)?;
        let blob = self.source_blob(api, &source).await?;
        required_sha(&blob["sha"])?;
        let old_mode = required_sha(&blob["mode"])?;
        let mode = spec
            .mode
            .as_deref()
            .filter(|value| !value.is_empty())
            .unwrap_or(old_mode);
        self.target_allowed(api, &destination).await?;
        self.append(&source, &destination, &blob, mode)
    }
}

pub(super) fn validate_atomic_changes(changes: &[AtomicChange]) -> Result<(), HandError> {
    if changes.is_empty() {
        return Err(invalid("changes must not be empty"));
    }
    for change in changes {
        change.validate()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transfer_mode_is_typed_and_normalized() {
        assert!(matches!(
            TransferKind::parse(" COPY "),
            Ok(TransferKind::Copy)
        ));
        assert!(matches!(
            TransferKind::parse(" MoVe "),
            Ok(TransferKind::Move)
        ));
        assert!(TransferKind::parse("rename").is_err());
        assert_eq!(TransferKind::Copy.name(), "copy");
        assert_eq!(TransferKind::Move.name(), "move");
    }

    #[test]
    fn copy_allows_shared_source_but_not_duplicate_destinations() {
        let mut batch = CopyBatch::new("s".into(), "d".into(), TransferKind::Copy, false);
        assert!(batch.reserve("source", "first").is_ok());
        assert!(batch.reserve("source", "second").is_ok());
        assert!(batch.reserve("other", "first").is_err());
        assert!(batch.reserve("same", "same").is_err());
    }

    #[test]
    fn move_rejects_repeated_source_and_emits_delete_entry() {
        let mut batch = CopyBatch::new("s".into(), "d".into(), TransferKind::Move, false);
        assert!(batch.reserve("source", "first").is_ok());
        assert!(batch.reserve("source", "second").is_err());
        let blob = json!({"sha":"blob-sha","mode":"100644","size":17});
        batch.append("source", "first", &blob, "100755").unwrap();
        assert_eq!(batch.entries.len(), 2);
        assert_eq!(batch.entries[1]["sha"], Value::Null);
        assert_eq!(batch.processed[0]["size"], 17);
    }

    #[test]
    fn atomic_changes_reject_empty_or_incompatible_content() {
        assert!(validate_atomic_changes(&[]).is_err());
        let good: AtomicChange = serde_json::from_value(json!({
            "path":"src/lib.rs","content":"hello"
        }))
        .unwrap();
        assert_eq!(
            atomic_blob_payload(&good).unwrap(),
            json!({"content":"hello","encoding":"utf-8"})
        );
        assert!(validate_atomic_changes(&[good]).is_ok());
    }

    #[test]
    fn atomic_copy_requires_pinned_source_and_distinct_content() {
        let good: AtomicChange = serde_json::from_value(json!({
            "path":"src/new.rs","operation":"copy",
            "source_path":"src/old.rs","source_ref":"main"
        }))
        .unwrap();
        assert!(validate_atomic_changes(&[good]).is_ok());
        let bad: AtomicChange = serde_json::from_value(json!({
            "path":"src/new.rs","operation":"copy","source_path":"src/old.rs"
        }))
        .unwrap();
        assert!(validate_atomic_changes(&[bad]).is_err());
    }
}
