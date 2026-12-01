//! Project and address-space identities independent of the selected native worker.
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    path::{Component, Path},
    str::FromStr,
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use uuid::Uuid;

use super::depex::{Expression, Phase};

#[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Digest(String);

impl Digest {
    pub fn of(bytes: &[u8]) -> Self {
        let hash = Sha256::digest(bytes);
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut text = String::with_capacity(64);
        for byte in hash {
            text.push(HEX[(byte >> 4) as usize] as char);
            text.push(HEX[(byte & 15) as usize] as char);
        }
        Self(text)
    }
}

impl TryFrom<String> for Digest {
    type Error = anyhow::Error;
    fn try_from(value: String) -> Result<Self> {
        ensure!(
            value.len() == 64
                && value
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
            "invalid SHA-256"
        );
        Ok(Self(value))
    }
}
impl FromStr for Digest {
    type Err = anyhow::Error;
    fn from_str(value: &str) -> Result<Self> {
        value.to_owned().try_into()
    }
}
impl From<Digest> for String {
    fn from(value: Digest) -> Self {
        value.0
    }
}
impl fmt::Display for Digest {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(out)
    }
}

macro_rules! identity {
    ($name:ident) => {
        #[derive(Clone, Debug, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub Digest);
        impl FromStr for $name {
            type Err = anyhow::Error;
            fn from_str(value: &str) -> Result<Self> {
                Ok(Self(value.parse()?))
            }
        }
        impl fmt::Display for $name {
            fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(out)
            }
        }
    };
}
identity!(ProjectId);
identity!(ProgramId);
identity!(AddressSpaceId);

pub fn relative_path(path: &str) -> Result<()> {
    ensure!(
        !path.is_empty()
            && path.len() <= 4096
            && !path.contains(['\\', ':'])
            && !path.chars().any(char::is_control),
        "invalid artifact path"
    );
    ensure!(
        Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
            && path.split('/').all(|c| !matches!(c, "" | "." | "..")),
        "artifact path must be normalized and relative"
    );
    Ok(())
}

