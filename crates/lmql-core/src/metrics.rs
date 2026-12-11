//! Prometheus metrics for LMQL
//!
//! This module provides metrics collection for monitoring LMQL deployments.
//! Metrics are exposed in Prometheus format via the /metrics HTTP endpoint.

use once_cell::sync::Lazy;
use prometheus::{
    Gauge, Histogram, HistogramOpts, HistogramVec, IntCounter, IntCounterVec, IntGauge, Opts,
    Registry,
};

/// Global metrics registry
pub static REGISTRY: Lazy<Registry> = Lazy::new(Registry::new);

// ============================================================================
// Query Metrics
// ============================================================================

/// Total number of queries executed
pub static QUERY_TOTAL: Lazy<IntCounterVec> = Lazy::new(|| {
    let counter = IntCounterVec::new(
        Opts::new("lmql_query_total", "Total number of queries executed"),
        &["status", "query_type"],
    )
    .expect("Failed to create QUERY_TOTAL metric");
    REGISTRY
        .register(Box::new(counter.clone()))
        .expect("Failed to register QUERY_TOTAL metric");
    counter
});

/// Query latency in seconds
pub static QUERY_LATENCY: Lazy<HistogramVec> = Lazy::new(|| {
    let histogram = HistogramVec::new(
        HistogramOpts::new("lmql_query_latency_seconds", "Query latency in seconds").buckets(vec![
            0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
        ]),
        &["query_type"],
    )
    .expect("Failed to create QUERY_LATENCY metric");
    REGISTRY
        .register(Box::new(histogram.clone()))
        .expect("Failed to register QUERY_LATENCY metric");
    histogram
});

/// Number of rows scanned per query
pub static QUERY_ROWS_SCANNED: Lazy<HistogramVec> = Lazy::new(|| {
    let histogram = HistogramVec::new(
        HistogramOpts::new(
            "lmql_query_rows_scanned",
            "Number of rows scanned per query",
        )
        .buckets(vec![10.0, 100.0, 1000.0, 10000.0, 100000.0, 1000000.0]),
        &["query_type"],
    )
    .expect("Failed to create QUERY_ROWS_SCANNED metric");
    REGISTRY
        .register(Box::new(histogram.clone()))
        .expect("Failed to register QUERY_ROWS_SCANNED metric");
    histogram
});

/// Number of segments scanned per query
pub static QUERY_SEGMENTS_SCANNED: Lazy<HistogramVec> = Lazy::new(|| {
    let histogram = HistogramVec::new(
        HistogramOpts::new(
            "lmql_query_segments_scanned",
            "Number of segments scanned per query",
        )
        .buckets(vec![1.0, 2.0, 5.0, 10.0, 25.0, 50.0, 100.0]),
        &["query_type"],
    )
    .expect("Failed to create QUERY_SEGMENTS_SCANNED metric");
    REGISTRY
        .register(Box::new(histogram.clone()))
        .expect("Failed to register QUERY_SEGMENTS_SCANNED metric");
    histogram
});

/// Currently executing queries
pub static QUERY_IN_FLIGHT: Lazy<IntGauge> = Lazy::new(|| {
    let gauge = IntGauge::new(
        "lmql_query_in_flight",
        "Number of queries currently executing",
    )
    .expect("Failed to create QUERY_IN_FLIGHT metric");
    REGISTRY
        .register(Box::new(gauge.clone()))
        .expect("Failed to register QUERY_IN_FLIGHT metric");
    gauge
});

// ============================================================================
// Ingest Metrics
// ============================================================================

/// Total spans ingested
pub static INGEST_SPANS_TOTAL: Lazy<IntCounter> = Lazy::new(|| {
    let counter = IntCounter::new("lmql_ingest_spans_total", "Total number of spans ingested")
        .expect("Failed to create INGEST_SPANS_TOTAL metric");
    REGISTRY
        .register(Box::new(counter.clone()))
        .expect("Failed to register INGEST_SPANS_TOTAL metric");
    counter
});

