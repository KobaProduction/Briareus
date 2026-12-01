//! Read-only adapter for the existing extracted firmware catalog and evidence.
//! Input paths and hashes are validated; no embedded code or native script runs.
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, de::DeserializeOwned};
use uuid::Uuid;

use super::{
    depex::{Expression, Operation, Phase},
    graph::{scan_guids, scan_ppi_descriptors},
    model::*,
    pe,
};

const MAX_FILE: u64 = 128 * 1024 * 1024;
const MAX_ARTIFACTS: usize = 100_000;
const MAX_CORPUS: u64 = 2 * 1024 * 1024 * 1024;

#[derive(Deserialize)]
struct Catalog {
    schema: u32,
    source: Artifact,
    extracted_root: String,
    regions: Vec<Region>,
    modules: Vec<Module>,
    images: Vec<Image>,
    sections: Vec<ExtractedSection>,
    depex: Vec<LegacyDependency>,
    guid_names: BTreeMap<Uuid, Vec<String>>,
    guid_references: Vec<LegacyGuidOccurrence>,
    extracted_files: Vec<Artifact>,
}

#[derive(Deserialize)]
struct LegacyDependency {
    path: String,
    module: String,
    sha256: Digest,
    valid: bool,
    tokens: Vec<LegacyToken>,
    trailing_hex: String,
}

#[derive(Deserialize)]
struct LegacyToken {
    offset: u32,
    op: String,
    guid: Option<Uuid>,
}
impl LegacyToken {
    fn operation(&self) -> Result<Operation> {
        Ok(match self.op.as_str() {
            "BEFORE" => Operation::Before(self.guid.context("missing BEFORE GUID")?),
            "AFTER" => Operation::After(self.guid.context("missing AFTER GUID")?),
            "PUSH" => Operation::Push(self.guid.context("missing PUSH GUID")?),
            "AND" => Operation::And,
            "OR" => Operation::Or,
            "NOT" => Operation::Not,
            "TRUE" => Operation::True,
            "FALSE" => Operation::False,
            "END" => Operation::End,
            "SOR" => Operation::Sor,
            _ => anyhow::bail!("unknown catalog dependency opcode"),
        })
    }
}

#[derive(Deserialize)]
struct LegacyGuidOccurrence {
    image: String,
    module: String,
    guid: Uuid,
    section: String,
    file_offset: u64,
    rva: u64,
    va: u64,
}

#[derive(Deserialize)]
struct LegacyAnnotation {
    image: String,
    va: String,
    rva: String,
    name: String,
    comment: String,
    evidence: String,
    sha256: Digest,
}

#[derive(Deserialize)]
struct LegacyPublication {
    source: String,
    target: String,
    guid: Uuid,
    relation: String,
    evidence: String,
    provider: LegacyProvider,
}
#[derive(Deserialize)]
struct LegacyProvider {
    module: String,
    image: String,
    module_name: String,
    guid: Uuid,
    descriptor: Option<String>,
    descriptor_template: Option<String>,
    guid_va: Option<String>,
    interface: Option<String>,
    interface_template: Option<String>,
    install_call: Option<String>,
    evidence: String,
}

#[derive(Deserialize)]
struct LegacyQueue {
    module: String,
    guid: Uuid,
    sha256: Digest,
    file_path: String,
    image_base: String,
    bits: u8,
    status: String,
}

#[derive(Deserialize)]
struct LegacyInventory {
    schema: u32,
    module: String,
    sha256: Digest,
    analysis_level: u8,
    functions: Vec<LegacyFunction>,
}
#[derive(Deserialize)]
struct LegacyFunction {
    va: String,
    rva: String,
    name: String,
}

struct Reader {
    root: PathBuf,
}
impl Reader {
    fn new(root: &Path) -> Result<Self> {
        let root = root.canonicalize()?;
        ensure!(root.is_dir(), "source workspace is not a directory");
        Ok(Self { root })
    }

    fn resolve(&self, path: &str) -> Result<PathBuf> {
        relative_path(path)?;
        let resolved = self
            .root
            .join(path)
            .canonicalize()
            .with_context(|| format!("resolve artifact {path}"))?;
        ensure!(
            resolved.starts_with(&self.root),
            "artifact escapes source workspace"
        );
        Ok(resolved)
    }

