//! Table source and schema types

use serde::{Deserialize, Serialize};

/// Column data type
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ColumnType {
    /// String/text column
    String,
    /// 64-bit integer
    Int64,
    /// 64-bit floating point
    Float64,
    /// Boolean
    Bool,
    /// Timestamp (nanoseconds since epoch)
    Timestamp,
    /// Duration (nanoseconds)
    Duration,
    /// Nullable variant of another type
    Nullable(Box<ColumnType>),
    /// Unknown/dynamic type
    Any,
}

impl ColumnType {
    /// Check if this type is numeric
    pub fn is_numeric(&self) -> bool {
        matches!(
            self,
            ColumnType::Int64 | ColumnType::Float64 | ColumnType::Timestamp | ColumnType::Duration
        )
    }

    /// Get the inner type for nullable columns
    pub fn inner_type(&self) -> &ColumnType {
        match self {
            ColumnType::Nullable(inner) => inner.inner_type(),
            other => other,
        }
    }
}

/// Information about a column in a table
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ColumnInfo {
    /// Column name
    pub name: String,
    /// Column data type
    pub column_type: ColumnType,
    /// Whether the column is nullable
    pub nullable: bool,
}

impl ColumnInfo {
    pub fn new(name: impl Into<String>, column_type: ColumnType, nullable: bool) -> Self {
        Self {
            name: name.into(),
            column_type,
            nullable,
        }
    }
}

/// Schema for a table (list of columns)
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TableSchema {
    /// Columns in the table
    pub columns: Vec<ColumnInfo>,
}

impl TableSchema {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_columns(columns: Vec<ColumnInfo>) -> Self {
        Self { columns }
    }

    /// Add a column to the schema
    pub fn add_column(&mut self, info: ColumnInfo) {
        self.columns.push(info);
    }

    /// Find a column by name
    pub fn find_column(&self, name: &str) -> Option<&ColumnInfo> {
        self.columns.iter().find(|c| c.name == name)
    }

    /// Get column index by name
    pub fn column_index(&self, name: &str) -> Option<usize> {
        self.columns.iter().position(|c| c.name == name)
    }

    /// Get column names
    pub fn column_names(&self) -> Vec<&str> {
        self.columns.iter().map(|c| c.name.as_str()).collect()
    }
}

/// Source of table data
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum TableSource {
    /// Built-in spans table
    Spans,
    /// Built-in traces table
    Traces,
    /// CSV file
    CsvFile {
        path: String,
        schema: Option<TableSchema>,
        /// Delimiter character (default: ',')
        delimiter: char,
        /// Whether the file has a header row
        has_header: bool,
    },
    /// Parquet file
    ParquetFile {
        path: String,
        schema: Option<TableSchema>,
    },
    /// Vortex file
    VortexFile {
        path: String,
        schema: Option<TableSchema>,
    },
}

impl TableSource {
    /// Create a CSV file source with defaults
    pub fn csv(path: impl Into<String>) -> Self {
        TableSource::CsvFile {
            path: path.into(),
            schema: None,
            delimiter: ',',
            has_header: true,
        }
    }

    /// Create a Parquet file source
    pub fn parquet(path: impl Into<String>) -> Self {
        TableSource::ParquetFile {
            path: path.into(),
            schema: None,
        }
    }

    /// Create a Vortex file source
    pub fn vortex(path: impl Into<String>) -> Self {
        TableSource::VortexFile {
            path: path.into(),
            schema: None,
        }
    }

    /// Check if this is a built-in source
    pub fn is_builtin(&self) -> bool {
        matches!(self, TableSource::Spans | TableSource::Traces)
    }

    /// Check if this is a file-based source
    pub fn is_file(&self) -> bool {
        matches!(
            self,
            TableSource::CsvFile { .. }
                | TableSource::ParquetFile { .. }
                | TableSource::VortexFile { .. }
        )
    }

    /// Get the file path if this is a file source
    pub fn file_path(&self) -> Option<&str> {
        match self {
            TableSource::CsvFile { path, .. } => Some(path),
            TableSource::ParquetFile { path, .. } => Some(path),
            TableSource::VortexFile { path, .. } => Some(path),
            _ => None,
        }
    }

    /// Get the schema if known
    pub fn schema(&self) -> Option<&TableSchema> {
        match self {
            TableSource::CsvFile { schema, .. } => schema.as_ref(),
            TableSource::ParquetFile { schema, .. } => schema.as_ref(),
            TableSource::VortexFile { schema, .. } => schema.as_ref(),
            _ => None,
        }
    }
}