/// Spans ingested by project
pub static INGEST_SPANS_BY_PROJECT: Lazy<IntCounterVec> = Lazy::new(|| {
    let counter = IntCounterVec::new(
        Opts::new("lmql_ingest_spans_by_project", "Spans ingested by project"),
        &["project"],
    )
    .expect("Failed to create INGEST_SPANS_BY_PROJECT metric");
    REGISTRY
        .register(Box::new(counter.clone()))
        .expect("Failed to register INGEST_SPANS_BY_PROJECT metric");
    counter
});

/// Spans rejected during validation
pub static INGEST_SPANS_REJECTED: Lazy<IntCounterVec> = Lazy::new(|| {
    let counter = IntCounterVec::new(
        Opts::new(
            "lmql_ingest_spans_rejected",
            "Spans rejected during validation",
        ),
        &["reason"],
    )
    .expect("Failed to create INGEST_SPANS_REJECTED metric");
    REGISTRY
        .register(Box::new(counter.clone()))
        .expect("Failed to register INGEST_SPANS_REJECTED metric");
    counter
});

/// Non-span records (`events`, `metrics`) accepted at ingest, by kind
pub static INGEST_RECORDS_TOTAL: Lazy<IntCounterVec> = Lazy::new(|| {
    let counter = IntCounterVec::new(
        Opts::new(
            "lmql_ingest_records_total",
            "Non-span records (events, metrics) accepted at ingest",
        ),
        &["kind"],
    )
    .expect("Failed to create INGEST_RECORDS_TOTAL metric");
    REGISTRY
        .register(Box::new(counter.clone()))
        .expect("Failed to register INGEST_RECORDS_TOTAL metric");
    counter
});

/// Ingest requests rejected by ingest authentication, by transport
pub static INGEST_AUTH_FAILURES: Lazy<IntCounterVec> = Lazy::new(|| {
    let counter = IntCounterVec::new(
        Opts::new(
            "lmql_ingest_auth_failures_total",
            "Ingest requests rejected by ingest authentication",
        ),
        &["transport"],
    )
    .expect("Failed to create INGEST_AUTH_FAILURES metric");
    REGISTRY
        .register(Box::new(counter.clone()))
        .expect("Failed to register INGEST_AUTH_FAILURES metric");
    counter
});

/// Ingest batch latency
pub static INGEST_BATCH_LATENCY: Lazy<Histogram> = Lazy::new(|| {
    let histogram = Histogram::with_opts(
        HistogramOpts::new(
            "lmql_ingest_batch_latency_seconds",
            "Ingest batch processing latency",
        )
        .buckets(vec![0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0]),
    )
    .expect("Failed to create INGEST_BATCH_LATENCY metric");
    REGISTRY
        .register(Box::new(histogram.clone()))
        .expect("Failed to register INGEST_BATCH_LATENCY metric");
    histogram
});

// ============================================================================
// Storage Metrics
// ============================================================================

/// Total number of segments
pub static SEGMENTS_TOTAL: Lazy<IntGauge> = Lazy::new(|| {
    let gauge = IntGauge::new("lmql_segments_total", "Total number of segments in storage")
        .expect("Failed to create SEGMENTS_TOTAL metric");
    REGISTRY
        .register(Box::new(gauge.clone()))
        .expect("Failed to register SEGMENTS_TOTAL metric");
    gauge
});

/// Total storage size in bytes
pub static STORAGE_BYTES_TOTAL: Lazy<IntGauge> = Lazy::new(|| {
    let gauge = IntGauge::new("lmql_storage_bytes_total", "Total storage size in bytes")
        .expect("Failed to create STORAGE_BYTES_TOTAL metric");
    REGISTRY
        .register(Box::new(gauge.clone()))
        .expect("Failed to register STORAGE_BYTES_TOTAL metric");
    gauge
});

