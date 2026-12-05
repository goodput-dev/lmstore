//! File readers for external tables (CSV, Parquet, Vortex)

use lmql_core::{Error, Result};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::sync::Arc;

use arrow::datatypes::Schema;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;

use super::arrow_rows;
use super::table::{ColumnInfo, ColumnType, TableSchema};
use crate::exec::Value;

/// A row from a file table
pub type FileRow = HashMap<Cow<'static, str>, Value>;

/// CSV file reader
pub struct CsvReader {
    /// Path to the CSV file
    path: String,
    /// Delimiter character
    delimiter: char,
    /// Whether the file has a header row
    has_header: bool,
    /// Inferred or provided schema
    schema: Option<TableSchema>,
}

impl CsvReader {
    /// Create a new CSV reader
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            delimiter: ',',
            has_header: true,
            schema: None,
        }
    }

    /// Set the delimiter character
    pub fn with_delimiter(mut self, delimiter: char) -> Self {
        self.delimiter = delimiter;
        self
    }

    /// Set whether the file has a header row
    pub fn with_header(mut self, has_header: bool) -> Self {
        self.has_header = has_header;
        self
    }

    /// Set the schema
    pub fn with_schema(mut self, schema: TableSchema) -> Self {
        self.schema = Some(schema);
        self
    }

    /// Infer schema from the first few rows
    // Early return of a borrow followed by mutation needs the unwrap (NLL limitation).
    #[allow(clippy::unnecessary_unwrap)]
    pub fn infer_schema(&mut self) -> Result<&TableSchema> {
        if self.schema.is_some() {
            return Ok(self.schema.as_ref().unwrap());
        }

        let file = File::open(&self.path).map_err(|e| Error::Query {
            reason: format!("Failed to open CSV file '{}': {}", self.path, e),
        })?;

        let reader = BufReader::new(file);
        let mut lines = reader.lines();

        // Read header or generate column names
        let header_line = lines
            .next()
            .ok_or_else(|| Error::Query {
                reason: format!("CSV file '{}' is empty", self.path),
            })?
            .map_err(|e| Error::Query {
                reason: format!("Failed to read CSV header: {}", e),
            })?;

        let column_names: Vec<String> = if self.has_header {
            self.split_line(&header_line)
        } else {
            // Generate column names: col0, col1, col2, ...
            let fields = self.split_line(&header_line);
            (0..fields.len()).map(|i| format!("col{}", i)).collect()
        };

        // Read sample rows to infer types
        let mut sample_rows: Vec<Vec<String>> = Vec::new();
        let max_samples = 100;

        // If no header, include the first line as data
        if !self.has_header {
            sample_rows.push(self.split_line(&header_line));
        }

        for line in lines.take(max_samples).flatten() {
            sample_rows.push(self.split_line(&line));
        }

        // Infer types from sample data
        let mut columns = Vec::new();
        for (i, name) in column_names.iter().enumerate() {
            let column_type = self.infer_column_type(&sample_rows, i);
            columns.push(ColumnInfo::new(name.clone(), column_type, true));
        }

        self.schema = Some(TableSchema::with_columns(columns));
        Ok(self.schema.as_ref().unwrap())
    }

    /// Split a CSV line into fields
    fn split_line(&self, line: &str) -> Vec<String> {
        // Simple CSV parsing (doesn't handle quoted fields with delimiters)
        // TODO: Use proper CSV parser for robust handling
        let mut fields = Vec::new();
        let mut current = String::new();
        let mut in_quotes = false;

        for ch in line.chars() {
            if ch == '"' {
                in_quotes = !in_quotes;
            } else if ch == self.delimiter && !in_quotes {
                fields.push(current.trim().to_string());
                current = String::new();
            } else {
                current.push(ch);
            }
        }
        fields.push(current.trim().to_string());
        fields
    }

    /// Infer the type of a column from sample values
    fn infer_column_type(&self, samples: &[Vec<String>], column_idx: usize) -> ColumnType {
        let mut all_int = true;
        let mut all_float = true;
        let mut all_bool = true;
        let mut has_values = false;

        for row in samples {
            if let Some(value) = row.get(column_idx) {
                let trimmed = value.trim();
                if trimmed.is_empty() {
                    continue;
                }

                has_values = true;

                // Check if integer
                if all_int && trimmed.parse::<i64>().is_err() {
                    all_int = false;
                }

                // Check if float
                if all_float && trimmed.parse::<f64>().is_err() {
                    all_float = false;
                }

                // Check if boolean
                if all_bool {
                    let lower = trimmed.to_lowercase();
                    if lower != "true" && lower != "false" && lower != "1" && lower != "0" {
                        all_bool = false;
                    }
                }
            }
        }

        if !has_values {
            return ColumnType::String;
        }

        if all_int {
            ColumnType::Int64
        } else if all_float {
            ColumnType::Float64
        } else if all_bool {
            ColumnType::Bool
        } else {
            ColumnType::String
        }
    }

    /// Parse a string value according to the column type
    pub fn parse_value(&self, value: &str, column_type: &ColumnType) -> Value {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Value::Null;
        }

        match column_type.inner_type() {
            ColumnType::Int64 => trimmed
                .parse::<i64>()
                .map(Value::Int)
                .unwrap_or_else(|_| Value::String(trimmed.to_string())),
            ColumnType::Float64 => trimmed
                .parse::<f64>()
                .map(Value::Float)
                .unwrap_or_else(|_| Value::String(trimmed.to_string())),
            ColumnType::Bool => {
                let lower = trimmed.to_lowercase();
                match lower.as_str() {
                    "true" | "1" => Value::Bool(true),
                    "false" | "0" => Value::Bool(false),
                    _ => Value::String(trimmed.to_string()),
                }
            }
            ColumnType::Timestamp => {
                // Try parsing as i64 nanoseconds timestamp first, then convert to DateTime
                use chrono::{TimeZone, Utc};
                trimmed
                    .parse::<i64>()
                    .ok()
                    .and_then(|ns| {
                        // Convert nanoseconds to seconds and subsec nanos
                        let secs = ns / 1_000_000_000;
                        let nsecs = (ns % 1_000_000_000) as u32;
                        Utc.timestamp_opt(secs, nsecs).single()
                    })
                    .map(Value::Timestamp)
                    .unwrap_or_else(|| Value::String(trimmed.to_string()))
            }
            ColumnType::Duration => trimmed
                .parse::<i64>()
                .map(Value::Duration)
                .unwrap_or_else(|_| Value::String(trimmed.to_string())),
            _ => Value::String(trimmed.to_string()),
        }
    }

    /// Read all rows from the CSV file
    pub fn read_all(&mut self) -> Result<Vec<FileRow>> {
        // Ensure schema is inferred
        self.infer_schema()?;
        let schema = self.schema.as_ref().unwrap();

        let file = File::open(&self.path).map_err(|e| Error::Query {
            reason: format!("Failed to open CSV file '{}': {}", self.path, e),
        })?;

        let reader = BufReader::new(file);
        let mut lines = reader.lines();

        // Skip header if present
        if self.has_header {
            lines.next();
        }

        let mut rows = Vec::new();
        for line_result in lines {
            let line = line_result.map_err(|e| Error::Query {
                reason: format!("Failed to read CSV line: {}", e),
            })?;

            let fields = self.split_line(&line);
            let mut row = FileRow::new();

            for (i, col_info) in schema.columns.iter().enumerate() {
                let value = fields.get(i).map(|s| s.as_str()).unwrap_or("");
                let parsed = self.parse_value(value, &col_info.column_type);
                row.insert(Cow::Owned(col_info.name.clone()), parsed);
            }

            rows.push(row);
        }

        Ok(rows)
    }

    /// Get the schema (infers if not already done)
    pub fn schema(&mut self) -> Result<&TableSchema> {
        if self.schema.is_none() {
            self.infer_schema()?;
        }
        Ok(self.schema.as_ref().unwrap())
    }

    /// Get the file path
    pub fn path(&self) -> &str {
        &self.path
    }
}

