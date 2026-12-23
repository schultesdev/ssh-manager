//! Lossless `ssh_config` editing, host resolution and merging.
//!
//! - [`Document`]: one file as lines; unchanged lines stay byte-identical.
//!   Blocks (global section, `Host`, `Match`) can be read and edited.
//! - [`ConfigTree`]: the main file plus its `Include`s, with `hosts()`,
//!   `effective()` (what ssh would use, first value wins, with file and
//!   line) and `overridden()`.
//! - [`known_keyword`], [`Document::unknown_keywords`] and
//!   [`Document::risky_lines`]: lints for incoming configs.
//! - [`merge3`]: block-wise three-way merge for the sync.
//!
//! Line indices are 0-based, [`Location::line`] counts from 1. Block indices
//! refer to [`Document::blocks`] and are invalidated by edits that add or
//! remove blocks.

mod doc;
mod keywords;
mod lex;
mod lint;
mod merge;
mod tree;

#[cfg(all(test, unix))]
mod ssh_compare;
#[cfg(test)]
mod testutil;

pub use doc::{BlockInfo, BlockKind, DirectiveInfo, Document, EditError};
pub use keywords::{KeywordClass, known_keyword};
pub use lint::{RiskKind, RiskyLine, UnknownKeyword};
pub use merge::{Conflict, merge3};
pub use tree::{
    ConfigTree, Effective, EffectiveKeyword, EffectiveValue, FileId, FsSource, HostEntry, Location,
    MAX_INCLUDE_DEPTH, Overridden, Source, TreeFile,
};