/// Segment flushes
pub static SEGMENT_FLUSHES_TOTAL: Lazy<IntCounterVec> = Lazy::new(|| {
    let counter = IntCounterVec::new(
        Opts::new("lmql_segment_flushes_total", "Total segment flushes"),
        &["status"],
    )
    .expect("Failed to create SEGMENT_FLUSHES_TOTAL metric");
    REGISTRY
        .register(Box::new(counter.clone()))
        .expect("Failed to register SEGMENT_FLUSHES_TOTAL metric");
    counter
});

// ============================================================================
// Index Metrics
// ============================================================================

/// Index hit ratio (0.0 - 1.0)
pub static INDEX_HIT_RATIO: Lazy<Gauge> = Lazy::new(|| {
    let gauge = Gauge::new("lmql_index_hit_ratio", "Index hit ratio")
        .expect("Failed to create INDEX_HIT_RATIO metric");
    REGISTRY
        .register(Box::new(gauge.clone()))
        .expect("Failed to register INDEX_HIT_RATIO metric");
    gauge
});

/// Index lookups
pub static INDEX_LOOKUPS_TOTAL: Lazy<IntCounterVec> = Lazy::new(|| {
    let counter = IntCounterVec::new(
        Opts::new("lmql_index_lookups_total", "Total index lookups"),
        &["index_type", "result"],
    )
    .expect("Failed to create INDEX_LOOKUPS_TOTAL metric");
    REGISTRY
        .register(Box::new(counter.clone()))
        .expect("Failed to register INDEX_LOOKUPS_TOTAL metric");
    counter
});

// ============================================================================
// WAL Metrics
// ============================================================================

/// WAL size in bytes
pub static WAL_SIZE_BYTES: Lazy<IntGauge> = Lazy::new(|| {
    let gauge = IntGauge::new("lmql_wal_size_bytes", "WAL size in bytes")
        .expect("Failed to create WAL_SIZE_BYTES metric");
    REGISTRY
        .register(Box::new(gauge.clone()))
        .expect("Failed to register WAL_SIZE_BYTES metric");
    gauge
});

/// WAL entries
pub static WAL_ENTRIES_TOTAL: Lazy<IntGauge> = Lazy::new(|| {
    let gauge = IntGauge::new("lmql_wal_entries_total", "Total WAL entries")
        .expect("Failed to create WAL_ENTRIES_TOTAL metric");
    REGISTRY
        .register(Box::new(gauge.clone()))
        .expect("Failed to register WAL_ENTRIES_TOTAL metric");
    gauge
});

/// WAL recovery spans
pub static WAL_RECOVERY_SPANS: Lazy<IntCounter> = Lazy::new(|| {
    let counter = IntCounter::new("lmql_wal_recovery_spans_total", "Spans recovered from WAL")
        .expect("Failed to create WAL_RECOVERY_SPANS metric");
    REGISTRY
        .register(Box::new(counter.clone()))
        .expect("Failed to register WAL_RECOVERY_SPANS metric");
    counter
});

// ============================================================================
// Server Metrics
// ============================================================================

/// Server uptime in seconds
pub static SERVER_UPTIME_SECONDS: Lazy<Gauge> = Lazy::new(|| {
    let gauge = Gauge::new("lmql_server_uptime_seconds", "Server uptime in seconds")
        .expect("Failed to create SERVER_UPTIME_SECONDS metric");
    REGISTRY
        .register(Box::new(gauge.clone()))
        .expect("Failed to register SERVER_UPTIME_SECONDS metric");
    gauge
});

/// HTTP requests total
pub static HTTP_REQUESTS_TOTAL: Lazy<IntCounterVec> = Lazy::new(|| {
    let counter = IntCounterVec::new(
        Opts::new("lmql_http_requests_total", "Total HTTP requests"),
        &["method", "path", "status"],
    )
    .expect("Failed to create HTTP_REQUESTS_TOTAL metric");
    REGISTRY
        .register(Box::new(counter.clone()))
        .expect("Failed to register HTTP_REQUESTS_TOTAL metric");
    counter
});