/// Parquet file reader
///
/// Reads Parquet files using the Arrow/Parquet libraries.
pub struct ParquetReader {
    /// Path to the Parquet file
    path: String,
    /// Schema (read from file metadata)
    schema: Option<TableSchema>,
    /// Arrow schema (cached)
    arrow_schema: Option<Arc<Schema>>,
}

impl ParquetReader {
    /// Create a new Parquet reader
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            schema: None,
            arrow_schema: None,
        }
    }

    /// Read schema from the Parquet file
    // Early return of a borrow followed by mutation needs the unwrap (NLL limitation).
    #[allow(clippy::unnecessary_unwrap)]
    pub fn read_schema(&mut self) -> Result<&TableSchema> {
        if self.schema.is_some() {
            return Ok(self.schema.as_ref().unwrap());
        }

        let path = Path::new(&self.path);
        if !path.exists() {
            return Err(Error::Query {
                reason: format!("Parquet file '{}' not found", self.path),
            });
        }

        let file = File::open(path).map_err(|e| Error::Query {
            reason: format!("Failed to open Parquet file '{}': {}", self.path, e),
        })?;

        let builder = ParquetRecordBatchReaderBuilder::try_new(file).map_err(|e| Error::Query {
            reason: format!("Failed to read Parquet file '{}': {}", self.path, e),
        })?;

        let arrow_schema = builder.schema().clone();
        self.schema = Some(arrow_rows::arrow_schema_to_table_schema(&arrow_schema));
        self.arrow_schema = Some(arrow_schema);

        Ok(self.schema.as_ref().unwrap())
    }

    /// Read all rows from the Parquet file
    pub fn read_all(&mut self) -> Result<Vec<FileRow>> {
        let path = Path::new(&self.path);
        if !path.exists() {
            return Err(Error::Query {
                reason: format!("Parquet file '{}' not found", self.path),
            });
        }

        let file = File::open(path).map_err(|e| Error::Query {
            reason: format!("Failed to open Parquet file '{}': {}", self.path, e),
        })?;

        let builder = ParquetRecordBatchReaderBuilder::try_new(file).map_err(|e| Error::Query {
            reason: format!("Failed to read Parquet file '{}': {}", self.path, e),
        })?;

        let arrow_schema = builder.schema().clone();
        let reader = builder.build().map_err(|e| Error::Query {
            reason: format!("Failed to build Parquet reader for '{}': {}", self.path, e),
        })?;

        let mut rows = Vec::new();

        for batch_result in reader {
            let batch = batch_result.map_err(|e| Error::Query {
                reason: format!("Failed to read Parquet batch from '{}': {}", self.path, e),
            })?;

            rows.extend(arrow_rows::batch_to_rows(&batch));
        }

        // Cache schema if not already done
        if self.schema.is_none() {
            self.schema = Some(arrow_rows::arrow_schema_to_table_schema(&arrow_schema));
            self.arrow_schema = Some(arrow_schema);
        }

        Ok(rows)
    }

    /// Get the schema
    pub fn schema(&mut self) -> Result<&TableSchema> {
        self.read_schema()
    }

    /// Get the file path
    pub fn path(&self) -> &str {
        &self.path
    }
}

