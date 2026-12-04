//! Table catalog and registry
//!
//! This module provides support for external tables (CSV, Parquet, Vortex)
//! and built-in tables (spans, traces).

pub mod arrow_rows;
mod file_reader;
mod registry;
mod table;

pub use file_reader::{CsvReader, ParquetReader, VortexReader};
pub use registry::TableRegistry;
pub use table::{ColumnInfo, TableSchema, TableSource};
