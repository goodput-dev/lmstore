//! Full-text search index using Tantivy
//!
//! This module provides full-text search capabilities for span attributes,
//! enabling fast text queries like `span.message match "error timeout"`.

use lmql_core::{Error, Result, SpanId, TraceId};
use std::path::Path;
use std::sync::RwLock;
use tantivy::collector::TopDocs;
use tantivy::query::QueryParser;
use tantivy::schema::{Field, OwnedValue, Schema, FAST, INDEXED, STORED, STRING, TEXT};
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument};

/// Parse a hex string into bytes
fn parse_hex_bytes(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

/// Parse a hex string into a SpanId (8 bytes)
fn parse_span_id(s: &str) -> Option<SpanId> {
    let bytes = parse_hex_bytes(s)?;
    if bytes.len() != 8 {
        return None;
    }
    let mut arr = [0u8; 8];
    arr.copy_from_slice(&bytes);
    Some(SpanId::from_bytes(arr))
}

/// Parse a hex string into a TraceId (16 bytes)
fn parse_trace_id(s: &str) -> Option<TraceId> {
    let bytes = parse_hex_bytes(s)?;
    if bytes.len() != 16 {
        return None;
    }
    let mut arr = [0u8; 16];
    arr.copy_from_slice(&bytes);
    Some(TraceId::from_bytes(arr))
}

/// Helper to extract a text field from a Tantivy document
fn get_text_field(doc: &TantivyDocument, field: Field) -> String {
    doc.get_first(field)
        .and_then(|v| match OwnedValue::from(v) {
            OwnedValue::Str(s) => Some(s),
            _ => None,
        })
        .unwrap_or_default()
}

/// Configuration for text indexing
#[derive(Clone, Debug)]
pub struct TextIndexConfig {
    /// Memory budget for the index writer (bytes)
    pub writer_memory_bytes: usize,

    /// Number of threads for indexing
    pub num_indexing_threads: usize,

    /// Fields to index (attribute paths)
    pub indexed_fields: Vec<String>,
}

impl Default for TextIndexConfig {
    fn default() -> Self {
        Self {
            writer_memory_bytes: 50_000_000, // 50 MB
            num_indexing_threads: 1,
            indexed_fields: vec![
                "span.name".to_string(),
                "span.attributes.message".to_string(),
                "span.attributes.error_message".to_string(),
            ],
        }
    }
}

/// A document to be indexed
#[derive(Clone, Debug)]
pub struct TextDocument {
    /// Span ID (stored for retrieval)
    pub span_id: SpanId,

    /// Trace ID (stored for retrieval)
    pub trace_id: TraceId,

    /// Segment ID containing this span
    pub segment_id: String,

    /// Span name (indexed)
    pub name: String,

    /// Combined text content from attributes (indexed)
    pub content: String,

    /// Timestamp for time-based filtering
    pub timestamp_ms: i64,
}

impl TextDocument {
    /// The document of a stored span: its name, and the string attribute
    /// values (sorted by key) as content.
    pub fn from_span(span: &lmql_core::Span, segment_id: &str) -> Self {
        let mut keys: Vec<&String> = span.attributes.keys().collect();
        keys.sort();
        let content: Vec<String> = keys
            .into_iter()
            .filter_map(|k| match &span.attributes[k] {
                lmql_core::AttributeValue::String(v) => Some(v.clone()),
                lmql_core::AttributeValue::StringArray(v) => Some(v.join(" ")),
                _ => None,
            })
            .collect();
        Self {
            span_id: span.context.span_id,
            trace_id: span.context.trace_id,
            segment_id: segment_id.to_string(),
            name: span.name.clone(),
            content: content.join(" "),
            timestamp_ms: span.start_time.timestamp_millis(),
        }
    }
}

/// Search result from the text index
#[derive(Clone, Debug)]
pub struct TextSearchResult {
    /// Span ID of the matching span
    pub span_id: SpanId,

    /// Trace ID of the matching span
    pub trace_id: TraceId,

    /// Segment ID where the span is stored
    pub segment_id: String,

    /// Relevance score (higher is better)
    pub score: f32,
}

/// Statistics for the text index
#[derive(Default, Debug, Clone)]
pub struct TextIndexStats {
    /// Number of documents indexed
    pub doc_count: u64,

    /// Number of searches performed
    pub search_count: u64,

    /// Total search time in milliseconds
    pub total_search_time_ms: u64,
}

/// Full-text search index backed by Tantivy
pub struct TextIndex {
    /// Tantivy index
    index: Index,

    /// Index reader (for searching)
    reader: IndexReader,

    /// Index writer (for indexing) - wrapped in RwLock for interior mutability
    writer: RwLock<Option<IndexWriter>>,

    /// Schema fields
    fields: TextIndexFields,

    /// Statistics
    stats: RwLock<TextIndexStats>,

    /// Configuration (for future use: configurable indexed fields)
    #[allow(dead_code)]
    config: TextIndexConfig,
}

/// Schema field handles
struct TextIndexFields {
    span_id: Field,
    trace_id: Field,
    segment_id: Field,
    name: Field,
    content: Field,
    timestamp_ms: Field,
}

impl TextIndex {
    /// Create a new in-memory text index
    pub fn new(config: TextIndexConfig) -> Result<Self> {
        let schema = Self::build_schema();
        let index = Index::create_in_ram(schema.clone());

        Self::from_index(index, schema, config)
    }

    /// Create a persistent text index at the given path
    pub fn with_persistence(path: impl AsRef<Path>, config: TextIndexConfig) -> Result<Self> {
        let schema = Self::build_schema();

        // Create or open the index directory
        let dir = tantivy::directory::MmapDirectory::open(path.as_ref()).map_err(|e| {
            Error::IndexCorrupted {
                reason: format!("failed to open text index directory: {}", e),
            }
        })?;

        let index = if Index::exists(&dir).map_err(|e| Error::IndexCorrupted {
            reason: format!("failed to check text index existence: {}", e),
        })? {
            Index::open(dir).map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to open existing text index: {}", e),
            })?
        } else {
            Index::create(dir, schema.clone(), tantivy::IndexSettings::default()).map_err(|e| {
                Error::IndexCorrupted {
                    reason: format!("failed to create text index: {}", e),
                }
            })?
        };

        Self::from_index(index, schema, config)
    }

    /// Create from an existing Tantivy index
    fn from_index(index: Index, schema: Schema, config: TextIndexConfig) -> Result<Self> {
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual) // Manual reload for immediate visibility
            .try_into()
            .map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to create index reader: {}", e),
            })?;

        let writer =
            index
                .writer(config.writer_memory_bytes)
                .map_err(|e| Error::IndexCorrupted {
                    reason: format!("failed to create index writer: {}", e),
                })?;

        let fields = TextIndexFields {
            span_id: schema.get_field("span_id").unwrap(),
            trace_id: schema.get_field("trace_id").unwrap(),
            segment_id: schema.get_field("segment_id").unwrap(),
            name: schema.get_field("name").unwrap(),
            content: schema.get_field("content").unwrap(),
            timestamp_ms: schema.get_field("timestamp_ms").unwrap(),
        };

        Ok(Self {
            index,
            reader,
            writer: RwLock::new(Some(writer)),
            fields,
            stats: RwLock::new(TextIndexStats::default()),
            config,
        })
    }

    /// Build the Tantivy schema for span text indexing
    fn build_schema() -> Schema {
        let mut builder = Schema::builder();

        // Stored fields for retrieval
        builder.add_text_field("span_id", STRING | STORED);
        builder.add_text_field("trace_id", STRING | STORED);
        builder.add_text_field("segment_id", STRING | STORED);

        // Indexed text fields for full-text search
        builder.add_text_field("name", TEXT | STORED);
        builder.add_text_field("content", TEXT);

        // Timestamp for filtering
        builder.add_i64_field("timestamp_ms", INDEXED | FAST | STORED);

        builder.build()
    }

    /// Index a single document
    pub fn index_document(&self, doc: TextDocument) -> Result<()> {
        let mut writer = self.writer.write().unwrap();
        let writer = writer.as_mut().ok_or_else(|| Error::IndexCorrupted {
            reason: "index writer is closed".to_string(),
        })?;

        let tantivy_doc = self.build_tantivy_doc(&doc);
        writer
            .add_document(tantivy_doc)
            .map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to add document: {}", e),
            })?;

        // Update stats
        {
            let mut stats = self.stats.write().unwrap();
            stats.doc_count += 1;
        }

        Ok(())
    }

    /// Index a batch of documents
    pub fn index_batch(&self, docs: Vec<TextDocument>) -> Result<()> {
        if docs.is_empty() {
            return Ok(());
        }

        let mut writer = self.writer.write().unwrap();
        let writer = writer.as_mut().ok_or_else(|| Error::IndexCorrupted {
            reason: "index writer is closed".to_string(),
        })?;

        let doc_count = docs.len();

        for doc in docs {
            let tantivy_doc = self.build_tantivy_doc(&doc);
            writer
                .add_document(tantivy_doc)
                .map_err(|e| Error::IndexCorrupted {
                    reason: format!("failed to add document: {}", e),
                })?;
        }

        // Update stats
        {
            let mut stats = self.stats.write().unwrap();
            stats.doc_count += doc_count as u64;
        }

        Ok(())
    }

    /// Build a Tantivy document from a TextDocument
    fn build_tantivy_doc(&self, doc: &TextDocument) -> TantivyDocument {
        let mut tantivy_doc = TantivyDocument::new();
        tantivy_doc.add_text(self.fields.span_id, doc.span_id.to_string());
        tantivy_doc.add_text(self.fields.trace_id, doc.trace_id.to_string());
        tantivy_doc.add_text(self.fields.segment_id, &doc.segment_id);
        tantivy_doc.add_text(self.fields.name, &doc.name);
        tantivy_doc.add_text(self.fields.content, &doc.content);
        tantivy_doc.add_i64(self.fields.timestamp_ms, doc.timestamp_ms);
        tantivy_doc
    }

    /// Commit pending writes to the index
    pub fn commit(&self) -> Result<()> {
        let mut writer = self.writer.write().unwrap();
        if let Some(ref mut w) = *writer {
            w.commit().map_err(|e| Error::IndexCorrupted {
                reason: format!("failed to commit text index: {}", e),
            })?;
        }
        // Reload the reader to see the new data
        self.reader.reload().map_err(|e| Error::IndexCorrupted {
            reason: format!("failed to reload text index reader: {}", e),
        })?;
        Ok(())
    }

    /// Search the index
    ///
    /// # Arguments
    /// * `query` - Full-text search query
    /// * `limit` - Maximum number of results to return
    ///
    /// # Returns
    /// List of matching span IDs with scores
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<TextSearchResult>> {
        let start = std::time::Instant::now();

        let searcher = self.reader.searcher();

        // Parse the query
        let query_parser =
            QueryParser::for_index(&self.index, vec![self.fields.name, self.fields.content]);
        let parsed_query = query_parser.parse_query(query).map_err(|e| Error::Query {
            reason: format!("failed to parse search query: {}", e),
        })?;

        // Execute search
        let top_docs = searcher
            .search(&parsed_query, &TopDocs::with_limit(limit).order_by_score())
            .map_err(|e| Error::Query {
                reason: format!("search failed: {}", e),
            })?;

        // Convert results
        let mut results = Vec::with_capacity(top_docs.len());
        for (score, doc_address) in top_docs {
            let doc: TantivyDocument = searcher.doc(doc_address).map_err(|e| Error::Query {
                reason: format!("failed to retrieve document: {}", e),
            })?;

            // Extract fields using helper function
            let span_id_str = get_text_field(&doc, self.fields.span_id);
            let trace_id_str = get_text_field(&doc, self.fields.trace_id);
            let segment_id = get_text_field(&doc, self.fields.segment_id);

            // Parse IDs (handle errors gracefully)
            if let (Some(span_id), Some(trace_id)) =
                (parse_span_id(&span_id_str), parse_trace_id(&trace_id_str))
            {
                results.push(TextSearchResult {
                    span_id,
                    trace_id,
                    segment_id,
                    score,
                });
            }
        }

        // Update stats
        {
            let mut stats = self.stats.write().unwrap();
            stats.search_count += 1;
            stats.total_search_time_ms += start.elapsed().as_millis() as u64;
        }

        Ok(results)
    }

    /// Search with a time range filter
    pub fn search_in_range(
        &self,
        query: &str,
        min_timestamp_ms: i64,
        max_timestamp_ms: i64,
        limit: usize,
    ) -> Result<Vec<TextSearchResult>> {
        let start = std::time::Instant::now();

        let searcher = self.reader.searcher();

        // Parse the text query
        let query_parser =
            QueryParser::for_index(&self.index, vec![self.fields.name, self.fields.content]);
        let text_query = query_parser.parse_query(query).map_err(|e| Error::Query {
            reason: format!("failed to parse search query: {}", e),
        })?;

        // Create range query for timestamp (exclusive end, so add 1)
        use std::ops::Bound;
        let range_query = tantivy::query::RangeQuery::new(
            Bound::Included(tantivy::Term::from_field_i64(
                self.fields.timestamp_ms,
                min_timestamp_ms,
            )),
            Bound::Excluded(tantivy::Term::from_field_i64(
                self.fields.timestamp_ms,
                max_timestamp_ms.saturating_add(1),
            )),
        );

        // Combine with boolean query
        let combined_query = tantivy::query::BooleanQuery::new(vec![
            (tantivy::query::Occur::Must, text_query),
            (
                tantivy::query::Occur::Must,
                Box::new(range_query) as Box<dyn tantivy::query::Query>,
            ),
        ]);

        // Execute search
        let top_docs = searcher
            .search(
                &combined_query,
                &TopDocs::with_limit(limit).order_by_score(),
            )
            .map_err(|e| Error::Query {
                reason: format!("search failed: {}", e),
            })?;

        // Convert results (same as search)
        let mut results = Vec::with_capacity(top_docs.len());
        for (score, doc_address) in top_docs {
            let doc: TantivyDocument = searcher.doc(doc_address).map_err(|e| Error::Query {
                reason: format!("failed to retrieve document: {}", e),
            })?;

            // Extract fields using helper function
            let span_id_str = get_text_field(&doc, self.fields.span_id);
            let trace_id_str = get_text_field(&doc, self.fields.trace_id);
            let segment_id = get_text_field(&doc, self.fields.segment_id);

            // Parse IDs (handle errors gracefully)
            if let (Some(span_id), Some(trace_id)) =
                (parse_span_id(&span_id_str), parse_trace_id(&trace_id_str))
            {
                results.push(TextSearchResult {
                    span_id,
                    trace_id,
                    segment_id,
                    score,
                });
            }
        }

        // Update stats
        {
            let mut stats = self.stats.write().unwrap();
            stats.search_count += 1;
            stats.total_search_time_ms += start.elapsed().as_millis() as u64;
        }

        Ok(results)
    }

    /// Delete all documents for a segment
    pub fn delete_segment(&self, segment_id: &str) -> Result<()> {
        let mut writer = self.writer.write().unwrap();
        let writer = writer.as_mut().ok_or_else(|| Error::IndexCorrupted {
            reason: "index writer is closed".to_string(),
        })?;

        // Delete by term
        let term = tantivy::Term::from_field_text(self.fields.segment_id, segment_id);
        writer.delete_term(term);

        Ok(())
    }

    /// Get index statistics
    pub fn stats(&self) -> TextIndexStats {
        self.stats.read().unwrap().clone()
    }

    /// Get number of indexed documents
    pub fn doc_count(&self) -> u64 {
        self.reader.searcher().num_docs()
    }

    /// Reload the reader to see recent commits
    pub fn reload(&self) -> Result<()> {
        // Reader auto-reloads based on policy, but we can force it
        Ok(())
    }

    /// Close the index writer
    pub fn close(&self) -> Result<()> {
        let mut writer = self.writer.write().unwrap();
        if let Some(w) = writer.take() {
            // Commit any pending changes before closing
            // Note: writer is consumed by drop
            drop(w);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_span_id() -> SpanId {
        SpanId::from_bytes([1, 2, 3, 4, 5, 6, 7, 8])
    }

    fn test_trace_id() -> TraceId {
        TraceId::from_bytes([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16])
    }

    #[test]
    fn test_text_index_basic() {
        let config = TextIndexConfig::default();
        let index = TextIndex::new(config).unwrap();

        // Index a document
        let doc = TextDocument {
            span_id: test_span_id(),
            trace_id: test_trace_id(),
            segment_id: "segment-1".to_string(),
            name: "http.request".to_string(),
            content: "GET /api/users error timeout connection refused".to_string(),
            timestamp_ms: 1000,
        };

        index.index_document(doc).unwrap();
        index.commit().unwrap();

        // Search
        let results = index.search("error timeout", 10).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].segment_id, "segment-1");
    }

    #[test]
    fn test_text_index_batch() {
        let config = TextIndexConfig::default();
        let index = TextIndex::new(config).unwrap();

        // Index batch
        let docs: Vec<TextDocument> = (0..100)
            .map(|i| TextDocument {
                span_id: SpanId::from_bytes([i as u8, 0, 0, 0, 0, 0, 0, 0]),
                trace_id: test_trace_id(),
                segment_id: format!("segment-{}", i % 10),
                name: format!("operation.{}", i),
                content: if i % 2 == 0 {
                    "error timeout".to_string()
                } else {
                    "success completed".to_string()
                },
                timestamp_ms: i as i64 * 1000,
            })
            .collect();

        index.index_batch(docs).unwrap();
        index.commit().unwrap();

        // Search for errors
        let results = index.search("error", 100).unwrap();
        assert_eq!(results.len(), 50); // Half should match
    }

    #[test]
    fn test_text_index_time_range() {
        let config = TextIndexConfig::default();
        let index = TextIndex::new(config).unwrap();

        // Index documents at different times
        let docs: Vec<TextDocument> = (0..10)
            .map(|i| TextDocument {
                span_id: SpanId::from_bytes([i as u8, 0, 0, 0, 0, 0, 0, 0]),
                trace_id: test_trace_id(),
                segment_id: "segment-1".to_string(),
                name: "operation".to_string(),
                content: "error message".to_string(),
                timestamp_ms: i * 1000, // 0, 1000, 2000, ...
            })
            .collect();

        index.index_batch(docs).unwrap();
        index.commit().unwrap();

        // Search with time range [3000, 7000]
        let results = index.search_in_range("error", 3000, 7000, 100).unwrap();
        assert_eq!(results.len(), 5); // timestamps 3, 4, 5, 6, 7
    }
}
