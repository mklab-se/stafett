//! The memory model behind `stafett`.
//!
//! A memory is a Markdown file with SKILL.md-style frontmatter ([`memory`]):
//! `name`, a "use when" `description` that the router matches intents
//! against, Stafett's lifecycle fields, a body that is always the coherent
//! current truth, and a change log appendix that says which harness did
//! what. [`mask`] keeps secrets out, [`store`] says where one user's
//! memories live. No HTTP, AI or CLI code here.

pub mod config;
pub mod error;
pub mod mask;
pub mod memory;
pub mod paths;
pub mod store;

pub use error::{Error, Result};
pub use memory::{Front, Kind, LogLine, Memory, Repeat};
pub use store::{Cond, DirStore, MemoryStore, StoreError, Stored};
