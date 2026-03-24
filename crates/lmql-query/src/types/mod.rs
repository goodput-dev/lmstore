//! Type system for LMQL queries

pub mod checker;
pub mod stream;

pub use checker::TypeChecker;
pub use stream::{Column, DataType, StreamType};