/// HTTP request latency
pub static HTTP_REQUEST_LATENCY: Lazy<HistogramVec> = Lazy::new(|| {
    let histogram = HistogramVec::new(
        HistogramOpts::new(
            "lmql_http_request_latency_seconds",
            "HTTP request latency in seconds",
        )
        .buckets(vec![
            0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
        ]),
        &["method", "path"],
    )
    .expect("Failed to create HTTP_REQUEST_LATENCY metric");
    REGISTRY
        .register(Box::new(histogram.clone()))
        .expect("Failed to register HTTP_REQUEST_LATENCY metric");
    histogram
});

// ============================================================================
// Helper Functions
// ============================================================================

/// Record a successful query execution
pub fn record_query_success(
    query_type: &str,
    latency_secs: f64,
    rows_scanned: usize,
    segments: usize,
) {
    QUERY_TOTAL
        .with_label_values(&["success", query_type])
        .inc();
    QUERY_LATENCY
        .with_label_values(&[query_type])
        .observe(latency_secs);
    QUERY_ROWS_SCANNED
        .with_label_values(&[query_type])
        .observe(rows_scanned as f64);
    QUERY_SEGMENTS_SCANNED
        .with_label_values(&[query_type])
        .observe(segments as f64);
}

/// Record a failed query execution
pub fn record_query_error(query_type: &str, latency_secs: f64) {
    QUERY_TOTAL.with_label_values(&["error", query_type]).inc();
    QUERY_LATENCY
        .with_label_values(&[query_type])
        .observe(latency_secs);
}

/// Record span ingestion
pub fn record_ingest(spans: usize, project: &str) {
    INGEST_SPANS_TOTAL.inc_by(spans as u64);
    INGEST_SPANS_BY_PROJECT
        .with_label_values(&[project])
        .inc_by(spans as u64);
}

/// Record rejected spans
pub fn record_rejected_spans(count: usize, reason: &str) {
    INGEST_SPANS_REJECTED
        .with_label_values(&[reason])
        .inc_by(count as u64);
}

/// Record accepted non-span records of `kind` (`events`, `metrics`)
pub fn record_records_received(kind: &str, count: usize) {
    INGEST_RECORDS_TOTAL
        .with_label_values(&[kind])
        .inc_by(count as u64);
}

/// Record an ingest request rejected by authentication
pub fn record_ingest_auth_failure(transport: &str) {
    INGEST_AUTH_FAILURES.with_label_values(&[transport]).inc();
}

/// Encode metrics in Prometheus text format
pub fn encode_metrics() -> Result<Vec<u8>, prometheus::Error> {
    use prometheus::Encoder;
    let encoder = prometheus::TextEncoder::new();
    let metric_families = REGISTRY.gather();
    let mut buffer = Vec::new();
    encoder.encode(&metric_families, &mut buffer)?;
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_metrics_registration() {
        // Access metrics to trigger lazy initialization
        QUERY_TOTAL.with_label_values(&["success", "batch"]).inc();
        INGEST_SPANS_TOTAL.inc();
        SEGMENTS_TOTAL.set(5);

        // Verify they're registered
        let metrics = REGISTRY.gather();
        assert!(!metrics.is_empty());
    }

    #[test]
    fn test_record_query_success() {
        record_query_success("batch", 0.05, 1000, 2);
        // Should not panic
    }

    #[test]
    fn test_encode_metrics() {
        QUERY_TOTAL.with_label_values(&["success", "test"]).inc();

        let encoded = encode_metrics().expect("Failed to encode metrics");
        let text = String::from_utf8(encoded).expect("Invalid UTF-8");

        assert!(text.contains("lmql_query_total"));
    }
}
