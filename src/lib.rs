#![doc = include_str!("../README.md")]

pub mod core;
pub mod prelude;

pub use crate::core::{AccessKind, Node, OrdagEngine, OrdagError, TopologyRules};
