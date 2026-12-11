//! Where the bytes of a v2 segment go, column by column, next to Parquet.
//!
//! `cargo run --release -p lmql-bench --example segment_profile`
//!
//! Uses the storage benchmark's dataset (10,000 datagen spans, half with
//! GenAI attributes). Vortex sizes are of single-column files written with
//! the segment writer's settings, so they include a small per-file overhead;
//! Parquet sizes are the compressed column chunk sizes from its metadata.

use arrow::array::RecordBatch;
use lmql_core::{AttributeValue, Span};
use lmql_storage::{columnar, Segment};
use parquet::arrow::ArrowWriter;
use parquet::basic::{Compression, ZstdLevel};
use parquet::file::properties::WriterProperties;
use parquet::file::reader::{FileReader, SerializedFileReader};
use std::collections::BTreeMap;

const SPANS: usize = 10_000;

fn dataset() -> Vec<Span> {
    let mut generator = lmql_bench::SpanGenerator::new(lmql_bench::GeneratorConfig {
        span_count: SPANS,
        ..Default::default()
    });
    let mut spans = generator.generate_batch(SPANS);
    let models = ["gpt-4o", "claude-sonnet", "llama-3-70b"];
    for (i, span) in spans.iter_mut().enumerate() {
        if i % 2 == 0 {
            span.attributes.insert(
                "gen_ai.request.model".into(),
                AttributeValue::String(models[i % 3].into()),
            );
            span.attributes.insert(
                "gen_ai.usage.input_tokens".into(),
                AttributeValue::Int((i as i64 * 37) % 4000),
            );
            span.attributes.insert(
                "gen_ai.usage.output_tokens".into(),
                AttributeValue::Int((i as i64 * 11) % 1000),
            );
        }
    }
    spans
}

fn parquet_sizes(batch: &RecordBatch) -> (usize, BTreeMap<String, i64>) {
    let props = WriterProperties::builder()
        .set_compression(Compression::ZSTD(ZstdLevel::default()))
        .build();
    let mut out = Vec::new();
    let mut writer = ArrowWriter::try_new(&mut out, batch.schema(), Some(props)).unwrap();
    writer.write(batch).unwrap();
    writer.close().unwrap();
    let reader = SerializedFileReader::new(bytes::Bytes::from(out.clone())).unwrap();
    let mut sizes: BTreeMap<String, i64> = BTreeMap::new();
    for rg in reader.metadata().row_groups() {
        for col in rg.columns() {
            let top = col.column_path().parts()[0].clone();
            *sizes.entry(top).or_default() += col.compressed_size();
        }
    }
    (out.len(), sizes)
}

/// Reorders spans in place before a segment is written.
type SpanOrder = Box<dyn Fn(&mut Vec<Span>)>;

fn main() {
    let spans = dataset();
    let segment = Segment::new(spans.clone());
    let total_v2 = segment.serialize().unwrap().len();
    let logical = columnar::spans_to_record_batch(&segment.spans).unwrap();
    let storage = columnar::to_storage_batch(&logical).unwrap();
    let (total_pq, pq) = parquet_sizes(&logical);

    println!("v2 file: {} B, parquet file: {} B\n", total_v2, total_pq);
    println!(
        "{:<32} {:>12} {:>12}",
        "column (v2 storage schema)", "vortex B", "parquet B"
    );
    let mut rows = Vec::new();
    for (i, field) in storage.schema().fields().iter().enumerate() {
        let single = storage.project(&[i]).unwrap();
        let size = lmql_storage::segment::vortex_size_of_batch(&single).unwrap();
        // Parquet is written with the logical schema (ids as 16/8 bytes).
        let pq_name = match field.name().as_str() {
            "trace_id_hi" | "trace_id_lo" => "trace_id",
            other => other,
        };
        let pq_size = pq.get(pq_name).copied().unwrap_or(0);
        rows.push((size, field.name().clone(), pq_size));
    }
    rows.sort_by_key(|r| std::cmp::Reverse(r.0));
    for (size, name, pq_size) in rows {
        println!("{:<32} {:>12} {:>12}", name, size, pq_size);
    }

    // Writer settings and row orders.
    println!("\n{:<44} {:>10} {:>10}", "variant", "file B", "attrs B");
    let attrs_idx = storage.schema().index_of("attributes").unwrap();
    let orders: Vec<(&str, SpanOrder)> = vec![
        (
            "project, start_time (current)",
            Box::new(|s: &mut Vec<Span>| columnar::sort_spans(s)),
        ),
        (
            "project, service, name, start_time",
            Box::new(|s: &mut Vec<Span>| {
                s.sort_by(|a, b| {
                    (
                        a.project.as_str(),
                        a.resource.service_name(),
                        a.name.as_str(),
                        a.start_time,
                    )
                        .cmp(&(
                            b.project.as_str(),
                            b.resource.service_name(),
                            b.name.as_str(),
                            b.start_time,
                        ))
                })
            }),
        ),
        (
            "project, name, start_time",
            Box::new(|s: &mut Vec<Span>| {
                s.sort_by(|a, b| {
                    (a.project.as_str(), a.name.as_str(), a.start_time).cmp(&(
                        b.project.as_str(),
                        b.name.as_str(),
                        b.start_time,
                    ))
                })
            }),
        ),
        (
            "project, trace_id, start_time",
            Box::new(|s: &mut Vec<Span>| {
                s.sort_by(|a, b| {
                    (a.project.as_str(), a.trace_id().as_bytes(), a.start_time).cmp(&(
                        b.project.as_str(),
                        b.trace_id().as_bytes(),
                        b.start_time,
                    ))
                })
            }),
        ),
    ];
    for (label, order) in &orders {
        let mut sorted = spans.clone();
        order(&mut sorted);
        let logical = columnar::spans_to_record_batch(&sorted).unwrap();
        let batch = columnar::to_storage_batch(&logical).unwrap();
        let attrs = batch.project(&[attrs_idx]).unwrap();
        for (profile, rows) in [
            (lmql_storage::segment::CompressionProfile::Default, None),
            (lmql_storage::segment::CompressionProfile::Compact, None),
            (
                lmql_storage::segment::CompressionProfile::CompactPayload,
                None,
            ),
            (
                lmql_storage::segment::CompressionProfile::Compact,
                Some(16384usize),
            ),
        ] {
            let file = lmql_storage::segment::vortex_size_with(&batch, profile, rows).unwrap();
            let a = lmql_storage::segment::vortex_size_with(&attrs, profile, rows).unwrap();
            println!(
                "{:<44} {:>10} {:>10}",
                format!(
                    "{} {}{}",
                    label,
                    format!("{:?}", profile),
                    rows.map(|r| format!(" rows={}", r)).unwrap_or_default()
                ),
                file,
                a
            );
        }
    }
}
