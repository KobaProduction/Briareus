use super::*;
use crate::{ObservedWorkloadLimits, PidsDefault, PidsSetting};

fn source() -> String {
    format!(
        "services:\n{SERVICE}    image: standalone:approved\n{LEGACY}    memswap_limit: \"32768m\"\n    volumes:\n      - profile:/data\n"
    )
}
fn state() -> ObservedWorkloadLimits {
    ObservedWorkloadLimits {
        cpu_millicores: None,
        memory_mib: 16_384,
        pids_limit: PidsSetting::Default(PidsDefault::Inherited),
        shm_mib: 4096,
    }
}
fn evidence() -> ParityEvidence {
    let sha = Sha256::digest(source().as_bytes()).into();
    ParityEvidence {
        reviewed_recipe: sha,
        deployed_recipe: sha,
        resolved: state(),
        docker_host_config: Some(state()),
    }
}
#[test]
fn observed_unbounded_cpu_and_inherited_pids_are_not_replaced_by_caps() {
    let seed = seed_unchanged(&source(), &evidence()).unwrap();
    let expected =
        format!("{OWNER}    cpus: \"0\"\n    mem_limit: \"16384m\"\n    shm_size: \"4096m\"\n");
    assert_eq!(seed.recipe, source().replace(LEGACY, &expected));
    assert_ne!(seed.pinned_shape, [0; 32]);
}
#[test]
fn user_cannot_substitute_effective_cgroup_pid_count_for_docker_declaration() {
    let baseline = evidence();
    let guessed = ObservedWorkloadLimits {
        pids_limit: PidsSetting::Count(62513),
        ..state()
    };
    let mismatch = ParityEvidence {
        docker_host_config: Some(guessed),
        ..baseline
    };
    assert!(matches!(
        seed_unchanged(&source(), &mismatch),
        Err(Refusal::DeclarationMismatch)
    ));
}
#[test]
fn unknown_docker_declaration_cannot_seed() {
    let missing = ParityEvidence {
        docker_host_config: None,
        ..evidence()
    };
    assert!(matches!(
        seed_unchanged(&source(), &missing),
        Err(Refusal::UnknownDeclaration)
    ));
}
#[test]
fn explicit_unlimited_pid_setting_is_distinct_from_inheritance() {
    let unlimited = ObservedWorkloadLimits {
        pids_limit: PidsSetting::Default(PidsDefault::Unlimited),
        ..state()
    };
    let evidence = ParityEvidence {
        resolved: unlimited.clone(),
        docker_host_config: Some(unlimited),
        ..evidence()
    };
    let seed = seed_unchanged(&source(), &evidence).unwrap();
    assert!(seed.recipe.contains("\n    pids_limit: -1\n"));
    assert!(!seed.recipe.contains("pids_limit: 62513"));
}
#[test]
fn absent_legacy_marker_or_different_repo_content_refuse_to_seed() {
    let changed = source().replace("standalone:approved", "standalone:changed");
    assert!(matches!(
        seed_unchanged(&changed, &evidence()),
        Err(Refusal::UnrecognizedSource)
    ));
    let e = ParityEvidence {
        deployed_recipe: [0; 32],
        ..evidence()
    };
    assert!(matches!(
        seed_unchanged(&source(), &e),
        Err(Refusal::UnrecognizedSource)
    ));
}

#[test]
fn explicit_zero_pids_is_never_equated_with_an_omitted_docker_declaration() {
    let zero = ObservedWorkloadLimits {
        pids_limit: PidsSetting::Default(PidsDefault::Zero),
        ..state()
    };
    let not_equivalent = ParityEvidence {
        resolved: zero.clone(),
        ..evidence()
    };
    assert!(matches!(
        seed_unchanged(&source(), &not_equivalent),
        Err(Refusal::DeclarationMismatch)
    ));
}
#[test]
fn matching_explicit_zero_is_preserved_as_zero() {
    let zero = ObservedWorkloadLimits {
        pids_limit: PidsSetting::Default(PidsDefault::Zero),
        ..state()
    };
    let exact = ParityEvidence {
        resolved: zero.clone(),
        docker_host_config: Some(zero),
        ..evidence()
    };
    let seed = seed_unchanged(&source(), &exact).unwrap();
    assert!(seed.recipe.contains("\n    pids_limit: 0\n"));
}
