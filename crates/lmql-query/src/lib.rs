//! LMQL Query Engine
//!
//! This crate provides the complete query engine for LMQL:
//!
//! - **Lexer**: Tokenizes LMQL query strings
//! - **Parser**: Recursive descent parser producing AST
//! - **AST**: Query abstract syntax tree types
//! - **Types**: Stream type system and type checking
//! - **Plan**: Query planning and logical plan generation
//! - **Exec**: Query execution engine

pub mod ast;
pub mod catalog;
pub mod exec;
pub mod lexer;
pub mod parser;
pub mod plan;
pub mod types;

// Re-exports for convenience
pub use ast::{DiffQuery, Expr, Query, Source, Stage};
pub use catalog::{TableRegistry, TableSchema, TableSource};
pub use exec::QueryExecutor;
pub use lexer::{Lexer, Token, TokenKind};
pub use parser::{Parser, QueryOrDiff};
pub use plan::{LogicalPlan, PlanNode, Planner, TimeRange};
pub use types::{StreamType, TypeChecker};
