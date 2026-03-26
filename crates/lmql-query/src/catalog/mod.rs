//! Table catalog and registry
//!
//! This module provides support for external tables (CSV, Parquet)
//! and built-in tables (spans, traces).

mod file_reader;
mod registry;
mod table;

pub use file_reader::{CsvReader, ParquetReader};
pub use registry::TableRegistry;
pub use table::{ColumnInfo, TableSchema, TableSource};
