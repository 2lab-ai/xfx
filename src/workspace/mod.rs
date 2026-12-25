//! The workspace: which real directories a turn may look at, how a requested
//! path becomes a proven one, and what the project has said about itself.
//!
//! This module owns the security boundary for every read xfx performs. It has
//! no opinion about *what* is read -- that belongs to [`crate::tools`] -- only
//! about where.
//!
//! [`context`] sits on the same boundary from the other side: it decides which
//! `AGENTS.md` files a turn may deliver to the model, and it is deliberately
//! narrower than the read scope, because a directory the user added to the
//! session must not also become a source of instructions.
//!
//! [`access`] is which directories those are besides the workspace: the ones
//! `/workspace` saves in the profile.

pub mod access;
pub mod context;
pub(crate) mod owners;
pub mod path;

pub use context::{
    ContextLimits, ContextOmission, ContextScopeKind, ContextSection, OmissionReason,
    ProjectContext, CONTEXT_FILE_NAME, CONTEXT_GUIDANCE, PROJECT_NOTE,
};
pub use path::{
    fold_case, is_ignored_directory, is_protected_write_directory, AccessScope, PathError, Reach,
    ResolvedPath, IGNORED_DIRECTORY_NAMES, OUTSIDE_HELP, PROTECTED_WRITE_DIRECTORY_NAMES,
};
