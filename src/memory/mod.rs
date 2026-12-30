//! Local, project-scoped memory. This module only accepts visible material
//! explicitly supplied by its caller; it never reads conversation transcripts.
pub mod branches;
pub mod capture_model;
pub mod capture_runtime;
pub mod capture_store;
pub mod codebase;
mod codebase_context;
mod codebase_graph;
mod codebase_rust;
mod codebase_syntax;
pub mod context;
pub mod events;
pub mod lifecycle;
pub mod model;
pub mod observer;
pub mod observer_certify;
pub mod observer_model;
pub mod observer_store;
pub mod provider;
pub mod retrieval;
pub mod scope;
pub mod store;
pub mod worker;
#[cfg(windows)]
pub(crate) mod worker_host;
mod worker_ipc;

pub use model::SaveInput;
pub use scope::Scope;
pub use store::MemoryStore;

// Keep existing opt-outs and database overrides effective after the rename.
pub(crate) fn env_var_os(name: &str) -> Option<std::ffi::OsString> {
    std::env::var_os(name).or_else(|| {
        name.strip_prefix("CDX_MEM_")
            .and_then(|suffix| std::env::var_os(format!("CODEX_MEMORY_{suffix}")))
    })
}

pub(crate) fn env_var(name: &str) -> std::result::Result<String, std::env::VarError> {
    env_var_os(name)
        .ok_or(std::env::VarError::NotPresent)?
        .into_string()
        .map_err(std::env::VarError::NotUnicode)
}