    fn read(&self, path: &str) -> Result<Vec<u8>> {
        let path = self.resolve(path)?;
        ensure!(
            fs::metadata(&path)?.is_file(),
            "artifact is not a regular file"
        );
        let file = File::open(path)?;
        let info = file.metadata()?;
        ensure!(
            info.is_file() && info.len() <= MAX_FILE,
            "artifact is not a bounded regular file"
        );
        let mut bytes = Vec::new();
        file.take(MAX_FILE + 1).read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 == info.len(),
            "artifact changed during read"
        );
        Ok(bytes)
    }

    fn verified(&self, artifact: &Artifact) -> Result<Vec<u8>> {
        let bytes = self.read(&artifact.path)?;
        ensure!(
            bytes.len() as u64 == artifact.size && Digest::of(&bytes) == artifact.sha256,
            "artifact identity mismatch: {}",
            artifact.path
        );
        Ok(bytes)
    }

    fn index<T: DeserializeOwned>(&self, name: &str) -> Result<(T, Artifact)> {
        let path = format!("reverse-analysis/{name}");
        let bytes = self.read(&path)?;
        let artifact = Artifact {
            path,
            size: bytes.len() as u64,
            sha256: Digest::of(&bytes),
        };
        let result = serde_json::from_slice(&bytes).with_context(|| format!("decode {name}"))?;
        Ok((result, artifact))
    }

    fn output_index(&self, name: &str) -> Result<Vec<Artifact>> {
        let directory = format!("reverse-analysis/{name}");
        let mut result = Vec::new();
        for entry in fs::read_dir(self.resolve(&directory)?)? {
            let entry = entry?;
            ensure!(
                entry.file_type()?.is_file(),
                "unexpected historical output directory or alias"
            );
            let filename = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("non-UTF8 output name"))?;
            let path = format!("{directory}/{filename}");
            let bytes = self.read(&path)?;
            result.push(Artifact {
                path,
                size: bytes.len() as u64,
                sha256: Digest::of(&bytes),
            });
        }
        result.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(result)
    }
}

fn lookup_path<'a>(
    project: &'a Project,
    paths: &BTreeMap<String, ProgramId>,
    path: &str,
) -> Result<&'a Program> {
    project.program(paths.get(path).context("unknown image path")?)
}

fn check_origin(data: &[u8], original: &[u8], offset: Option<u64>) -> Result<()> {
    if let Some(offset) = offset {
        let start = usize::try_from(offset)?;
        let end = start
            .checked_add(data.len())
            .context("ROM range overflow")?;
        ensure!(
            original.get(start..end) == Some(data),
            "claimed ROM origin does not match bytes"
        );
    }
    Ok(())
}

fn register_artifacts(reader: &Reader, catalog: &Catalog) -> Result<BTreeMap<String, Artifact>> {
    ensure!(
        catalog.extracted_files.len() <= MAX_ARTIFACTS,
        "too many extracted artifacts"
    );
    let mut total = 0_u64;
    let mut result = BTreeMap::new();
    for artifact in &catalog.extracted_files {
        relative_path(&artifact.path)?;
        ensure!(
            Path::new(&artifact.path).starts_with(&catalog.extracted_root),
            "artifact outside extracted root"
        );
        total = total
            .checked_add(artifact.size)
            .context("corpus size overflow")?;
        ensure!(total <= MAX_CORPUS, "extracted corpus exceeds import bound");
        reader.verified(artifact)?;
        ensure!(
            result
                .insert(artifact.path.clone(), artifact.clone())
                .is_none(),
            "duplicate extracted path"
        );
    }
    Ok(result)
}

