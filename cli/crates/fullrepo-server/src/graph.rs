//! M — Repository Map & Code Dependency Graph (docs/AI-NATIVE-M-CONTRACT.md).

mod api;
mod build;
mod cache;
mod facts;
pub mod lang;
pub mod model;
mod query;
mod runtime;
mod store;

pub(crate) use api::routes;
pub(crate) use runtime::Runtime;
pub use runtime::{build_default_tips, cancel_builds, drain_builds, run};
