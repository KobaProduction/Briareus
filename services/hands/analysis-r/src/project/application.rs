//! Application operations over typed project data and repository ports.
use anyhow::{Result, ensure};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

use super::{
    depex::{Evaluation, Phase},
    graph::{self, Evidence, Relation, Requirement},
    model::{AddressSpace, Digest, ProgramId, Project, ProjectId, ProjectedAnnotation},
};
use uuid::Uuid;

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Revision {
    pub project_id: ProjectId,
    pub revision: Digest,
}

pub trait ProjectRepository {
    fn save(&self, project: &Project) -> Result<Revision>;
    fn load(&self, revision: &Revision) -> Result<Project>;
}

#[derive(Serialize)]
pub struct Summary {
    pub artifacts: usize,
    pub modules: usize,
    pub programs: usize,
    pub dependencies: usize,
    pub guid_occurrences: usize,
    pub ppi_descriptor_candidates: usize,
    pub imported_publications: usize,
    pub annotations: usize,
    pub imported_discovered_functions: usize,
    pub historical_outputs: usize,
    pub predicate_operands: usize,
    pub ordering_constraints: usize,
    pub candidate_relations: usize,
    pub operands_without_candidates: usize,
}

pub fn summary(project: &Project) -> Result<Summary> {
    let requirements = graph::requirements(project)?;
    Ok(Summary {
        artifacts: project.artifacts.len(),
        modules: project.modules.len(),
        programs: project.programs.len(),
        dependencies: project.dependencies.len(),
        guid_occurrences: project.guid_occurrences.len(),
        ppi_descriptor_candidates: project.ppi_descriptors.len(),
        imported_publications: project.publications.len(),
        annotations: project.annotations.len(),
        imported_discovered_functions: project.functions.len(),
        historical_outputs: project.historical_outputs.len(),
        predicate_operands: requirements
            .iter()
            .filter(|r| r.relation == Relation::PredicateOperand)
            .count(),
        ordering_constraints: requirements
            .iter()
            .filter(|r| r.relation != Relation::PredicateOperand)
            .count(),
        candidate_relations: requirements.iter().map(|r| r.candidates.len()).sum(),
        operands_without_candidates: requirements
            .iter()
            .filter(|r| r.candidates.is_empty())
            .count(),
    })
}

pub fn register(
    repository: &impl ProjectRepository,
    project: &Project,
) -> Result<(Revision, Summary)> {
    let stats = summary(project)?;
    let reference = repository.save(project)?;
    // Verify the published revision, not merely a successful write.
    let restored = repository.load(&reference)?;
    ensure!(
        serde_json::to_vec(&restored)? == serde_json::to_vec(project)?,
        "project revision readback differs"
    );
    Ok((reference, stats))
}

#[derive(Serialize)]
pub struct ModuleGraph {
    pub source_module: String,
    pub requirements: Vec<Requirement>,
    pub imported_publications: usize,
    pub descriptor_backed_operands: usize,
    pub predicate_evaluation: BTreeMap<String, String>,
}

pub fn module_graph(
    project: &Project,
    module: &str,
    phase: Phase,
    installed: &BTreeSet<Uuid>,
) -> Result<ModuleGraph> {
    ensure!(
        project.same_phase(module, phase),
        "module not registered in requested phase"
    );
    let requirements: Vec<_> = graph::requirements(project)?
        .into_iter()
        .filter(|r| r.source_module == module && r.phase == phase)
        .collect();
    let descriptor_backed_operands = requirements
        .iter()
        .filter(|r| {
            r.candidates.iter().any(|c| {
                c.evidence
                    .iter()
                    .any(|e| matches!(e, Evidence::PpiDescriptor { .. }))
            })
        })
        .count();
    let imported_publications = project
        .publications
        .iter()
        .filter(|p| p.consumer_module == module && phase == Phase::Pei)
        .count();
    let mut evaluations = BTreeMap::new();
    for dep in project
        .dependencies
        .iter()
        .filter(|d| d.module == module && d.expression.phase == phase)
    {
        let value = match dep.expression.evaluate(installed, false)? {
            Evaluation::Ready => "ready_for_supplied_guids",
            Evaluation::Waiting => "predicate_false_for_supplied_guids",
            Evaluation::ScheduleRequired => "schedule_required",
            Evaluation::OrderingConstraint => "ordering_constraint",
        };
        evaluations.insert(dep.artifact.path.clone(), value.to_owned());
    }
    Ok(ModuleGraph {
        source_module: module.to_owned(),
        requirements,
        imported_publications,
        descriptor_backed_operands,
        predicate_evaluation: evaluations,
    })
}

#[derive(Serialize)]
pub struct ProgramProjection<'a> {
    pub address_space: AddressSpace,
    pub annotations: Vec<ProjectedAnnotation<'a>>,
}

pub fn project_annotations<'a>(
    project: &'a Project,
    program: &ProgramId,
    base: u64,
) -> Result<ProgramProjection<'a>> {
    let address_space = project.program(program)?.address_space(base)?;
    let annotations = project.annotation_projection(program, base)?;
    Ok(ProgramProjection {
        address_space,
        annotations,
    })
}
