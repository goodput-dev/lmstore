//! rkyv wrapper types for external types that don't implement Archive
//!
//! This module provides wrappers for types like chrono::DateTime that need
//! custom serialization for rkyv.
//!
//! Note: For full Span serialization, we use serde_json since DateTime<Utc>
//! and HashMap require complex handling with rkyv. The simple types (TraceId,
//! SpanId, SpanKind, etc.) have rkyv derives for potential future optimization.

use chrono::{DateTime, TimeZone, Utc};
use rkyv::with::{ArchiveWith, DeserializeWith, SerializeWith};
use rkyv::{Archive, Archived, Fallible, Resolver};

/// Wrapper for DateTime<Utc> that stores as i64 milliseconds
///
/// Usage: `#[with(DateTimeWrapper)]` on fields
pub struct DateTimeWrapper;

impl ArchiveWith<DateTime<Utc>> for DateTimeWrapper {
    type Archived = Archived<i64>;
    type Resolver = Resolver<i64>;

    unsafe fn resolve_with(
        field: &DateTime<Utc>,
        pos: usize,
        resolver: Self::Resolver,
        out: *mut Self::Archived,
    ) {
        let millis = field.timestamp_millis();
        millis.resolve(pos, resolver, out);
    }
}

impl<S: Fallible + ?Sized> SerializeWith<DateTime<Utc>, S> for DateTimeWrapper
where
    i64: rkyv::Serialize<S>,
{
    fn serialize_with(
        field: &DateTime<Utc>,
        serializer: &mut S,
    ) -> Result<Self::Resolver, S::Error> {
        let millis = field.timestamp_millis();
        rkyv::Serialize::serialize(&millis, serializer)
    }
}

impl<D: Fallible + ?Sized> DeserializeWith<Archived<i64>, DateTime<Utc>, D> for DateTimeWrapper {
    fn deserialize_with(field: &Archived<i64>, _: &mut D) -> Result<DateTime<Utc>, D::Error> {
        let millis: i64 = (*field).into();
        Ok(Utc
            .timestamp_millis_opt(millis)
            .single()
            .unwrap_or_else(Utc::now))
    }
}
