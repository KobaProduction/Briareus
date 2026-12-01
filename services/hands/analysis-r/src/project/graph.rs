//! Evidence graph. A GUID reference or descriptor is not an observed CALL.
use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use uuid::Uuid;

use super::{
    depex::{Operation, Phase},
    model::{GuidOccurrence, Location, PpiDescriptor, Program, Project},
};

pub fn scan_guids(
    program: &Program,
    bytes: &[u8],
    known: &HashMap<[u8; 16], Uuid>,
) -> Result<Vec<GuidOccurrence>> {
    let mut result = BTreeSet::new();
    for section in &program.image.sections {
        let start = usize::try_from(section.raw_offset)?;
        let end = usize::try_from(
            section
                .raw_offset
                .checked_add(section.raw_size)
                .context("raw range overflow")?,
        )?;
        let data = bytes.get(start..end).context("section outside binary")?;
        for (index, window) in data.windows(16).enumerate() {
            let key: &[u8; 16] = window.try_into()?;
            if let Some(guid) = known.get(key) {
                let rva = section.rva + index as u64;
                let location = program.location(rva)?;
                ensure!(
                    program.image.file_offset(rva, 16)? == start + index,
                    "GUID mapping mismatch"
                );
                ensure!(result.len() < 100_000, "GUID occurrence limit exceeded");
                result.insert(GuidOccurrence {
                    location,
                    guid: *guid,
                    file_offset: (start + index) as u64,
                });
            }
        }
    }
    Ok(result.into_iter().collect())
}

fn pointer(bytes: &[u8], width: usize) -> u64 {
    match width {
        4 => u32::from_le_bytes(bytes[..4].try_into().expect("bounded pointer")) as u64,
        8 => u64::from_le_bytes(bytes[..8].try_into().expect("bounded pointer")),
        _ => unreachable!("PE pointer width validated"),
    }
}

