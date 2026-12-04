//! Table scan operator for external tables (CSV, Parquet, Vortex)

use async_trait::async_trait;
use lmql_core::Result;
use std::borrow::Cow;
use std::sync::Arc;

use crate::catalog::{CsvReader, ParquetReader, TableRegistry, TableSource, VortexReader};
use crate::exec::operators::{Operator, OperatorStats, OperatorTimer};
use crate::exec::Row;

/// Operator that scans rows from a CSV file
pub struct CsvScanOperator {
    /// Path to the CSV file
    path: String,
    /// All rows from the file (loaded on first call)
    rows: Option<Vec<Row>>,
    /// Current batch index
    batch_idx: usize,
    /// Batch size
    batch_size: usize,
    /// Profiling stats
    rows_out: usize,
    timer: OperatorTimer,
}

impl CsvScanOperator {
    pub fn new(path: String) -> Self {
        Self {
            path,
            rows: None,
            batch_idx: 0,
            batch_size: 1000,
            rows_out: 0,
            timer: OperatorTimer::new(),
        }
    }

    /// Load rows from the CSV file
    fn load_rows(&mut self) -> Result<()> {
        if self.rows.is_some() {
            return Ok(());
        }

        self.timer.start();

        let mut reader = CsvReader::new(&self.path);
        let file_rows = reader.read_all()?;

        // Convert FileRows to Rows
        let rows: Vec<Row> = file_rows
            .into_iter()
            .map(|fr| {
                fr.into_iter()
                    .map(|(k, v)| {
                        let key: Cow<'static, str> = match k {
                            Cow::Borrowed(s) => Cow::Owned(s.to_string()),
                            Cow::Owned(s) => Cow::Owned(s),
                        };
                        (key, v)
                    })
                    .collect()
            })
            .collect();

        self.rows = Some(rows);
        self.timer.stop();

        Ok(())
    }
}

#[async_trait]
impl Operator for CsvScanOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        // Load rows on first call
        self.load_rows()?;

        let rows = self.rows.as_ref().unwrap();

        // Calculate batch bounds
        let start = self.batch_idx * self.batch_size;
        if start >= rows.len() {
            return Ok(None);
        }

        self.timer.start();

        let end = (start + self.batch_size).min(rows.len());
        let batch: Vec<Row> = rows[start..end].to_vec();

        self.batch_idx += 1;
        self.rows_out += batch.len();
        self.timer.stop();

        Ok(Some(batch))
    }

    fn stats(&self) -> Option<OperatorStats> {
        Some(OperatorStats {
            rows_in: 0,
            rows_out: self.rows_out,
            elapsed: self.timer.elapsed(),
            details: Some(format!("path=\"{}\"", self.path)),
        })
    }

    fn operator_name(&self) -> &'static str {
        "CsvScan"
    }

    fn operator_type(&self) -> &'static str {
        "CsvScan"
    }
}

/// Operator that scans rows from a Parquet file
pub struct ParquetScanOperator {
    /// Path to the Parquet file
    path: String,
    /// All rows from the file (loaded on first call)
    rows: Option<Vec<Row>>,
    /// Current batch index
    batch_idx: usize,
    /// Batch size
    batch_size: usize,
    /// Profiling stats
    rows_out: usize,
    timer: OperatorTimer,
}

impl ParquetScanOperator {
    pub fn new(path: String) -> Self {
        Self {
            path,
            rows: None,
            batch_idx: 0,
            batch_size: 1000,
            rows_out: 0,
            timer: OperatorTimer::new(),
        }
    }

    /// Load rows from the Parquet file
    fn load_rows(&mut self) -> Result<()> {
        if self.rows.is_some() {
            return Ok(());
        }

        self.timer.start();

        let mut reader = ParquetReader::new(&self.path);
        let file_rows = reader.read_all()?;

        // Convert FileRows to Rows
        let rows: Vec<Row> = file_rows
            .into_iter()
            .map(|fr| {
                fr.into_iter()
                    .map(|(k, v)| {
                        let key: Cow<'static, str> = match k {
                            Cow::Borrowed(s) => Cow::Owned(s.to_string()),
                            Cow::Owned(s) => Cow::Owned(s),
                        };
                        (key, v)
                    })
                    .collect()
            })
            .collect();

