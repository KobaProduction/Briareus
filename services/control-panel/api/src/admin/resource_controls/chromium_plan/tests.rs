use super::*;
fn limits() -> Limits {
    Limits {
        cpu_millicores: 1250,
        memory_mib: 1536,
        pids_limit: 512,
        shm_mib: 128,
    }
}
fn baseline() -> String {
    format!(
        "services:\n{SERVICE}    image: chromium:approved\n{OWNER}{}    volumes:\n      - profile:/data\n",
        block(&(&limits()).into())
    )
}
fn authority() -> Source {
    Source {
        site: Site::Morshansk,
        current: (&limits()).into(),
        approved_shape: reviewed_shape(&baseline(), &(&limits()).into()).unwrap(),
    }
}
#[test]
fn patch_changes_exactly_four_values_and_no_profile_or_image() {
    let before = baseline();
    let next = Limits {
        cpu_millicores: 2500,
        memory_mib: 2048,
        pids_limit: 1000,
        shm_mib: 256,
    };
    let rendered = patch(&authority(), &before, &next).unwrap();
    assert_eq!(
        rendered,
        before.replace(&block(&(&limits()).into()), &block(&(&next).into()))
    );
    assert_eq!(
        reviewed_shape(&rendered, &(&next).into()).unwrap(),
        authority().approved_shape
    );
    assert_ne!(Site::Tambov.path(), Site::Morshansk.path());
}
#[test]
fn compose_drift_and_legacy_placeholders_fail_closed() {
    let next = Limits {
        memory_mib: 2048,
        ..limits()
    };
    let raw = baseline();
    for invalid in [
        raw.replace("approved", "other"),
        raw.replace("1536m", "${CHROMIUM_MEMORY_LIMIT:?}"),
        raw.replace(OWNER, ""),
        raw.replace("volumes:", "mem_limit: \"999m\"\n    volumes:"),
    ] {
        assert_eq!(
            patch(&authority(), &invalid, &next),
            Err(Refusal::UnrecognizedSource)
        );
    }
}
#[test]
fn invalid_limits_or_no_op_never_produce_a_patch() {
    let bad = Limits {
        shm_mib: 16_384,
        ..limits()
    };
    assert_eq!(
        patch(&authority(), &baseline(), &bad),
        Err(Refusal::InvalidLimits)
    );
    assert_eq!(
        patch(&authority(), &baseline(), &limits()),
        Err(Refusal::NoChange)
    );
}
