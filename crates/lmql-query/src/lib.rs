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
pub mod exec;
pub mod lexer;
pub mod parser;
pub mod plan;
pub mod types;

// Re-exports for convenience
pub use ast::{Expr, Query, Source, Stage};
pub use exec::QueryExecutor;
pub use lexer::{Lexer, Token, TokenKind};
pub use parser::Parser;
pub use plan::{LogicalPlan, Planner};
pub use types::{StreamType, TypeChecker};