        self.rows = Some(rows);
        self.timer.stop();

        Ok(())
    }
}

#[async_trait]
impl Operator for ParquetScanOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        // Load rows on first call
        self.load_rows()?;

        let rows = self.rows.as_ref().unwrap();

        // Calculate batch bounds
        let start = self.batch_idx * self.batch_size;
        if start >= rows.len() {
            return Ok(None);
        }

        self.timer.start();

        let end = (start + self.batch_size).min(rows.len());
        let batch: Vec<Row> = rows[start..end].to_vec();

        self.batch_idx += 1;
        self.rows_out += batch.len();
        self.timer.stop();

        Ok(Some(batch))
    }

    fn stats(&self) -> Option<OperatorStats> {
        Some(OperatorStats {
            rows_in: 0,
            rows_out: self.rows_out,
            elapsed: self.timer.elapsed(),
            details: Some(format!("path=\"{}\"", self.path)),
        })
    }

    fn operator_name(&self) -> &'static str {
        "ParquetScan"
    }

    fn operator_type(&self) -> &'static str {
        "ParquetScan"
    }
}

/// Operator that scans rows from a Vortex file
pub struct VortexScanOperator {
    /// Path to the Vortex file
    path: String,
    /// All rows from the file (loaded on first call)
    rows: Option<Vec<Row>>,
    /// Current batch index
    batch_idx: usize,
    /// Batch size
    batch_size: usize,
    /// Profiling stats
    rows_out: usize,
    timer: OperatorTimer,
}

impl VortexScanOperator {
    pub fn new(path: String) -> Self {
        Self {
            path,
            rows: None,
            batch_idx: 0,
            batch_size: 1000,
            rows_out: 0,
            timer: OperatorTimer::new(),
        }
    }

    /// Load rows from the Vortex file
    fn load_rows(&mut self) -> Result<()> {
        if self.rows.is_some() {
            return Ok(());
        }

        self.timer.start();

        let mut reader = VortexReader::new(&self.path);
        let file_rows = reader.read_all()?;

        // Convert FileRows to Rows
        let rows: Vec<Row> = file_rows
            .into_iter()
            .map(|fr| {
                fr.into_iter()
                    .map(|(k, v)| {
                        let key: Cow<'static, str> = match k {
                            Cow::Borrowed(s) => Cow::Owned(s.to_string()),
                            Cow::Owned(s) => Cow::Owned(s),
                        };
                        (key, v)
                    })
                    .collect()
            })
            .collect();

        self.rows = Some(rows);
        self.timer.stop();

        Ok(())
    }
}

#[async_trait]
impl Operator for VortexScanOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        // Load rows on first call
        self.load_rows()?;

        let rows = self.rows.as_ref().unwrap();

        // Calculate batch bounds
        let start = self.batch_idx * self.batch_size;
        if start >= rows.len() {
            return Ok(None);
        }

        self.timer.start();

        let end = (start + self.batch_size).min(rows.len());
        let batch: Vec<Row> = rows[start..end].to_vec();

        self.batch_idx += 1;
        self.rows_out += batch.len();
        self.timer.stop();

        Ok(Some(batch))
    }

    fn stats(&self) -> Option<OperatorStats> {
        Some(OperatorStats {
            rows_in: 0,
            rows_out: self.rows_out,
            elapsed: self.timer.elapsed(),
            details: Some(format!("path=\"{}\"", self.path)),
        })
    }

    fn operator_name(&self) -> &'static str {
        "VortexScan"
    }

    fn operator_type(&self) -> &'static str {
        "VortexScan"
    }
}

/// Operator that scans rows from a named table in the registry
pub struct TableScanOperator {
    /// Table name
    name: String,
    /// Table registry
    registry: Arc<TableRegistry>,
    /// Inner operator (created on first call)
    inner: Option<Box<dyn Operator>>,
    /// Whether initialization has been attempted
    initialized: bool,
    _timer: OperatorTimer,
}

impl TableScanOperator {
    pub fn new(name: String, registry: Arc<TableRegistry>) -> Self {
        Self {
            name,
            registry,
            inner: None,
            initialized: false,
            _timer: OperatorTimer::new(),
        }
    }

