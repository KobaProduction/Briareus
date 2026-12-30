//! Native GitHub provider adapter. Shared application policy remains in briareus-git.
pub mod provider;

mod presentation;

impl briareus_git::workflow::HandPresentation for provider::GitHub {
    fn presentation(&self) -> &'static briareus_git::workflow::Presentation {
        &presentation::HAND
    }
}
