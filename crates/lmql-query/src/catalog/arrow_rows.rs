//! Arrow to row conversion shared by the Parquet and Vortex file readers.

use arrow::array::*;
use arrow::datatypes::{DataType, Schema};
use std::borrow::Cow;

use super::file_reader::FileRow;
use super::table::{ColumnInfo, ColumnType, TableSchema};
use crate::exec::Value;

/// Convert Arrow DataType to our ColumnType
pub fn arrow_type_to_column_type(dt: &DataType) -> ColumnType {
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
pub fn arrow_schema_to_table_schema(schema: &Schema) -> TableSchema {
    let columns = schema
        .fields()
        .iter()
        .map(|field| ColumnInfo {
            name: field.name().clone(),
            column_type: arrow_type_to_column_type(field.data_type()),
            nullable: field.is_nullable(),
        })
        .collect();
    TableSchema::with_columns(columns)
}

/// Extract value from Arrow array at given index
pub fn extract_value(array: &dyn Array, idx: usize) -> Value {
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
        DataType::Binary | DataType::LargeBinary | DataType::FixedSizeBinary(_) => {
            // Ids and hashes: lowercase hex, like span.trace_id in span rows
            let bytes: &[u8] = match array.data_type() {
                DataType::Binary => array.as_binary::<i32>().value(idx),
                DataType::LargeBinary => array.as_binary::<i64>().value(idx),
                _ => array.as_fixed_size_binary().value(idx),
            };
            Value::String(bytes.iter().map(|b| format!("{:02x}", b)).collect())
        }
        DataType::Utf8View => Value::String(array.as_string_view().value(idx).to_string()),
        _ => {
            // Lists, structs and other nested types: Arrow's display format
            match arrow::util::display::array_value_to_string(array, idx) {
                Ok(s) => Value::String(s),
                Err(_) => Value::Null,
            }
        }
    }
}

/// Convert every row of a record batch to a [`FileRow`].
pub fn batch_to_rows(batch: &arrow::record_batch::RecordBatch) -> Vec<FileRow> {
    let schema = batch.schema();
    (0..batch.num_rows())
        .map(|row_idx| {
            schema
                .fields()
                .iter()
                .zip(batch.columns())
                .map(|(field, column)| {
                    (
                        Cow::Owned(field.name().clone()),
                        extract_value(column.as_ref(), row_idx),
                    )
                })
                .collect()
        })
        .collect()
}