/// Vortex file reader
///
/// Reads Vortex files (including lmql v2 segment files) through
/// `vortex-arrow`, so every column type Vortex can export to Arrow is
/// supported. Binary columns (span/trace ids in segment files) are shown as
/// lowercase hex.
pub struct VortexReader {
    /// Path to the Vortex file
    path: String,
    /// Schema (read from file footer)
    schema: Option<TableSchema>,
}

impl VortexReader {
    /// Create a new Vortex reader
    pub fn new(path: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            schema: None,
        }
    }

    fn open(&self) -> Result<vortex::file::VortexFile> {
        use vortex::file::OpenOptionsSessionExt;
        let path = Path::new(&self.path);
        if !path.exists() {
            return Err(Error::Query {
                reason: format!("Vortex file '{}' not found", self.path),
            });
        }
        let bytes = std::fs::read(path).map_err(|e| Error::Query {
            reason: format!("Failed to open Vortex file '{}': {}", self.path, e),
        })?;
        lmql_storage::vortex_io::blocking_session()
            .open_options()
            .open_buffer(vortex::buffer::ByteBuffer::copy_from(bytes))
            .map_err(|e| Error::Query {
                reason: format!("Failed to read Vortex file '{}': {}", self.path, e),
            })
    }

    fn arrow_schema(&self, file: &vortex::file::VortexFile) -> Result<Arc<Schema>> {
        use vortex::arrow::ArrowSessionExt;
        let schema = lmql_storage::vortex_io::blocking_session()
            .arrow()
            .to_arrow_schema(file.dtype())
            .map_err(|e| Error::Query {
                reason: format!("Unsupported Vortex schema in '{}': {}", self.path, e),
            })?;
        Ok(Arc::new(schema))
    }

    /// lmql segment files store ids as integer halves; show them as the hex
    /// strings span queries use. Other files pass through unchanged.
    fn present(
        batch: arrow::record_batch::RecordBatch,
    ) -> Result<arrow::record_batch::RecordBatch> {
        use lmql_storage::columnar::col;
        if batch.schema().index_of(col::TRACE_ID_HI).is_err() {
            return Ok(batch);
        }
        lmql_storage::columnar::ids_to_hex(&batch)
    }

    fn present_schema(schema: &Arc<Schema>) -> Result<Arc<Schema>> {
        let empty = arrow::record_batch::RecordBatch::new_empty(schema.clone());
        Ok(Self::present(empty)?.schema())
    }

    /// Read schema from the Vortex file
    // Early return of a borrow followed by mutation needs the unwrap (NLL limitation).
    #[allow(clippy::unnecessary_unwrap)]
    pub fn read_schema(&mut self) -> Result<&TableSchema> {
        if self.schema.is_some() {
            return Ok(self.schema.as_ref().unwrap());
        }
        let file = self.open()?;
        let schema = self.arrow_schema(&file)?;
        self.schema = Some(arrow_rows::arrow_schema_to_table_schema(
            &Self::present_schema(&schema)?.as_ref().clone(),
        ));
        Ok(self.schema.as_ref().unwrap())
    }

    /// Read all rows from the Vortex file
    pub fn read_all(&mut self) -> Result<Vec<FileRow>> {
        let file = self.open()?;
        let schema = self.arrow_schema(&file)?;
        let reader = file
            .scan()
            .and_then(|scan| {
                scan.into_record_batch_reader(
                    schema.clone(),
                    lmql_storage::vortex_io::blocking_runtime(),
                )
            })
            .map_err(|e| Error::Query {
                reason: format!("Failed to scan Vortex file '{}': {}", self.path, e),
            })?;

        let mut rows = Vec::new();
        for batch in reader {
            let batch = batch.map_err(|e| Error::Query {
                reason: format!("Failed to read Vortex batch from '{}': {}", self.path, e),
            })?;
            rows.extend(arrow_rows::batch_to_rows(&Self::present(batch)?));
        }

        if self.schema.is_none() {
            self.schema = Some(arrow_rows::arrow_schema_to_table_schema(
                &Self::present_schema(&schema)?.as_ref().clone(),
            ));
        }
        Ok(rows)
    }

    /// Get the schema
    pub fn schema(&mut self) -> Result<&TableSchema> {
        self.read_schema()
    }

    /// Get the file path
    pub fn path(&self) -> &str {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arrow::array::{Int64Array, StringArray};
    use arrow::datatypes::{Field, Schema};
    use arrow::record_batch::RecordBatch;
    use parquet::arrow::arrow_writer::ArrowWriter;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[test]
    fn test_csv_infer_schema() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(file, "id,name,age,active").unwrap();
        writeln!(file, "1,Alice,30,true").unwrap();
        writeln!(file, "2,Bob,25,false").unwrap();
        writeln!(file, "3,Charlie,35,true").unwrap();

        let mut reader = CsvReader::new(file.path().to_str().unwrap());
        let schema = reader.infer_schema().unwrap();

        assert_eq!(schema.columns.len(), 4);
        assert_eq!(schema.columns[0].name, "id");
        assert_eq!(schema.columns[0].column_type, ColumnType::Int64);
        assert_eq!(schema.columns[1].name, "name");
        assert_eq!(schema.columns[1].column_type, ColumnType::String);
        assert_eq!(schema.columns[2].name, "age");
        assert_eq!(schema.columns[2].column_type, ColumnType::Int64);
        assert_eq!(schema.columns[3].name, "active");
        assert_eq!(schema.columns[3].column_type, ColumnType::Bool);
    }

    #[test]
    fn test_csv_read_all() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(file, "id,name,score").unwrap();
        writeln!(file, "1,Alice,95.5").unwrap();
        writeln!(file, "2,Bob,87.3").unwrap();

        let mut reader = CsvReader::new(file.path().to_str().unwrap());
        let rows = reader.read_all().unwrap();

        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].get("id"), Some(&Value::Int(1)));
        assert_eq!(
            rows[0].get("name"),
            Some(&Value::String("Alice".to_string()))
        );
        assert_eq!(rows[0].get("score"), Some(&Value::Float(95.5)));
    }

    #[test]
    fn test_csv_no_header() {
        let mut file = NamedTempFile::new().unwrap();
        writeln!(file, "1,Alice,30").unwrap();
        writeln!(file, "2,Bob,25").unwrap();

        let mut reader = CsvReader::new(file.path().to_str().unwrap()).with_header(false);
        let schema = reader.infer_schema().unwrap();

        assert_eq!(schema.columns.len(), 3);
        assert_eq!(schema.columns[0].name, "col0");
        assert_eq!(schema.columns[1].name, "col1");
        assert_eq!(schema.columns[2].name, "col2");
    }

    #[test]
    fn test_parquet_read_schema() {
        // Create a test Parquet file
        let file = NamedTempFile::new().unwrap();

        let schema = Arc::new(Schema::new(vec![
            Field::new("id", arrow::datatypes::DataType::Int64, false),
            Field::new("name", arrow::datatypes::DataType::Utf8, true),
        ]));

        let id_array = Int64Array::from(vec![1, 2, 3]);
        let name_array = StringArray::from(vec!["Alice", "Bob", "Charlie"]);

        let batch = RecordBatch::try_new(
            schema.clone(),
            vec![Arc::new(id_array), Arc::new(name_array)],
        )
        .unwrap();

        let writer_file = std::fs::File::create(file.path()).unwrap();
        let mut writer = ArrowWriter::try_new(writer_file, schema.clone(), None).unwrap();
        writer.write(&batch).unwrap();
        writer.close().unwrap();

        // Read the schema
        let mut reader = ParquetReader::new(file.path().to_str().unwrap());
        let table_schema = reader.read_schema().unwrap();

        assert_eq!(table_schema.columns.len(), 2);
        assert_eq!(table_schema.columns[0].name, "id");
        assert_eq!(table_schema.columns[0].column_type, ColumnType::Int64);
        assert_eq!(table_schema.columns[1].name, "name");
        assert_eq!(table_schema.columns[1].column_type, ColumnType::String);
    }

    #[test]
    fn test_parquet_read_all() {
        // Create a test Parquet file
        let file = NamedTempFile::new().unwrap();

        let schema = Arc::new(Schema::new(vec![
            Field::new("id", arrow::datatypes::DataType::Int64, false),
            Field::new("name", arrow::datatypes::DataType::Utf8, true),
        ]));

        let id_array = Int64Array::from(vec![1, 2, 3]);
        let name_array = StringArray::from(vec!["Alice", "Bob", "Charlie"]);

        let batch = RecordBatch::try_new(
            schema.clone(),
            vec![Arc::new(id_array), Arc::new(name_array)],
        )
        .unwrap();

        let writer_file = std::fs::File::create(file.path()).unwrap();
        let mut writer = ArrowWriter::try_new(writer_file, schema.clone(), None).unwrap();
        writer.write(&batch).unwrap();
        writer.close().unwrap();

        // Read all rows
        let mut reader = ParquetReader::new(file.path().to_str().unwrap());
        let rows = reader.read_all().unwrap();

        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0].get("id"), Some(&Value::Int(1)));
        assert_eq!(
            rows[0].get("name"),
            Some(&Value::String("Alice".to_string()))
        );
        assert_eq!(rows[1].get("id"), Some(&Value::Int(2)));
        assert_eq!(rows[1].get("name"), Some(&Value::String("Bob".to_string())));
        assert_eq!(rows[2].get("id"), Some(&Value::Int(3)));
        assert_eq!(
            rows[2].get("name"),
            Some(&Value::String("Charlie".to_string()))
        );
    }

    fn write_segment_file() -> (tempfile::TempDir, String, lmql_storage::Segment) {
        use lmql_core::{Resource, Span};
        let spans: Vec<Span> = (0..5)
            .map(|i| {
                Span::new(format!("op{}", i), "proj")
                    .with_resource(Resource::new().with_attribute("service.name", "svc"))
                    .with_attribute("k", i as i64)
            })
            .collect();
        let segment = lmql_storage::Segment::new(spans);
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("seg.vortex");
        std::fs::write(&path, segment.serialize().unwrap()).unwrap();
        (dir, path.to_string_lossy().to_string(), segment)
    }

    #[test]
    fn test_vortex_reader_segment_file() {
        let (_dir, path, segment) = write_segment_file();
        let mut reader = VortexReader::new(&path);
        let schema = reader.read_schema().unwrap().clone();
        assert!(schema.columns.iter().any(|c| c.name == "name"));
        assert!(schema
            .columns
            .iter()
            .any(|c| c.name == "start_time_ns" && c.column_type == ColumnType::Timestamp));

        let rows = reader.read_all().unwrap();
        assert_eq!(rows.len(), 5);
        assert_eq!(
            rows[0].get("trace_id"),
            Some(&Value::String(segment.spans[0].trace_id().to_string()))
        );
        assert_eq!(
            rows[0].get("service_name"),
            Some(&Value::String("svc".into()))
        );
        assert!(matches!(
            rows[0].get("start_time_ns"),
            Some(Value::Timestamp(_))
        ));
    }

    #[test]
    fn test_vortex_reader_missing_file() {
        let mut reader = VortexReader::new("/nonexistent/file.vortex");
        assert!(reader.read_all().is_err());
    }

    #[tokio::test]
    async fn test_vortex_source_query() {
        let (_dir, path, _segment) = write_segment_file();
        let storage = std::sync::Arc::new(lmql_storage::MemoryBackend::new());
        let exec = crate::QueryExecutor::new(std::sync::Arc::new(
            crate::exec::ExecutionContext::new(storage),
        ));
        let result = exec
            .execute(&format!("SELECT name, project FROM vortex('{}')", path))
            .await
            .unwrap();
        assert_eq!(result.rows.len(), 5);
        assert_eq!(
            result.rows[0].get("project"),
            Some(&Value::String("proj".into()))
        );
        assert_eq!(
            result.rows[3].get("name"),
            Some(&Value::String("op3".into()))
        );

        let plan = crate::plan::Planner::plan(
            &crate::parser::Parser::parse(&format!("SELECT * FROM vortex('{}')", path)).unwrap(),
        );
        assert!(plan.explain().contains("VortexScan"));
    }
}
