//! File readers for external tables (CSV, Parquet)

use lmql_core::{Error, Result};
use std::borrow::Cow;
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::Path;
use std::sync::Arc;

use arrow::array::*;
use arrow::datatypes::{DataType, Schema};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;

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

    /// Convert Arrow DataType to our ColumnType
    fn arrow_type_to_column_type(dt: &DataType) -> ColumnType {
        match dt {
            DataType::Boolean => ColumnType::Bool,
            DataType::Int8
            | DataType::Int16
            | DataType::Int32
            | DataType::Int64
            | DataType::UInt8
            | DataType::UInt16
            | DataType::UInt32
            | DataType::UInt64 => ColumnType::Int64,
            DataType::Float16 | DataType::Float32 | DataType::Float64 => ColumnType::Float64,
            DataType::Utf8 | DataType::LargeUtf8 => ColumnType::String,
            DataType::Timestamp(_, _) => ColumnType::Timestamp,
            DataType::Duration(_) => ColumnType::Duration,
            DataType::Date32 | DataType::Date64 => ColumnType::Timestamp,
            _ => ColumnType::String, // Fallback to string for unsupported types
        }
    }

    /// Convert Arrow schema to TableSchema
    fn arrow_schema_to_table_schema(schema: &Schema) -> TableSchema {
        let columns = schema
            .fields()
            .iter()
            .map(|field| ColumnInfo {
                name: field.name().clone(),
                column_type: Self::arrow_type_to_column_type(field.data_type()),
                nullable: field.is_nullable(),
            })
            .collect();
        TableSchema::with_columns(columns)
    }

    /// Extract value from Arrow array at given index
    fn extract_value(array: &dyn Array, idx: usize) -> Value {
        if array.is_null(idx) {
            return Value::Null;
        }

        match array.data_type() {
            DataType::Boolean => {
                let arr = array.as_any().downcast_ref::<BooleanArray>().unwrap();
                Value::Bool(arr.value(idx))
            }
            DataType::Int8 => {
                let arr = array.as_any().downcast_ref::<Int8Array>().unwrap();
                Value::Int(arr.value(idx) as i64)
            }
            DataType::Int16 => {
                let arr = array.as_any().downcast_ref::<Int16Array>().unwrap();
                Value::Int(arr.value(idx) as i64)
            }
            DataType::Int32 => {
                let arr = array.as_any().downcast_ref::<Int32Array>().unwrap();
                Value::Int(arr.value(idx) as i64)
            }
            DataType::Int64 => {
                let arr = array.as_any().downcast_ref::<Int64Array>().unwrap();
                Value::Int(arr.value(idx))
            }
            DataType::UInt8 => {
                let arr = array.as_any().downcast_ref::<UInt8Array>().unwrap();
                Value::Int(arr.value(idx) as i64)
            }
            DataType::UInt16 => {
                let arr = array.as_any().downcast_ref::<UInt16Array>().unwrap();
                Value::Int(arr.value(idx) as i64)
            }
            DataType::UInt32 => {
                let arr = array.as_any().downcast_ref::<UInt32Array>().unwrap();
                Value::Int(arr.value(idx) as i64)
            }
            DataType::UInt64 => {
                let arr = array.as_any().downcast_ref::<UInt64Array>().unwrap();
                Value::Int(arr.value(idx) as i64)
            }
            DataType::Float32 => {
                let arr = array.as_any().downcast_ref::<Float32Array>().unwrap();
                Value::Float(arr.value(idx) as f64)
            }
            DataType::Float64 => {
                let arr = array.as_any().downcast_ref::<Float64Array>().unwrap();
                Value::Float(arr.value(idx))
            }
            DataType::Utf8 => {
                let arr = array.as_any().downcast_ref::<StringArray>().unwrap();
                Value::String(arr.value(idx).to_string())
            }
            DataType::LargeUtf8 => {
                let arr = array.as_any().downcast_ref::<LargeStringArray>().unwrap();
                Value::String(arr.value(idx).to_string())
            }
            DataType::Timestamp(unit, _) => {
                let nanos = match unit {
                    arrow::datatypes::TimeUnit::Second => {
                        let arr = array
                            .as_any()
                            .downcast_ref::<TimestampSecondArray>()
                            .unwrap();
                        arr.value(idx) * 1_000_000_000
                    }
                    arrow::datatypes::TimeUnit::Millisecond => {
                        let arr = array
                            .as_any()
                            .downcast_ref::<TimestampMillisecondArray>()
                            .unwrap();
                        arr.value(idx) * 1_000_000
                    }
                    arrow::datatypes::TimeUnit::Microsecond => {
                        let arr = array
                            .as_any()
                            .downcast_ref::<TimestampMicrosecondArray>()
                            .unwrap();
                        arr.value(idx) * 1_000
                    }
                    arrow::datatypes::TimeUnit::Nanosecond => {
                        let arr = array
                            .as_any()
                            .downcast_ref::<TimestampNanosecondArray>()
                            .unwrap();
                        arr.value(idx)
                    }
                };
                Value::Timestamp(chrono::DateTime::from_timestamp_nanos(nanos))
            }
            DataType::Date32 => {
                let arr = array.as_any().downcast_ref::<Date32Array>().unwrap();
                let days = arr.value(idx);
                let nanos = days as i64 * 24 * 60 * 60 * 1_000_000_000;
                Value::Timestamp(chrono::DateTime::from_timestamp_nanos(nanos))
            }
            DataType::Date64 => {
                let arr = array.as_any().downcast_ref::<Date64Array>().unwrap();
                let millis = arr.value(idx);
                let nanos = millis * 1_000_000;
                Value::Timestamp(chrono::DateTime::from_timestamp_nanos(nanos))
            }
            _ => {
                // For unsupported types, try to get a string representation
                Value::String(format!("{:?}", array.as_any()))
            }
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
        self.schema = Some(Self::arrow_schema_to_table_schema(&arrow_schema));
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

            for row_idx in 0..batch.num_rows() {
                let mut row = FileRow::new();

                for (col_idx, field) in arrow_schema.fields().iter().enumerate() {
                    let column = batch.column(col_idx);
                    let value = Self::extract_value(column.as_ref(), row_idx);
                    row.insert(Cow::Owned(field.name().clone()), value);
                }

                rows.push(row);
            }
        }

        // Cache schema if not already done
        if self.schema.is_none() {
            self.schema = Some(Self::arrow_schema_to_table_schema(&arrow_schema));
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
}