pub fn scan_ppi_descriptors(
    program: &Program,
    bytes: &[u8],
    occurrences: &[GuidOccurrence],
    required: &BTreeSet<Uuid>,
) -> Result<Vec<PpiDescriptor>> {
    let width = usize::from(program.image.bits / 8);
    let known: BTreeMap<u64, &GuidOccurrence> = occurrences
        .iter()
        .filter(|item| required.contains(&item.guid))
        .map(|item| (program.image.image_base + item.location.rva, item))
        .collect();
    if known.is_empty() {
        return Ok(Vec::new());
    }
    let mut result = BTreeSet::new();
    for section in &program.image.sections {
        let start = usize::try_from(section.raw_offset)?;
        let end = usize::try_from(section.raw_offset + section.raw_size)?;
        let data = bytes
            .get(start..end)
            .context("descriptor section outside image")?;
        let va = program
            .image
            .image_base
            .checked_add(section.rva)
            .context("descriptor base overflow")?;
        let first = ((width as u64 - va % width as u64) % width as u64) as usize;
        for offset in (first..data.len().saturating_sub(3 * width - 1)).step_by(width) {
            let flags = pointer(&data[offset..], width);
            // EFI_PEI_PPI_DESCRIPTOR_PPI, optional PIC, TERMINATE_LIST.
            if flags & 0x10 == 0 || flags & !0x80000011 != 0 {
                continue;
            }
            let guid_va = pointer(&data[offset + width..], width);
            let Some(guid) = known.get(&guid_va) else {
                continue;
            };
            let rva = section.rva + offset as u64;
            ensure!(
                program.image.file_offset(rva, (3 * width) as u64)? == start + offset,
                "descriptor mapping mismatch"
            );
            let interface = pointer(&data[offset + 2 * width..], width);
            result.insert(PpiDescriptor {
                location: program.location(rva)?,
                guid: guid.guid,
                guid_location: guid.location.clone(),
                flags,
                raw_interface_va: interface,
            });
        }
    }
    Ok(result.into_iter().collect())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Relation {
    PredicateOperand,
    Before,
    After,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    SamePhase,
    DxeProtocolVisibilityUnverified,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Evidence {
    FileGuid,
    EmbeddedGuid { location: Location },
    PpiDescriptor { location: Location },
    ImportedPublication { descriptor: Location },
}

#[derive(Clone, Debug, Serialize)]
pub struct Candidate {
    pub module: String,
    pub scope: Scope,
    pub same_extracted_container: bool,
    pub evidence: Vec<Evidence>,
}

#[derive(Clone, Debug, Serialize)]
pub struct Requirement {
    pub source_module: String,
    pub depex_path: String,
    pub phase: Phase,
    pub token_offset: u32,
    pub guid: Uuid,
    pub relation: Relation,
    pub mandatory_positive: bool,
    pub candidates: Vec<Candidate>,
}

fn scope(
    project: &Project,
    consumer: &str,
    module: &str,
    phase: Phase,
    relation: Relation,
) -> Option<Scope> {
    if project.same_phase(module, phase) {
        Some(Scope::SamePhase)
    } else if phase == Phase::Mm
        && relation == Relation::PredicateOperand
        && project.same_phase(module, Phase::Dxe)
        && project
            .modules
            .get(consumer)
            .is_some_and(|m| matches!(m.ffs_type, 10 | 12 | 13))
    {
        Some(Scope::DxeProtocolVisibilityUnverified)
    } else {
        None
    }
}

pub fn requirements(project: &Project) -> Result<Vec<Requirement>> {
    let mut occurrences: BTreeMap<Uuid, Vec<&GuidOccurrence>> = BTreeMap::new();
    let mut descriptors: BTreeMap<Uuid, Vec<&PpiDescriptor>> = BTreeMap::new();
    for item in &project.guid_occurrences {
        occurrences.entry(item.guid).or_default().push(item);
    }
    for item in &project.ppi_descriptors {
        descriptors.entry(item.guid).or_default().push(item);
    }
    let mut result = Vec::new();
    let mut evidence_total = 0_usize;
    for dependency in &project.dependencies {
        let phase = dependency.expression.phase;
        let mandatory = dependency.expression.mandatory_positive()?;
        for token in &dependency.expression.tokens {
            let (guid, relation) = match token.operation {
                Operation::Push(guid) => (guid, Relation::PredicateOperand),
                Operation::Before(guid) => (guid, Relation::Before),
                Operation::After(guid) => (guid, Relation::After),
                _ => continue,
            };
            let mut candidates: BTreeMap<String, Candidate> = BTreeMap::new();
            let mut add = |module: &str, evidence: Evidence| {
                if module == dependency.module {
                    return;
                }
                let Some(scope) = scope(project, &dependency.module, module, phase, relation)
                else {
                    return;
                };
                let candidate = candidates
                    .entry(module.to_owned())
                    .or_insert_with(|| Candidate {
                        module: module.to_owned(),
                        scope,
                        same_extracted_container: std::path::Path::new(module).parent()
                            == std::path::Path::new(&dependency.module).parent(),
                        evidence: Vec::new(),
                    });
                if !candidate.evidence.contains(&evidence) {
                    candidate.evidence.push(evidence);
                }
            };
            if relation == Relation::PredicateOperand {
                for item in occurrences.get(&guid).into_iter().flatten() {
                    let module = &project.program(&item.location.program_id)?.image.module;
                    add(
                        module,
                        Evidence::EmbeddedGuid {
                            location: item.location.clone(),
                        },
                    );
                }
                if phase == Phase::Pei {
                    for item in descriptors.get(&guid).into_iter().flatten() {
                        let module = &project.program(&item.location.program_id)?.image.module;
                        add(
                            module,
                            Evidence::PpiDescriptor {
                                location: item.location.clone(),
                            },
                        );
                    }
                    for item in &project.publications {
                        if item.consumer_module == dependency.module && item.guid == guid {
                            add(
                                &item.provider_module,
                                Evidence::ImportedPublication {
                                    descriptor: item.descriptor.clone(),
                                },
                            );
                        }
                    }
                }
            } else {
                for module in project
                    .modules
                    .values()
                    .filter(|module| module.guid == guid)
                {
                    add(&module.id, Evidence::FileGuid);
                }
            }
            let count: usize = candidates.values().map(|c| c.evidence.len()).sum();
            evidence_total = evidence_total
                .checked_add(count)
                .context("graph size overflow")?;
            ensure!(
                result.len() < 100_000 && evidence_total <= 1_000_000,
                "dependency evidence graph exceeds limit"
            );
            result.push(Requirement {
                source_module: dependency.module.clone(),
                depex_path: dependency.artifact.path.clone(),
                phase,
                token_offset: token.offset,
                guid,
                relation,
                mandatory_positive: mandatory.contains(&guid),
                candidates: candidates.into_values().collect(),
            });
        }
    }
    Ok(result)
}
