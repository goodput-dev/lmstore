//! Test data generation for benchmarks
//!
//! Generates realistic span data with configurable characteristics.

use chrono::{Duration, Utc};
use lmql_core::span::{
    AttributeValue, Resource, Span, SpanContext, SpanEvent, SpanId, SpanKind, SpanStatus, TraceId,
};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use std::collections::HashMap;

/// Configuration for span generation
#[derive(Clone, Debug)]
pub struct GeneratorConfig {
    /// Total number of spans to generate
    pub span_count: usize,
    /// Range of trace tree depth (min, max)
    pub trace_depth_range: (usize, usize),
    /// Range of spans per trace (min, max)
    pub spans_per_trace_range: (usize, usize),
    /// Number of distinct services
    pub service_count: usize,
    /// Number of distinct operation names
    pub operation_variety: usize,
    /// Range of attributes per span (min, max)
    pub attribute_count_range: (usize, usize),
    /// Probability of a span having error status (0.0 - 1.0)
    pub error_rate: f64,
    /// Optional seed for reproducible generation
    pub seed: Option<u64>,
    /// Project name for spans
    pub project: String,
}

impl Default for GeneratorConfig {
    fn default() -> Self {
        Self {
            span_count: 10_000,
            trace_depth_range: (2, 6),
            spans_per_trace_range: (3, 20),
            service_count: 10,
            operation_variety: 50,
            attribute_count_range: (3, 10),
            error_rate: 0.05,
            seed: Some(42),
            project: "benchmark".to_string(),
        }
    }
}

impl GeneratorConfig {
    /// Create a small config for quick testing
    pub fn small() -> Self {
        Self {
            span_count: 1_000,
            ..Default::default()
        }
    }

    /// Create a medium config for standard benchmarks
    pub fn medium() -> Self {
        Self {
            span_count: 10_000,
            ..Default::default()
        }
    }

    /// Create a large config for stress testing
    pub fn large() -> Self {
        Self {
            span_count: 100_000,
            service_count: 50,
            operation_variety: 200,
            ..Default::default()
        }
    }
}

/// Span data generator
pub struct SpanGenerator {
    config: GeneratorConfig,
    rng: StdRng,
    services: Vec<String>,
    operations: Vec<String>,
    generated_count: usize,
}

impl SpanGenerator {
    /// Create a new generator with the given configuration
    pub fn new(config: GeneratorConfig) -> Self {
        let seed = config.seed.unwrap_or_else(|| rand::thread_rng().gen());
        let rng = StdRng::seed_from_u64(seed);

        // Pre-generate service and operation names
        let services: Vec<String> = (0..config.service_count)
            .map(|i| format!("service-{}", i))
            .collect();

        let operations: Vec<String> = (0..config.operation_variety)
            .map(|i| {
                let ops = [
                    "http.request",
                    "db.query",
                    "cache.get",
                    "cache.set",
                    "grpc.call",
                    "queue.publish",
                    "queue.consume",
                    "auth.validate",
                    "parse.json",
                    "serialize",
                ];
                format!("{}.{}", ops[i % ops.len()], i / ops.len())
            })
            .collect();

        Self {
            config,
            rng,
            services,
            operations,
            generated_count: 0,
        }
    }

    /// Generate a batch of spans
    pub fn generate_batch(&mut self, count: usize) -> Vec<Span> {
        let mut spans = Vec::with_capacity(count);
        let mut remaining = count;

        while remaining > 0 {
            let trace_spans = self.generate_trace();
            let take = trace_spans.len().min(remaining);
            spans.extend(trace_spans.into_iter().take(take));
            remaining = remaining.saturating_sub(take);
        }

        self.generated_count += spans.len();
        spans
    }

    /// Generate all spans according to config
    pub fn generate_all(&mut self) -> Vec<Span> {
        self.generate_batch(self.config.span_count)
    }

