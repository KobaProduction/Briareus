//! Operator edits are new immutable candidates, never writes into an approved
//! snapshot or upstream repository. Local libraries have no fabricated commit.
use super::*;
use schemars::JsonSchema;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
pub enum DraftEdit {
    CreateSkill {
        package: String,
        name: String,
        description: String,
        body: String,
    },
    PutText {
        skill: SkillKey,
        path: String,
        text: String,
    },
    RemoveFile {
        skill: SkillKey,
        path: String,
    },
    RemoveSkill {
        skill: SkillKey,
    },
}

fn digest_key(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

impl Snapshot {
    pub(super) fn validate(&self) -> Result<()> {
        self.source.validate()?;
        match (&self.source.kind, &self.commit) {
            (SourceKind::Github, Some(commit)) if git_commit(commit) => {}
            (SourceKind::Local, None) => {}
            _ => return Err(SkillError::InvalidSource),
        }
        if self
            .parent_revision
            .as_deref()
            .is_some_and(|v| !digest_key(v))
        {
            return Err(SkillError::Integrity);
        }
        if self.packages.len() > 128 {
            return Err(SkillError::Limit);
        }
        let (mut skills, mut files, mut total) = (0usize, 0usize, 0usize);
        for (package, p) in &self.packages {
            if !slug(package)
                || p.name != *package
                || p.version.len() > 128
                || p.description.len() > 4096
            {
                return Err(SkillError::Metadata);
            }
            for (name, skill) in &p.skills {
                skills += 1;
                if !slug(name) || skill.name != *name || skills > 512 {
                    return Err(SkillError::Metadata);
                }
                let main = skill
                    .files
                    .get("SKILL.md")
                    .ok_or(SkillError::Metadata)?
                    .verified_bytes()?;
                if import::parse_skill(&main, name)? != skill.description {
                    return Err(SkillError::Metadata);
                }
                for (path, blob) in &skill.files {
                    relative_path(path)?;
                    let bytes = blob.verified_bytes()?;
                    files += 1;
                    total = total.checked_add(bytes.len()).ok_or(SkillError::Limit)?;
                    if files > MAX_FILES || total > MAX_CONTENT_BYTES {
                        return Err(SkillError::Limit);
                    }
                }
            }
        }
        // An explicitly edited revision may remove the final skill. Imported
        // marketplaces and newly created libraries still require a skill.
        if skills == 0 && self.parent_revision.is_none() {
            return Err(SkillError::Metadata);
        }
        Ok(())
    }

    fn mutable_skill(&mut self, key: &SkillKey) -> Result<&mut Skill> {
        key.path()?;
        self.packages
            .get_mut(&key.package)
            .and_then(|p| p.skills.get_mut(&key.name))
            .ok_or(SkillError::NotFound)
    }

    pub(super) fn apply(&mut self, edit: DraftEdit) -> Result<()> {
        match edit {
            DraftEdit::CreateSkill {
                package,
                name,
                description,
                body,
            } => {
                if !slug(&package)
                    || !slug(&name)
                    || description.trim().is_empty()
                    || description.chars().count() > 1024
                    || description.chars().any(|c| c.is_control())
                    || body.len() > MAX_FILE_BYTES
                {
                    return Err(SkillError::Metadata);
                }
                let p = self
                    .packages
                    .entry(package.clone())
                    .or_insert_with(|| Package {
                        name: package,
                        version: "local".into(),
                        description: String::new(),
                        skills: BTreeMap::new(),
                    });
                if p.skills.contains_key(&name) {
                    return Err(SkillError::Conflict);
                }
                // A JSON-quoted string is a safe YAML double-quoted scalar.
                let quoted =
                    serde_json::to_string(&description).map_err(|_| SkillError::Metadata)?;
                let text = format!("---\nname: {name}\ndescription: {quoted}\n---\n\n{body}");
                let description = import::parse_skill(text.as_bytes(), &name)?;
                p.skills.insert(
                    name.clone(),
                    Skill {
                        name,
                        description,
                        files: BTreeMap::from([("SKILL.md".into(), Blob::new(text.as_bytes())?)]),
                    },
                );
            }
            DraftEdit::PutText { skill, path, text } => {
                relative_path(&path)?;
                let target = self.mutable_skill(&skill)?;
                // Binary files are preserved, not silently transcoded.
                if let Some(existing) = target.files.get(&path)
                    && std::str::from_utf8(&existing.verified_bytes()?).is_err()
                {
                    return Err(SkillError::Metadata);
                }
                if path == "SKILL.md" {
                    target.description = import::parse_skill(text.as_bytes(), &target.name)?;
                }
                target.files.insert(path, Blob::new(text.as_bytes())?);
            }
            DraftEdit::RemoveFile { skill, path } => {
                relative_path(&path)?;
                if path == "SKILL.md" {
                    return Err(SkillError::Metadata);
                }
                if self.mutable_skill(&skill)?.files.remove(&path).is_none() {
                    return Err(SkillError::NotFound);
                }
            }
            DraftEdit::RemoveSkill { skill } => {
                skill.path()?;
                let p = self
                    .packages
                    .get_mut(&skill.package)
                    .ok_or(SkillError::NotFound)?;
                if p.skills.remove(&skill.name).is_none() {
                    return Err(SkillError::NotFound);
                }
                if p.skills.is_empty() {
                    self.packages.remove(&skill.package);
                }
            }
        }
        self.validate()
    }
}

impl SourceState {
    pub(super) fn draft(&self, parent: Option<&str>, edit: DraftEdit) -> Result<Snapshot> {
        self.draft_batch(parent, vec![edit])
    }
    pub(super) fn draft_batch(
        &self,
        parent: Option<&str>,
        edits: Vec<DraftEdit>,
    ) -> Result<Snapshot> {
        if edits.is_empty() || edits.len() > 64 {
            return Err(SkillError::Limit);
        }
        let mut candidate = if let Some(parent) = parent {
            let mut snapshot = self.snapshot(parent)?.clone();
            snapshot.parent_revision = Some(parent.into());
            snapshot
        } else {
            let info = self.info();
            if info.source.kind != SourceKind::Local || !info.revisions.is_empty() {
                return Err(SkillError::Conflict);
            }
            Snapshot {
                source: info.source,
                commit: None,
                parent_revision: None,
                packages: BTreeMap::new(),
            }
        };
        for edit in edits {
            candidate.apply(edit)?;
        }
        Ok(candidate)
    }
}
