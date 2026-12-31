use super::*;

#[test]
fn github_agent_permission_denial_is_a_rejection_not_a_hand_failure() {
    let denial = classify_github_agent_denial(Provider::GitHub, HandError::Forbidden);
    assert!(denial.is_caller_rejection());
    assert!(matches!(denial.root_cause(), HandError::Forbidden));
    assert_eq!(denial.to_string(), HandError::Forbidden.to_string());

    for error in [
        HandError::Transport,
        HandError::UpstreamStatus(503),
        HandError::InvalidResponse,
        HandError::Unauthorized,
    ] {
        assert!(!classify_github_agent_denial(Provider::GitHub, error).is_caller_rejection());
    }
    assert!(
        !classify_github_agent_denial(Provider::GitLab, HandError::Forbidden).is_caller_rejection()
    );
}