fn register_modules(
    reader: &Reader,
    catalog: &Catalog,
    artifacts: &BTreeMap<String, Artifact>,
) -> Result<BTreeMap<String, Module>> {
    let mut result = BTreeMap::new();
    for module in &catalog.modules {
        let artifact = artifacts.get(&module.file).context("missing FFS file")?;
        ensure!(
            artifact.sha256 == module.sha256 && artifact.size == module.size,
            "FFS metadata mismatch"
        );
        let bytes = reader.verified(artifact)?;
        let guid = Uuid::from_bytes_le(bytes.get(..16).context("short FFS header")?.try_into()?);
        ensure!(
            guid == module.guid
                && bytes.get(18) == Some(&module.ffs_type)
                && bytes.get(19) == Some(&module.attributes),
            "FFS header mismatch"
        );
        ensure!(
            result.insert(module.id.clone(), module.clone()).is_none(),
            "duplicate module identity"
        );
    }
    Ok(result)
}

fn read_dependencies(
    reader: &Reader,
    catalog: &Catalog,
    artifacts: &BTreeMap<String, Artifact>,
    modules: &BTreeMap<String, Module>,
) -> Result<Vec<Dependency>> {
    let mut dependencies = Vec::new();
    let mut seen = BTreeSet::new();
    for source in &catalog.depex {
        ensure!(
            source.valid && source.trailing_hex.is_empty(),
            "invalid imported dependency expression"
        );
        ensure!(seen.insert(&source.path), "duplicate DEPEX artifact");
        let artifact = artifacts
            .get(&source.path)
            .context("unknown DEPEX artifact")?;
        ensure!(artifact.sha256 == source.sha256, "DEPEX identity mismatch");
        let phase = Phase::from_section(&source.path)?;
        ensure!(
            phase.compatible_file_type(
                modules
                    .get(&source.module)
                    .context("unknown DEPEX module")?
                    .ffs_type
            ),
            "DEPEX phase mismatch"
        );
        let expression = Expression::parse(phase, &reader.verified(artifact)?)
            .with_context(|| format!("DEPEX {}", source.path))?;
        ensure!(
            expression.tokens.len() == source.tokens.len(),
            "DEPEX token count mismatch"
        );
        for (actual, expected) in expression.tokens.iter().zip(&source.tokens) {
            ensure!(
                actual.offset == expected.offset && actual.operation == expected.operation()?,
                "DEPEX token readback mismatch"
            );
        }
        dependencies.push(Dependency {
            module: source.module.clone(),
            artifact: artifact.clone(),
            expression,
        });
    }
    Ok(dependencies)
}

fn load_programs(
    reader: &Reader,
    catalog: &Catalog,
    project: &mut Project,
    original: &[u8],
) -> Result<BTreeMap<String, ProgramId>> {
    let required: BTreeSet<Uuid> = project
        .dependencies
        .iter()
        .flat_map(|d| d.expression.tokens.iter())
        .filter_map(|t| match t.operation {
            Operation::Push(g) | Operation::Before(g) | Operation::After(g) => Some(g),
            _ => None,
        })
        .collect();
    let known: HashMap<[u8; 16], Uuid> = required
        .iter()
        .copied()
        .chain(project.guid_names.keys().copied())
        .chain(project.modules.values().map(|m| m.guid))
        .map(|g| (g.to_bytes_le(), g))
        .collect();
    let mut paths = BTreeMap::new();
    for image in &catalog.images {
        ensure!(
            project.artifacts.get(&image.artifact.path) == Some(&image.artifact),
            "PE artifact mismatch"
        );
        let bytes = reader.verified(&image.artifact)?;
        check_origin(&bytes, original, image.rom_offset)?;
        pe::verify(image, &bytes).with_context(|| format!("PE {}", image.artifact.path))?;
        let program = Program::new(&project.id, image.clone())?;
        let occurrences = scan_guids(&program, &bytes, &known)?;
        if project.same_phase(&image.module, Phase::Pei) {
            project.ppi_descriptors.extend(scan_ppi_descriptors(
                &program,
                &bytes,
                &occurrences,
                &required,
            )?);
        }
        ensure!(
            project.guid_occurrences.len() + occurrences.len() <= 1_000_000,
            "project GUID occurrence limit exceeded"
        );
        project.guid_occurrences.extend(occurrences);
        ensure!(
            paths
                .insert(image.artifact.path.clone(), program.id.clone())
                .is_none(),
            "duplicate program path"
        );
        ensure!(
            project
                .programs
                .insert(program.id.clone(), program)
                .is_none(),
            "duplicate program ID"
        );
    }
    project.guid_occurrences.sort();
    project.ppi_descriptors.sort();
    Ok(paths)
}