    /// Generate a single trace with proper parent-child relationships
    pub fn generate_trace(&mut self) -> Vec<Span> {
        let trace_id = self.random_trace_id();
        let span_count = self
            .rng
            .gen_range(self.config.spans_per_trace_range.0..=self.config.spans_per_trace_range.1);
        let max_depth = self
            .rng
            .gen_range(self.config.trace_depth_range.0..=self.config.trace_depth_range.1);

        let base_time = Utc::now() - Duration::hours(self.rng.gen_range(0..24));
        let mut spans = Vec::with_capacity(span_count);
        let mut parent_stack: Vec<(SpanId, i32)> = Vec::new(); // (span_id, depth)

        for i in 0..span_count {
            let span_id = self.random_span_id();

            // Determine parent
            let (parent_span_id, depth) = if i == 0 {
                (None, 0)
            } else {
                // Pop parents that are too deep or randomly
                while !parent_stack.is_empty() {
                    let (_, d) = parent_stack.last().unwrap();
                    if *d >= max_depth as i32 || self.rng.gen_bool(0.3) {
                        parent_stack.pop();
                    } else {
                        break;
                    }
                }

                if let Some((parent_id, parent_depth)) = parent_stack.last() {
                    (Some(*parent_id), parent_depth + 1)
                } else {
                    // Restart from root
                    (None, 0)
                }
            };

            // Calculate timestamps
            let offset_ms = self.rng.gen_range(0..1000) + (i as i64 * 10);
            let start_time = base_time + Duration::milliseconds(offset_ms);
            let duration_ms = self.rng.gen_range(1..500);
            let end_time = start_time + Duration::milliseconds(duration_ms);

            // Select service and operation
            let service = self.services[self.rng.gen_range(0..self.services.len())].clone();
            let operation = self.operations[self.rng.gen_range(0..self.operations.len())].clone();

            // Generate attributes
            let attributes = self.generate_attributes();

            // Determine status
            let status = if self.rng.gen_bool(self.config.error_rate) {
                SpanStatus::Error {
                    message: "Simulated error".to_string(),
                }
            } else {
                SpanStatus::Ok
            };

            // Create resource with service name as attribute
            let resource =
                Resource::new().with_attribute("service.name", AttributeValue::String(service));

            let span = Span {
                context: SpanContext::new(trace_id, span_id),
                parent_span_id,
                name: operation,
                kind: self.random_span_kind(),
                start_time,
                end_time,
                attributes,
                events: self.generate_events(start_time, end_time),
                links: Vec::new(),
                status,
                resource,
                project: self.config.project.clone(),
            };

            parent_stack.push((span_id, depth));
            spans.push(span);
        }

        spans
    }

    /// Get number of spans generated so far
    pub fn generated_count(&self) -> usize {
        self.generated_count
    }

    /// Reset the generator to initial state
    pub fn reset(&mut self) {
        let seed = self.config.seed.unwrap_or_else(|| rand::thread_rng().gen());
        self.rng = StdRng::seed_from_u64(seed);
        self.generated_count = 0;
    }

    fn random_trace_id(&mut self) -> TraceId {
        let mut bytes = [0u8; 16];
        self.rng.fill(&mut bytes);
        TraceId::from_bytes(bytes)
    }

    fn random_span_id(&mut self) -> SpanId {
        let mut bytes = [0u8; 8];
        self.rng.fill(&mut bytes);
        SpanId::from_bytes(bytes)
    }

    fn random_span_kind(&mut self) -> SpanKind {
        match self.rng.gen_range(0..5) {
            0 => SpanKind::Internal,
            1 => SpanKind::Server,
            2 => SpanKind::Client,
            3 => SpanKind::Producer,
            _ => SpanKind::Consumer,
        }
    }