pub fn number(value: &str) -> Result<u64> {
    let digits = value
        .strip_prefix("0x")
        .context("address must use hexadecimal 0x notation")?;
    Ok(u64::from_str_radix(digits, 16)?)
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Artifact {
    pub path: String,
    pub size: u64,
    pub sha256: Digest,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Region {
    #[serde(flatten)]
    pub artifact: Artifact,
    pub rom_offset: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Module {
    pub id: String,
    pub guid: Uuid,
    pub name: String,
    pub ffs_type: u8,
    pub attributes: u8,
    pub sha256: Digest,
    pub size: u64,
    pub file: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExtractedSection {
    #[serde(flatten)]
    pub artifact: Artifact,
    pub module: Option<String>,
    pub kind: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Directory {
    pub index: u32,
    pub rva: u64,
    pub size: u64,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Section {
    pub name: String,
    pub rva: u64,
    pub virtual_size: u64,
    pub raw_offset: u64,
    pub raw_size: u64,
    pub flags: u32,
}

impl Section {
    pub fn contains(&self, rva: u64, size: u64) -> bool {
        size > 0
            && rva.checked_sub(self.rva).is_some_and(|delta| {
                delta
                    .checked_add(size)
                    .is_some_and(|end| end <= self.virtual_size.max(self.raw_size))
            })
    }
    pub fn executable(&self) -> bool {
        self.flags & 0x20000000 != 0
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Isa {
    X86,
    X86_64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Image {
    #[serde(flatten)]
    pub artifact: Artifact,
    pub module: String,
    pub bits: u8,
    pub machine: u16,
    pub image_base: u64,
    pub entry_rva: u64,
    pub entry_va: u64,
    pub image_size: u64,
    pub directories: Vec<Directory>,
    pub sections: Vec<Section>,
    pub rom_offset: Option<u64>,
}

impl Image {
    pub fn isa(&self) -> Result<Isa> {
        match (self.bits, self.machine) {
            (32, 0x14c) => Ok(Isa::X86),
            (64, 0x8664) => Ok(Isa::X86_64),
            _ => anyhow::bail!("unsupported PE ISA/machine"),
        }
    }

    pub fn default_base(&self) -> u64 {
        // Preserve the current radare2 loader profile, not a UEFI runtime claim.
        if self.image_base == 0 {
            0x10000
        } else {
            self.image_base
        }
    }

    pub fn section_at(&self, rva: u64, size: u64) -> Result<&Section> {
        let mut sections = self.sections.iter().filter(|s| s.contains(rva, size));
        let result = sections.next().context("address has no section")?;
        ensure!(sections.next().is_none(), "ambiguous section mapping");
        Ok(result)
    }

    pub fn file_offset(&self, rva: u64, size: u64) -> Result<usize> {
        let section = self.section_at(rva, size)?;
        let delta = rva - section.rva;
        ensure!(
            delta
                .checked_add(size)
                .is_some_and(|end| end <= section.raw_size),
            "address has no raw backing"
        );
        let offset = section
            .raw_offset
            .checked_add(delta)
            .context("raw offset overflow")?;
        ensure!(
            offset
                .checked_add(size)
                .is_some_and(|end| end <= self.artifact.size),
            "raw range outside image"
        );
        Ok(usize::try_from(offset)?)
    }

    pub fn validate(&self) -> Result<()> {
        self.isa()?;
        ensure!(
            self.image_size > 0 && self.entry_rva < self.image_size,
            "invalid image range"
        );
        let last = self
            .image_base
            .checked_add(self.image_size - 1)
            .context("preferred image range overflows")?;
        ensure!(
            self.bits != 32 || last <= u32::MAX as u64,
            "preferred PE32 range exceeds 32 bits"
        );
        ensure!(
            self.image_base.checked_add(self.entry_rva) == Some(self.entry_va),
            "entry VA/RVA mismatch"
        );
        for s in &self.sections {
            ensure!(
                s.raw_offset
                    .checked_add(s.raw_size)
                    .is_some_and(|end| end <= self.artifact.size),
                "invalid raw section"
            );
            ensure!(
                s.rva
                    .checked_add(s.virtual_size.max(s.raw_size))
                    .is_some_and(|end| end <= self.image_size),
                "invalid virtual section"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct Location {
    pub program_id: ProgramId,
    pub rva: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AddressSpace {
    pub id: AddressSpaceId,
    pub program_id: ProgramId,
    pub base: u64,
    pub image_size: u64,
    pub isa: Isa,
}

impl AddressSpace {
    pub fn va(&self, location: &Location) -> Result<u64> {
        ensure!(
            location.program_id == self.program_id && location.rva < self.image_size,
            "location belongs to another program or is outside image"
        );
        self.base
            .checked_add(location.rva)
            .context("mapped address overflow")
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Program {
    pub id: ProgramId,
    pub image: Image,
    pub imported_queue_status: Option<String>,
}

impl Program {
    pub fn new(project: &ProjectId, image: Image) -> Result<Self> {
        image.validate()?;
        relative_path(&image.artifact.path)?;
        let id = Self::derive_id(project, &image)?;
        Ok(Self {
            id,
            image,
            imported_queue_status: None,
        })
    }

    fn derive_id(project: &ProjectId, image: &Image) -> Result<ProgramId> {
        // Preserve identity of the existing default-project manifest.
        Ok(ProgramId(Digest::of(&serde_json::to_vec(&(
            project,
            &image.artifact.path,
            &image.artifact.sha256,
        ))?)))
    }

    pub fn location(&self, rva: u64) -> Result<Location> {
        ensure!(rva < self.image.image_size, "RVA outside image");
        self.image.section_at(rva, 1)?;
        Ok(Location {
            program_id: self.id.clone(),
            rva,
        })
    }

    pub fn original_va(&self, va: u64) -> Result<Location> {
        self.location(
            va.checked_sub(self.image.image_base)
                .context("VA precedes preferred base")?,
        )
    }

    pub fn address_space(&self, base: u64) -> Result<AddressSpace> {
        let isa = self.image.isa()?;
        let last = base
            .checked_add(self.image.image_size - 1)
            .context("mapped image overflows")?;
        ensure!(
            isa != Isa::X86 || last <= u32::MAX as u64,
            "mapped image exceeds 32-bit address space"
        );
        let id = AddressSpaceId(Digest::of(&serde_json::to_vec(&(&self.id, base, isa))?));
        Ok(AddressSpace {
            id,
            program_id: self.id.clone(),
            base,
            image_size: self.image.image_size,
            isa,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Annotation {
    pub location: Location,
    pub source_va: u64,
    pub analyst_name: String,
    pub comment: String,
    pub evidence: String,
    pub source_index: Artifact,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FunctionRecord {
    pub location: Location,
    pub discovered_name: String,
    pub analysis_level: u8,
    pub source_va: u64,
    pub source_index: Artifact,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Dependency {
    pub module: String,
    pub artifact: Artifact,
    pub expression: Expression,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct GuidOccurrence {
    pub location: Location,
    pub guid: Uuid,
    pub file_offset: u64,
}

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
pub struct PpiDescriptor {
    pub location: Location,
    pub guid: Uuid,
    pub guid_location: Location,
    pub flags: u64,
    pub raw_interface_va: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InterfaceEvidence {
    StaticPointer,
    NullPointer,
    RuntimeAssignmentReported,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PublicationEvidence {
    pub consumer_module: String,
    pub provider_module: String,
    pub guid: Uuid,
    pub descriptor: Location,
    pub template: bool,
    pub interface: Option<Location>,
    pub interface_evidence: InterfaceEvidence,
    pub reported_install_site: Option<Location>,
    pub evidence: String,
    pub provider_evidence: String,
    pub source_index: Artifact,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Project {
    pub schema_version: u32,
    pub id: ProjectId,
    pub namespace: Option<String>,
    pub source: Artifact,
    pub extracted_root: String,
    pub artifacts: BTreeMap<String, Artifact>,
    pub regions: Vec<Region>,
    pub modules: BTreeMap<String, Module>,
    pub programs: BTreeMap<ProgramId, Program>,
    pub sections: Vec<ExtractedSection>,
    pub dependencies: Vec<Dependency>,
    pub guid_names: BTreeMap<Uuid, Vec<String>>,
    pub guid_occurrences: Vec<GuidOccurrence>,
    pub ppi_descriptors: Vec<PpiDescriptor>,
    pub publications: Vec<PublicationEvidence>,
    pub annotations: Vec<Annotation>,
    pub functions: Vec<FunctionRecord>,
    pub imported_indexes: Vec<Artifact>,
    pub historical_outputs: Vec<Artifact>,
}

impl Project {
    pub fn derive_id(source: &Digest, namespace: Option<&str>) -> Result<ProjectId> {
        match namespace {
            None => Ok(ProjectId(source.clone())),
            Some(name) => {
                ensure!(
                    !name.is_empty()
                        && name.len() <= 128
                        && name
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')),
                    "invalid project namespace"
                );
                Ok(ProjectId(Digest::of(&serde_json::to_vec(&(
                    "project", source, name,
                ))?)))
            }
        }
    }

    pub fn program(&self, id: &ProgramId) -> Result<&Program> {
        self.programs.get(id).context("unknown program in project")
    }

    pub fn validate_location(&self, location: &Location) -> Result<()> {
        self.program(&location.program_id)?.location(location.rva)?;
        Ok(())
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(self.schema_version == 2, "unsupported project schema");
        ensure!(
            self.id == Self::derive_id(&self.source.sha256, self.namespace.as_deref())?,
            "project identity mismatch"
        );
        relative_path(&self.source.path)?;
        relative_path(&self.extracted_root)?;
        for (path, artifact) in &self.artifacts {
            relative_path(path)?;
            ensure!(path == &artifact.path, "artifact identity mismatch");
        }
        for (id, module) in &self.modules {
            relative_path(id)?;
            ensure!(
                id == &module.id && Path::new(&module.file).parent() == Some(Path::new(id)),
                "module origin mismatch"
            );
            let artifact = self
                .artifacts
                .get(&module.file)
                .context("missing module artifact")?;
            ensure!(
                artifact.sha256 == module.sha256 && artifact.size == module.size,
                "module identity mismatch"
            );
        }
        let mut paths = BTreeSet::new();
        for (id, program) in &self.programs {
            program.image.validate()?;
            ensure!(
                id == &program.id && *id == Program::derive_id(&self.id, &program.image)?,
                "program identity mismatch"
            );
            ensure!(
                paths.insert(&program.image.artifact.path),
                "duplicate program path"
            );
            ensure!(
                self.modules.contains_key(&program.image.module)
                    && Path::new(&program.image.artifact.path).starts_with(&program.image.module),
                "unknown program origin"
            );
            ensure!(
                self.artifacts.get(&program.image.artifact.path) == Some(&program.image.artifact),
                "program artifact mismatch"
            );
        }
        for dependency in &self.dependencies {
            dependency.expression.validate()?;
            let module = self
                .modules
                .get(&dependency.module)
                .context("unknown DEPEX module")?;
            ensure!(
                dependency
                    .expression
                    .phase
                    .compatible_file_type(module.ffs_type),
                "DEPEX phase/file type mismatch"
            );
            ensure!(
                self.artifacts.get(&dependency.artifact.path) == Some(&dependency.artifact)
                    && Path::new(&dependency.artifact.path).starts_with(&dependency.module),
                "DEPEX artifact mismatch"
            );
        }
        let mut annotations = BTreeSet::new();
        for a in &self.annotations {
            self.validate_imported_function(&a.location, a.source_va, &a.source_index)?;
            ensure!(
                !a.analyst_name.is_empty() && !a.evidence.is_empty(),
                "annotation lacks provenance"
            );
            self.validate_location(&a.location)?;
            ensure!(
                annotations.insert(&a.location),
                "conflicting annotations at same location"
            );
        }
        let mut functions = BTreeSet::new();
        for f in &self.functions {
            self.validate_imported_function(&f.location, f.source_va, &f.source_index)?;
            ensure!(
                f.analysis_level <= 4 && functions.insert(&f.location),
                "invalid or duplicate function inventory"
            );
        }
        let mut references = BTreeSet::new();
        for reference in &self.guid_occurrences {
            let program = self.program(&reference.location.program_id)?;
            ensure!(
                program.image.file_offset(reference.location.rva, 16)? as u64
                    == reference.file_offset
                    && references.insert((&reference.location, reference.guid)),
                "invalid or duplicate GUID occurrence"
            );
        }
        for descriptor in &self.ppi_descriptors {
            self.validate_location(&descriptor.location)?;
            self.validate_location(&descriptor.guid_location)?;
            ensure!(
                descriptor.location.program_id == descriptor.guid_location.program_id,
                "descriptor GUID is in another program"
            );
            let program = self.program(&descriptor.location.program_id)?;
            ensure!(
                self.same_phase(&program.image.module, Phase::Pei)
                    && references.contains(&(&descriptor.guid_location, descriptor.guid))
                    && descriptor.flags & 0x10 != 0
                    && descriptor.flags & !0x80000011 == 0,
                "invalid PPI descriptor evidence"
            );
            program.image.file_offset(
                descriptor.location.rva,
                u64::from(program.image.bits / 8) * 3,
            )?;
        }
        for publication in &self.publications {
            self.validate_location(&publication.descriptor)?;
            ensure!(self.imported_indexes.contains(&publication.source_index) &&
                self.ppi_descriptors.iter().any(|d| d.location == publication.descriptor && d.guid == publication.guid),
                "publication lacks verified descriptor or source index");
            ensure!(
                self.program(&publication.descriptor.program_id)?
                    .image
                    .module
                    == publication.provider_module,
                "publication provider mismatch"
            );
            ensure!(
                self.modules.contains_key(&publication.consumer_module),
                "unknown consumer"
            );
            for location in [&publication.interface, &publication.reported_install_site]
                .into_iter()
                .flatten()
            {
                self.validate_location(location)?;
                ensure!(
                    location.program_id == publication.descriptor.program_id,
                    "publication endpoint crosses program boundary"
                );
            }
        }
        for region in &self.regions {
            ensure!(
                self.artifacts.get(&region.artifact.path) == Some(&region.artifact),
                "region artifact mismatch"
            );
        }
        for section in &self.sections {
            ensure!(
                self.artifacts.get(&section.artifact.path) == Some(&section.artifact),
                "section artifact mismatch"
            );
            ensure!(
                section
                    .module
                    .as_ref()
                    .is_none_or(|m| self.modules.contains_key(m)
                        && Path::new(&section.artifact.path).starts_with(m)),
                "invalid section owner"
            );
        }
        for artifact in self.imported_indexes.iter().chain(&self.historical_outputs) {
            relative_path(&artifact.path)?;
        }
        Ok(())
    }

    fn validate_imported_function(
        &self,
        location: &Location,
        source_va: u64,
        source_index: &Artifact,
    ) -> Result<()> {
        self.validate_location(location)?;
        let program = self.program(&location.program_id)?;
        let base = source_va
            .checked_sub(location.rva)
            .context("invalid source VA")?;
        ensure!(
            base == program.image.image_base || base == program.image.default_base(),
            "source VA/RVA mismatch"
        );
        ensure!(
            program.image.section_at(location.rva, 1)?.executable(),
            "function outside executable section"
        );
        ensure!(
            self.imported_indexes.contains(source_index),
            "unknown source index"
        );
        Ok(())
    }

    pub fn annotation_projection(
        &self,
        id: &ProgramId,
        base: u64,
    ) -> Result<Vec<ProjectedAnnotation<'_>>> {
        let space = self.program(id)?.address_space(base)?;
        self.annotations
            .iter()
            .filter(|a| &a.location.program_id == id)
            .map(|a| {
                Ok(ProjectedAnnotation {
                    va: space.va(&a.location)?,
                    address_space_id: space.id.clone(),
                    annotation: a,
                })
            })
            .collect()
    }

    pub fn same_phase(&self, module: &str, phase: Phase) -> bool {
        self.modules
            .get(module)
            .is_some_and(|m| phase.compatible_file_type(m.ffs_type))
    }
}

#[derive(Serialize)]
pub struct ProjectedAnnotation<'a> {
    pub va: u64,
    pub address_space_id: AddressSpaceId,
    pub annotation: &'a Annotation,
}