fn check_guid_reference_import(
    project: &Project,
    paths: &BTreeMap<String, ProgramId>,
    refs: &[LegacyGuidOccurrence],
) -> Result<()> {
    let occurrences: BTreeSet<_> = project.guid_occurrences.iter().collect();
    for source in refs {
        let program = lookup_path(project, paths, &source.image)?;
        ensure!(
            program.image.module == source.module
                && program.image.image_base.checked_add(source.rva) == Some(source.va),
            "GUID source identity mismatch"
        );
        ensure!(
            program.image.section_at(source.rva, 16)?.name == source.section,
            "GUID section mismatch"
        );
        let reference = GuidOccurrence {
            location: program.location(source.rva)?,
            guid: source.guid,
            file_offset: source.file_offset,
        };
        ensure!(
            occurrences.contains(&reference),
            "imported GUID reference not recovered from bytes"
        );
    }
    Ok(())
}

fn imported_location(program: &Program, va: &str, rva: &str) -> Result<(Location, u64)> {
    let va = number(va)?;
    let rva = number(rva)?;
    let base = va.checked_sub(rva).context("negative imported base")?;
    ensure!(
        base == program.image.image_base || base == program.image.default_base(),
        "imported VA/RVA mapping mismatch"
    );
    ensure!(
        program.image.section_at(rva, 1)?.executable(),
        "function annotation outside executable section"
    );
    Ok((program.location(rva)?, va))
}

fn read_annotations(
    reader: &Reader,
    project: &mut Project,
    paths: &BTreeMap<String, ProgramId>,
) -> Result<()> {
    let (records, index): (Vec<LegacyAnnotation>, _) = reader.index("annotations.json")?;
    let mut seen = BTreeSet::new();
    for record in records {
        let program = lookup_path(project, paths, &record.image)?;
        ensure!(
            program.image.artifact.sha256 == record.sha256,
            "annotation source hash mismatch"
        );
        let (location, source_va) = imported_location(program, &record.va, &record.rva)?;
        ensure!(
            seen.insert(location.clone()),
            "conflicting imported annotation"
        );
        ensure!(
            !record.name.is_empty() && !record.evidence.is_empty(),
            "annotation lacks name or provenance"
        );
        project.annotations.push(Annotation {
            location,
            source_va,
            analyst_name: record.name,
            comment: record.comment,
            evidence: record.evidence,
            source_index: index.clone(),
        });
    }
    project
        .annotations
        .sort_by(|a, b| a.location.cmp(&b.location));
    project.imported_indexes.push(index);
    Ok(())
}

fn read_queue(
    reader: &Reader,
    project: &mut Project,
    paths: &BTreeMap<String, ProgramId>,
) -> Result<()> {
    let (queue, index): (Vec<LegacyQueue>, _) = reader.index("analysis-queue.json")?;
    ensure!(
        queue.len() == paths.len(),
        "analysis queue coverage mismatch"
    );
    let mut seen = BTreeSet::new();
    for record in queue {
        let mut candidates = paths
            .iter()
            .filter(|(path, _)| Path::new(&record.file_path).ends_with(path));
        let (_, id) = candidates.next().context("unknown queue image")?;
        ensure!(
            candidates.next().is_none() && seen.insert(id.clone()),
            "ambiguous or duplicate queue image"
        );
        let program = project.programs.get_mut(id).context("unknown program")?;
        let module = project
            .modules
            .get(&program.image.module)
            .context("unknown queue module")?;
        ensure!(
            record.sha256 == program.image.artifact.sha256
                && record.guid == module.guid
                && record.module == module.name
                && record.bits == program.image.bits
                && number(&record.image_base)? == program.image.image_base,
            "analysis queue identity mismatch"
        );
        program.imported_queue_status = Some(record.status);
    }
    project.imported_indexes.push(index);
    Ok(())
}

