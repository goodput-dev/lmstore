//! Stream types for LMQL

use serde::{Deserialize, Serialize};
use std::fmt;

/// The type of a data stream in a query pipeline
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum StreamType {
    /// A stream of individual spans
    SpanStream,
    /// A stream of traces (groups of spans)
    TraceStream,
    /// A table with specific columns (result of aggregation)
    TableStream { columns: Vec<Column> },
    /// A stream of stored records (`events()`, `metrics()`) with fixed
    /// columns plus attributes
    RecordStream { kind: String },
}

impl StreamType {
    /// Create a new span stream type
    pub fn spans() -> Self {
        StreamType::SpanStream
    }

    /// Create a new trace stream type
    pub fn traces() -> Self {
        StreamType::TraceStream
    }

    /// Create a new table stream type
    pub fn table(columns: Vec<Column>) -> Self {
        StreamType::TableStream { columns }
    }

    /// Create a record stream type (`events`, `metrics`)
    pub fn records(kind: impl Into<String>) -> Self {
        StreamType::RecordStream { kind: kind.into() }
    }

    /// Check if this is a record stream
    pub fn is_record_stream(&self) -> bool {
        matches!(self, StreamType::RecordStream { .. })
    }

    /// Check if this is a span stream
    pub fn is_span_stream(&self) -> bool {
        matches!(self, StreamType::SpanStream)
    }

    /// Check if this is a trace stream
    pub fn is_trace_stream(&self) -> bool {
        matches!(self, StreamType::TraceStream)
    }

    /// Check if this is a table stream
    pub fn is_table_stream(&self) -> bool {
        matches!(self, StreamType::TableStream { .. })
    }

    /// Get allowed stages for this stream type
    pub fn allowed_stages(&self) -> &'static [&'static str] {
        match self {
            StreamType::SpanStream => &[
                "where",
                "select",
                "limit",
                "sort",
                "toTraces",
                "summarize",
                "window",
            ],
            StreamType::TraceStream => &["where", "select", "limit", "sort", "summarize", "match"],
            StreamType::TableStream { .. } => &["where", "sort", "limit", "select"],
            StreamType::RecordStream { .. } => &["where", "select", "limit", "sort", "summarize"],
        }
    }

    /// Check if a stage is allowed for this stream type
    pub fn allows_stage(&self, stage: &str) -> bool {
        self.allowed_stages().contains(&stage)
    }
}

impl fmt::Display for StreamType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StreamType::SpanStream => write!(f, "SpanStream"),
            StreamType::TraceStream => write!(f, "TraceStream"),
            StreamType::RecordStream { kind } => write!(f, "RecordStream({})", kind),
            StreamType::TableStream { columns } => {
                write!(f, "TableStream(")?;
                for (i, col) in columns.iter().enumerate() {
                    if i > 0 {
                        write!(f, ", ")?;
                    }
                    write!(f, "{}: {}", col.name, col.data_type)?;
                }
                write!(f, ")")
            }
        }
    }
}

/// A column in a table stream
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Column {
    /// Column name
    pub name: String,
    /// Column data type
    pub data_type: DataType,
}

impl Column {
    pub fn new(name: impl Into<String>, data_type: DataType) -> Self {
        Self {
            name: name.into(),
            data_type,
        }
    }
}

/// Data types for column values
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DataType {
    Int,
    Float,
    String,
    Bool,
    Timestamp,
    Duration,
    Any,
}

impl fmt::Display for DataType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DataType::Int => write!(f, "int"),
            DataType::Float => write!(f, "float"),
            DataType::String => write!(f, "string"),
            DataType::Bool => write!(f, "bool"),
            DataType::Timestamp => write!(f, "timestamp"),
            DataType::Duration => write!(f, "duration"),
            DataType::Any => write!(f, "any"),
        }
    }
}
