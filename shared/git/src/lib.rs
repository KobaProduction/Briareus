//! Shared source-control domain and application contracts.
//! Provider authorization and transport implementations belong to the owning Hands.
pub mod accounts;
pub mod application;
pub mod ci;
pub mod collaboration;
pub mod domain;
pub mod files;
pub mod local_git;
pub mod mcp;
pub mod mutation;
pub mod policy;
pub mod provision;
pub mod read;
pub mod review;
pub mod runtime;
pub mod workflow;
