//! Native GitLab provider adapter. Shared application policy remains in briareus-git.
pub mod provider;

mod presentation;

impl briareus_git::workflow::HandPresentation for provider::GitLab {
    fn presentation(&self) -> &'static briareus_git::workflow::Presentation {
        &presentation::HAND
    }
}