fn read_inventory_file(reader: &Reader, project: &mut Project, name: &str) -> Result<()> {
    let (inventory, index): (LegacyInventory, _) = reader.index(name)?;
    ensure!(
        inventory.schema == 1 && inventory.analysis_level <= 4,
        "unsupported inventory"
    );
    let mut candidates = project.programs.values().filter(|p| {
        p.image.artifact.sha256 == inventory.sha256
            && project
                .modules
                .get(&p.image.module)
                .is_some_and(|m| m.name == inventory.module)
    });
    let program = candidates
        .next()
        .context("unknown function inventory image")?;
    ensure!(
        candidates.next().is_none(),
        "ambiguous function inventory image"
    );
    let mut seen: BTreeSet<_> = project
        .functions
        .iter()
        .map(|f| f.location.clone())
        .collect();
    let mut functions = Vec::new();
    for record in inventory.functions {
        let (location, source_va) = imported_location(program, &record.va, &record.rva)?;
        ensure!(
            seen.insert(location.clone()),
            "duplicate function inventory entry"
        );
        functions.push(FunctionRecord {
            location,
            discovered_name: record.name,
            analysis_level: inventory.analysis_level,
            source_va,
            source_index: index.clone(),
        });
    }
    project.functions.extend(functions);
    project.imported_indexes.push(index);
    Ok(())
}

fn read_inventory(reader: &Reader, project: &mut Project) -> Result<()> {
    let mut names = Vec::new();
    for entry in fs::read_dir(reader.resolve("reverse-analysis")?)? {
        let entry = entry?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("invalid inventory filename"))?;
        if name.ends_with("-functions.json") {
            ensure!(
                entry.file_type()?.is_file(),
                "inventory must be a regular file"
            );
            names.push(name);
        }
    }
    names.sort();
    for name in names {
        read_inventory_file(reader, project, &name)?;
    }
    project
        .functions
        .sort_by(|a, b| a.location.cmp(&b.location));
    Ok(())
}

fn publication(
    project: &Project,
    paths: &BTreeMap<String, ProgramId>,
    record: LegacyPublication,
    index: &Artifact,
) -> Result<PublicationEvidence> {
    let p = &record.provider;
    let program = lookup_path(project, paths, &p.image)?;
    ensure!(
        record.relation == "requires_ppi_installed_by"
            && record.guid == p.guid
            && record.target == p.module
            && program.image.module == p.module,
        "publication identity mismatch"
    );
    ensure!(
        project.same_phase(&record.source, Phase::Pei)
            && project.same_phase(&record.target, Phase::Pei)
            && project.modules[&p.module].name == p.module_name,
        "publication phase mismatch"
    );
    ensure!(
        project
            .dependencies
            .iter()
            .any(|d| d.module == record.source
                && d.expression.phase == Phase::Pei
                && d.expression
                    .tokens
                    .iter()
                    .any(|t| t.operation == Operation::Push(record.guid))),
        "published GUID not present in consumer DEPEX"
    );
    let (descriptor, template) = match (&p.descriptor, &p.descriptor_template) {
        (Some(va), None) => (va, false),
        (None, Some(va)) => (va, true),
        _ => anyhow::bail!("ambiguous descriptor address"),
    };
    let location = program.original_va(number(descriptor)?)?;
    let candidate = project
        .ppi_descriptors
        .iter()
        .find(|c| c.location == location && c.guid == record.guid)
        .context("reported PPI descriptor not recovered from binary")?;
    if let Some(guid_va) = &p.guid_va {
        ensure!(
            program.original_va(number(guid_va)?)? == candidate.guid_location,
            "descriptor GUID pointer mismatch"
        );
    }
    let recorded = if template {
        p.interface_template.as_deref()
    } else {
        p.interface.as_deref()
    }
    .map(number)
    .transpose()?
    .unwrap_or(0);
    let interface = if recorded == 0 {
        None
    } else {
        Some(program.original_va(recorded)?)
    };
    let interface_evidence = match (candidate.raw_interface_va, recorded) {
        (0, 0) => InterfaceEvidence::NullPointer,
        (0, _) => InterfaceEvidence::RuntimeAssignmentReported,
        (raw, reported) if raw == reported => InterfaceEvidence::StaticPointer,
        _ => anyhow::bail!("descriptor interface pointer conflicts with evidence"),
    };
    let reported_install_site = p
        .install_call
        .as_deref()
        .map(number)
        .transpose()?
        .map(|va| {
            let site = program.original_va(va)?;
            ensure!(
                program.image.section_at(site.rva, 1)?.executable(),
                "reported install site outside code"
            );
            Ok::<_, anyhow::Error>(site)
        })
        .transpose()?;
    ensure!(
        !record.evidence.is_empty() && !p.evidence.is_empty(),
        "publication lacks provenance"
    );
    Ok(PublicationEvidence {
        consumer_module: record.source,
        provider_module: record.target,
        guid: record.guid,
        descriptor: location,
        template,
        interface,
        interface_evidence,
        reported_install_site,
        evidence: record.evidence,
        provider_evidence: p.evidence.clone(),
        source_index: index.clone(),
    })
}