    fn initialize(&mut self) -> Result<()> {
        if self.initialized {
            return Ok(());
        }

        self.initialized = true;

        // Look up the table in the registry
        let source = self
            .registry
            .get(&self.name)
            .ok_or_else(|| lmql_core::Error::Query {
                reason: format!("Unknown table: '{}'", self.name),
            })?;

        // Create the appropriate inner operator
        let inner: Box<dyn Operator> = match source {
            TableSource::Spans | TableSource::Traces => {
                // Should not happen - these should be handled by SpanScan/TraceScan
                return Err(lmql_core::Error::Query {
                    reason: format!(
                        "Built-in table '{}' should use native scan operators",
                        self.name
                    ),
                });
            }
            TableSource::CsvFile { path, .. } => Box::new(CsvScanOperator::new(path)),
            TableSource::ParquetFile { path, .. } => Box::new(ParquetScanOperator::new(path)),
            TableSource::VortexFile { path, .. } => Box::new(VortexScanOperator::new(path)),
        };

        self.inner = Some(inner);
        Ok(())
    }
}

#[async_trait]
impl Operator for TableScanOperator {
    async fn next_batch(&mut self) -> Result<Option<Vec<Row>>> {
        self.initialize()?;

        if let Some(inner) = &mut self.inner {
            inner.next_batch().await
        } else {
            Ok(None)
        }
    }

    fn segments_scanned(&self) -> usize {
        self.inner
            .as_ref()
            .map(|i| i.segments_scanned())
            .unwrap_or(0)
    }

    fn segments_skipped(&self) -> usize {
        self.inner
            .as_ref()
            .map(|i| i.segments_skipped())
            .unwrap_or(0)
    }

    fn stats(&self) -> Option<OperatorStats> {
        self.inner.as_ref().and_then(|i| i.stats())
    }

    fn operator_name(&self) -> &'static str {
        "TableScan"
    }

    fn operator_type(&self) -> &'static str {
        "TableScan"
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec::Value;
    use std::io::Write;
    use tempfile::NamedTempFile;

    #[tokio::test]
    async fn test_csv_scan_operator() {
        // Create a test CSV file
        let mut file = NamedTempFile::new().unwrap();
        writeln!(file, "id,name,value").unwrap();
        writeln!(file, "1,Alice,100").unwrap();
        writeln!(file, "2,Bob,200").unwrap();
        writeln!(file, "3,Charlie,300").unwrap();

        let mut op = CsvScanOperator::new(file.path().to_str().unwrap().to_string());

        // Get first batch
        let batch = op.next_batch().await.unwrap();
        assert!(batch.is_some());
        let rows = batch.unwrap();
        assert_eq!(rows.len(), 3);

        // Check first row
        assert_eq!(rows[0].get("id"), Some(&Value::Int(1)));
        assert_eq!(
            rows[0].get("name"),
            Some(&Value::String("Alice".to_string()))
        );
        assert_eq!(rows[0].get("value"), Some(&Value::Int(100)));

        // Check second batch (should be None)
        let batch = op.next_batch().await.unwrap();
        assert!(batch.is_none());
    }

    #[tokio::test]
    async fn test_table_scan_operator_unknown_table() {
        let registry = Arc::new(TableRegistry::new());
        let mut op = TableScanOperator::new("unknown".to_string(), registry);

        let result = op.next_batch().await;
        assert!(result.is_err());
        assert!(result.unwrap_err().to_string().contains("Unknown table"));
    }

    #[tokio::test]
    async fn test_table_scan_operator_csv() {
        // Create a test CSV file
        let mut file = NamedTempFile::new().unwrap();
        writeln!(file, "id,name").unwrap();
        writeln!(file, "1,Test").unwrap();

        // Register the table
        let registry = Arc::new(TableRegistry::new());
        registry.register(
            "test_table",
            TableSource::csv(file.path().to_str().unwrap()),
        );

        let mut op = TableScanOperator::new("test_table".to_string(), registry);

        let batch = op.next_batch().await.unwrap();
        assert!(batch.is_some());
        let rows = batch.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].get("id"), Some(&Value::Int(1)));
    }
}