    fn generate_attributes(&mut self) -> HashMap<String, AttributeValue> {
        let count = self
            .rng
            .gen_range(self.config.attribute_count_range.0..=self.config.attribute_count_range.1);
        let mut attrs = HashMap::new();

        for i in 0..count {
            let key = format!("attr_{}", i);
            let value = match self.rng.gen_range(0..4) {
                0 => AttributeValue::String(format!("value_{}", self.rng.gen::<u32>())),
                1 => AttributeValue::Int(self.rng.gen_range(0..10000)),
                2 => AttributeValue::Float(self.rng.gen::<f64>() * 100.0),
                _ => AttributeValue::Bool(self.rng.gen_bool(0.5)),
            };
            attrs.insert(key, value);
        }

        // Add some realistic attributes
        attrs.insert(
            "http.status_code".to_string(),
            AttributeValue::Int(if self.rng.gen_bool(0.9) { 200 } else { 500 }),
        );
        attrs.insert(
            "http.method".to_string(),
            AttributeValue::String(
                ["GET", "POST", "PUT", "DELETE"][self.rng.gen_range(0..4)].to_string(),
            ),
        );

        // Add text content for full-text search benchmarks
        let messages = [
            "Request completed successfully",
            "Processing user authentication request",
            "Database query executed with timeout warning",
            "Cache miss for session data",
            "API rate limit exceeded for client",
            "Connection timeout while fetching resource",
            "Successfully validated user credentials",
            "Error parsing JSON payload from request",
            "Retrying failed database connection",
            "Queue message processed successfully",
        ];
        attrs.insert(
            "message".to_string(),
            AttributeValue::String(messages[self.rng.gen_range(0..messages.len())].to_string()),
        );

        // Add error messages for some spans
        if self.rng.gen_bool(0.1) {
            let error_messages = [
                "Connection refused by remote host",
                "Timeout waiting for response",
                "Invalid authentication token",
                "Resource not found in database",
                "Rate limit exceeded",
            ];
            attrs.insert(
                "error_message".to_string(),
                AttributeValue::String(
                    error_messages[self.rng.gen_range(0..error_messages.len())].to_string(),
                ),
            );
        }

        attrs
    }

    fn generate_events(
        &mut self,
        start: chrono::DateTime<Utc>,
        end: chrono::DateTime<Utc>,
    ) -> Vec<SpanEvent> {
        if self.rng.gen_bool(0.2) {
            let event_time = start + (end - start) / 2;
            vec![SpanEvent {
                name: "checkpoint".to_string(),
                timestamp: event_time,
                attributes: HashMap::new(),
            }]
        } else {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_generator_deterministic() {
        let config = GeneratorConfig {
            span_count: 100,
            seed: Some(42),
            ..Default::default()
        };

        let mut gen1 = SpanGenerator::new(config.clone());
        let mut gen2 = SpanGenerator::new(config);

        let spans1 = gen1.generate_all();
        let spans2 = gen2.generate_all();

        assert_eq!(spans1.len(), spans2.len());
        for (s1, s2) in spans1.iter().zip(spans2.iter()) {
            assert_eq!(s1.context.trace_id, s2.context.trace_id);
            assert_eq!(s1.name, s2.name);
        }
    }

    #[test]
    fn test_generator_trace_structure() {
        let config = GeneratorConfig {
            span_count: 100,
            spans_per_trace_range: (5, 10),
            ..Default::default()
        };

        let mut gen = SpanGenerator::new(config);
        let trace = gen.generate_trace();

        // First span should have no parent
        assert!(trace[0].parent_span_id.is_none());

        // All spans should have the same trace_id
        let trace_id = trace[0].context.trace_id;
        for span in &trace {
            assert_eq!(span.context.trace_id, trace_id);
        }
    }

    #[test]
    fn test_generator_batch() {
        let config = GeneratorConfig {
            span_count: 1000,
            ..Default::default()
        };

        let mut gen = SpanGenerator::new(config);
        let batch = gen.generate_batch(500);

        assert_eq!(batch.len(), 500);
        assert_eq!(gen.generated_count(), 500);
    }
}