fn read_publications(
    reader: &Reader,
    project: &mut Project,
    paths: &BTreeMap<String, ProgramId>,
) -> Result<()> {
    let (records, index): (Vec<LegacyPublication>, _) = reader.index("verified-ppi-links.json")?;
    let mut publications = Vec::new();
    let mut seen = BTreeSet::new();
    for record in records {
        let value = publication(project, paths, record, &index)?;
        ensure!(
            seen.insert((
                value.consumer_module.clone(),
                value.guid,
                value.descriptor.clone()
            )),
            "duplicate publication evidence"
        );
        publications.push(value);
    }
    project.publications = publications;
    project.imported_indexes.push(index);
    Ok(())
}

pub fn import_workspace(root: &Path, namespace: Option<String>) -> Result<Project> {
    let reader = Reader::new(root)?;
    let (catalog, index): (Catalog, _) = reader.index("catalog.json")?;
    ensure!(catalog.schema == 1, "unsupported source catalog schema");
    relative_path(&catalog.extracted_root)?;
    let original = reader.verified(&catalog.source)?;
    let artifacts = register_artifacts(&reader, &catalog)?;
    let modules = register_modules(&reader, &catalog, &artifacts)?;
    let dependencies = read_dependencies(&reader, &catalog, &artifacts, &modules)?;
    for region in &catalog.regions {
        ensure!(
            artifacts.get(&region.artifact.path) == Some(&region.artifact),
            "unknown ROM region"
        );
        check_origin(
            &reader.verified(&region.artifact)?,
            &original,
            region.rom_offset,
        )?;
    }
    let mut project = Project {
        schema_version: 2,
        id: Project::derive_id(&catalog.source.sha256, namespace.as_deref())?,
        namespace,
        source: catalog.source.clone(),
        extracted_root: catalog.extracted_root.clone(),
        artifacts,
        regions: catalog.regions.clone(),
        modules,
        programs: BTreeMap::new(),
        sections: catalog.sections.clone(),
        dependencies,
        guid_names: catalog.guid_names.clone(),
        guid_occurrences: Vec::new(),
        ppi_descriptors: Vec::new(),
        publications: Vec::new(),
        annotations: Vec::new(),
        functions: Vec::new(),
        imported_indexes: vec![index],
        historical_outputs: Vec::new(),
    };
    let paths = load_programs(&reader, &catalog, &mut project, &original)?;
    check_guid_reference_import(&project, &paths, &catalog.guid_references)?;
    read_annotations(&reader, &mut project, &paths)?;
    read_queue(&reader, &mut project, &paths)?;
    read_inventory(&reader, &mut project)?;
    read_publications(&reader, &mut project, &paths)?;
    project
        .historical_outputs
        .extend(reader.output_index("pseudocode")?);
    project
        .historical_outputs
        .extend(reader.output_index("xrefs")?);
    // Verify that the source indexes did not change while importing.
    for artifact in project
        .imported_indexes
        .iter()
        .chain(&project.historical_outputs)
    {
        reader.verified(artifact)?;
    }
    project.validate()?;
    Ok(project)
}
