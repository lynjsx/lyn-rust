//! What a project is: its `lyn.json`, its files, and the `#[...]` that are Lyn's. `native` compiles it.

pub(crate) mod cache_folder;
pub mod diagnostics;
pub mod directives;
pub mod project;
pub mod source_file;

pub use diagnostics::{Diagnostic, DiagnosticSeverity, SourceLoc};
pub use directives::{AdminDirective, AdminPanelType, AuthDirective, FunctionDirectives, PermissionDirective, RateLimitDirective, RouteDirective};
pub(crate) use project::app_title;
pub use project::{CompiledProject, DiscoveredPermission, EndpointEntry, LynConfig, PageEntry, ServerFn};
