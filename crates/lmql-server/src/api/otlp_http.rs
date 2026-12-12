//! OTLP/HTTP receiver: `POST /v1/traces`, `/v1/logs` and `/v1/metrics`.
//!
//! Traces are also accepted at the paths the Langfuse
//! (`/api/public/otel/v1/traces`) and LangSmith (`/otel/v1/traces`) SDKs
//! export to, and the SDKs' own ingest APIs are served alongside (see
//! [`compat`](super::compat)).
//!
//! Clients that cannot send headers (GitHub Copilot's VS Code settings,
//! Cline) can put the ingest key in the path instead:
//! `/k/{key}/v1/traces`, `/k/{key}/v1/logs` and `/k/{key}/v1/metrics`, i.e.
//! an OTLP endpoint of `http://host:4318/k/{key}`. The key then appears in
//! URLs (client settings, proxy and access logs), so only project ingest
//! keys are accepted there: admin and API keys get 403 and must be sent in a
//! header. Prefer headers where the client supports them.
//!
//! Follows the OTLP/HTTP specification:
//!
//! - bodies are binary protobuf (`application/x-protobuf`) or JSON
//!   (`application/json`), optionally `Content-Encoding: gzip`;
//! - the response is the signal's `Export*ServiceResponse` in the request's
//!   encoding, with `partial_success` when some items were rejected;
//! - failures carry a `google.rpc.Status` body; 429 and 503 are retryable.
//!
//! Requests are authenticated with [`IngestAuth`] and handled by the same
//! [`OtlpHandler`] as OTLP gRPC.

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
    Router,
};
use lmql_ingest::otlp::{ExportError, ExportRequest, ExportResponse, OtlpHandler};
use prost::Message;
use std::io::Read;
use std::sync::Arc;

use crate::middleware::ingest_auth::IngestAuth;

/// Largest accepted request body (compressed) and decompressed payload.
pub const MAX_BODY_BYTES: usize = 64 * 1024 * 1024;

const PROTOBUF: &str = "application/x-protobuf";
const JSON: &str = "application/json";

/// OTLP signals served under `/v1/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    Traces,
    Logs,
    Metrics,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    Protobuf,
    Json,
}

impl Encoding {
    fn content_type(self) -> &'static str {
        match self {
            Encoding::Protobuf => PROTOBUF,
            Encoding::Json => JSON,
        }
    }
}

#[derive(Clone)]
struct OtlpHttpState {
    handler: Arc<OtlpHandler>,
    auth: IngestAuth,
}

/// The OTLP/HTTP router.
pub fn otlp_http_router(handler: Arc<OtlpHandler>, auth: IngestAuth) -> Router {
    let compat = super::compat::router(handler.clone(), auth.clone());
    let state = OtlpHttpState { handler, auth };
    Router::new()
        .route("/v1/traces", post(traces))
        .route("/v1/logs", post(logs))
        .route("/v1/metrics", post(metrics))
        .route("/api/public/otel/v1/traces", post(traces))
        .route("/otel/v1/traces", post(traces))
        .route("/k/:key/v1/traces", post(keyed_traces))
        .route("/k/:key/v1/logs", post(keyed_logs))
        .route("/k/:key/v1/metrics", post(keyed_metrics))
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .with_state(state)
        .merge(compat)
}

async fn traces(state: State<OtlpHttpState>, headers: HeaderMap, body: Bytes) -> Response {
    export(state, Signal::Traces, headers, body, false).await
}

async fn logs(state: State<OtlpHttpState>, headers: HeaderMap, body: Bytes) -> Response {
    export(state, Signal::Logs, headers, body, false).await
}

async fn metrics(state: State<OtlpHttpState>, headers: HeaderMap, body: Bytes) -> Response {
    export(state, Signal::Metrics, headers, body, false).await
}

/// The key from the path, as an `Authorization` header (replacing any).
fn with_path_key(mut headers: HeaderMap, key: &str) -> HeaderMap {
    match header::HeaderValue::from_str(&format!("Bearer {key}")) {
        Ok(value) => {
            headers.insert(header::AUTHORIZATION, value);
        }
        Err(_) => {
            headers.remove(header::AUTHORIZATION);
        }
    }
    headers
}

async fn keyed_traces(
    state: State<OtlpHttpState>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    export(
        state,
        Signal::Traces,
        with_path_key(headers, &key),
        body,
        true,
    )
    .await
}

async fn keyed_logs(
    state: State<OtlpHttpState>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    export(
        state,
        Signal::Logs,
        with_path_key(headers, &key),
        body,
        true,
    )
    .await
}

async fn keyed_metrics(
    state: State<OtlpHttpState>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    export(
        state,
        Signal::Metrics,
        with_path_key(headers, &key),
        body,
        true,
    )
    .await
}

/// `google.rpc.Status`, the OTLP/HTTP error body.
#[derive(Clone, PartialEq, prost::Message)]
struct RpcStatus {
    #[prost(int32, tag = "1")]
    code: i32,
    #[prost(string, tag = "2")]
    message: String,
}

/// gRPC status codes used in error bodies.
mod code {
    pub const INVALID_ARGUMENT: i32 = 3;
    pub const PERMISSION_DENIED: i32 = 7;
    pub const RESOURCE_EXHAUSTED: i32 = 8;
    pub const UNIMPLEMENTED: i32 = 12;
    pub const UNAVAILABLE: i32 = 14;
    pub const UNAUTHENTICATED: i32 = 16;
}

fn error_response(
    status: StatusCode,
    code: i32,
    message: impl Into<String>,
    encoding: Encoding,
) -> Response {
    let body = RpcStatus {
        code,
        message: message.into(),
    };
    let bytes = match encoding {
        Encoding::Protobuf => body.encode_to_vec(),
        Encoding::Json => {
            serde_json::to_vec(&serde_json::json!({ "code": body.code, "message": body.message }))
                .unwrap_or_default()
        }
    };
    let mut response = (
        status,
        [(header::CONTENT_TYPE, encoding.content_type())],
        bytes,
    )
        .into_response();
    if matches!(
        status,
        StatusCode::TOO_MANY_REQUESTS | StatusCode::SERVICE_UNAVAILABLE
    ) {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, header::HeaderValue::from_static("1"));
    }
    response
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// The body encoding from `Content-Type` (protobuf when absent).
fn request_encoding(headers: &HeaderMap) -> Result<Encoding, String> {
    let Some(content_type) = header_str(headers, header::CONTENT_TYPE.as_str()) else {
        return Ok(Encoding::Protobuf);
    };
    let mime = content_type
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match mime.as_str() {
        "application/x-protobuf" | "application/protobuf" => Ok(Encoding::Protobuf),
        "application/json" => Ok(Encoding::Json),
        other => Err(format!(
            "unsupported content type {:?} (use {} or {})",
            other, PROTOBUF, JSON
        )),
    }
}

/// Undo `Content-Encoding` (gzip or identity), up to [`MAX_BODY_BYTES`].
fn decode_body(headers: &HeaderMap, body: Bytes) -> Result<Bytes, (StatusCode, String)> {
    let encoding = header_str(headers, header::CONTENT_ENCODING.as_str())
        .map(|e| e.trim().to_ascii_lowercase())
        .unwrap_or_default();
    match encoding.as_str() {
        "" | "identity" => Ok(body),
        "gzip" | "x-gzip" => {
            let mut out = Vec::new();
            flate2::read::MultiGzDecoder::new(&body[..])
                .take(MAX_BODY_BYTES as u64 + 1)
                .read_to_end(&mut out)
                .map_err(|e| (StatusCode::BAD_REQUEST, format!("invalid gzip body: {}", e)))?;
            if out.len() > MAX_BODY_BYTES {
                return Err((
                    StatusCode::PAYLOAD_TOO_LARGE,
                    format!("decompressed body exceeds {} bytes", MAX_BODY_BYTES),
                ));
            }
            Ok(Bytes::from(out))
        }
        other => Err((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            format!("unsupported content encoding {:?} (use gzip)", other),
        )),
    }
}

fn decode_message<M>(bytes: &[u8], encoding: Encoding) -> Result<M, String>
where
    M: prost::Message + Default + serde::de::DeserializeOwned,
{
    match encoding {
        Encoding::Protobuf => M::decode(bytes).map_err(|e| format!("invalid protobuf: {}", e)),
        Encoding::Json => serde_json::from_slice(bytes).map_err(|e| format!("invalid JSON: {}", e)),
    }
}

fn encode_message<M>(message: &M, encoding: Encoding) -> Vec<u8>
where
    M: prost::Message + serde::Serialize,
{
    match encoding {
        Encoding::Protobuf => message.encode_to_vec(),
        // Unset fields are omitted, as in the OTLP JSON encoding
        // (`{}` for a full success).
        Encoding::Json => match serde_json::to_value(message) {
            Ok(serde_json::Value::Object(mut fields)) => {
                fields.retain(|_, v| !v.is_null());
                serde_json::to_vec(&fields).unwrap_or_default()
            }
            Ok(other) => serde_json::to_vec(&other).unwrap_or_default(),
            Err(_) => Vec::new(),
        },
    }
}

/// Decode an export request of `signal`.
pub fn decode_request(signal: Signal, bytes: &[u8], json: bool) -> Result<ExportRequest, String> {
    let encoding = if json {
        Encoding::Json
    } else {
        Encoding::Protobuf
    };
    Ok(match signal {
        Signal::Traces => ExportRequest::Traces(decode_message(bytes, encoding)?),
        Signal::Logs => ExportRequest::Logs(decode_message(bytes, encoding)?),
        Signal::Metrics => ExportRequest::Metrics(decode_message(bytes, encoding)?),
    })
}

async fn export(
    State(state): State<OtlpHttpState>,
    signal: Signal,
    headers: HeaderMap,
    body: Bytes,
    path_key: bool,
) -> Response {
    let encoding = match request_encoding(&headers) {
        Ok(e) => e,
        Err(message) => {
            return error_response(
                StatusCode::UNSUPPORTED_MEDIA_TYPE,
                code::INVALID_ARGUMENT,
                message,
                Encoding::Json,
            )
        }
    };
    let get = |name: &str| header_str(&headers, name);
    let authenticated = if path_key {
        state.auth.authenticate_path_key(get)
    } else {
        state.auth.authenticate(get)
    };
    let ctx = match authenticated {
        Ok(ctx) => ctx,
        Err(e) => {
            lmql_core::metrics::record_ingest_auth_failure("http");
            let (status, grpc_code) = match e.http_status() {
                403 => (StatusCode::FORBIDDEN, code::PERMISSION_DENIED),
                429 => (StatusCode::TOO_MANY_REQUESTS, code::RESOURCE_EXHAUSTED),
                _ => (StatusCode::UNAUTHORIZED, code::UNAUTHENTICATED),
            };
            return error_response(status, grpc_code, e.to_string(), encoding);
        }
    };
    let body = match decode_body(&headers, body) {
        Ok(b) => b,
        Err((status, message)) => {
            return error_response(status, code::INVALID_ARGUMENT, message, encoding)
        }
    };
    let request = match decode_request(signal, &body, encoding == Encoding::Json) {
        Ok(r) => r,
        Err(message) => {
            return error_response(
                StatusCode::BAD_REQUEST,
                code::INVALID_ARGUMENT,
                message,
                encoding,
            )
        }
    };
    let request = match request {
        ExportRequest::Traces(mut traces) => {
            super::compat::langfuse::normalize(&mut traces);
            ExportRequest::Traces(traces)
        }
        other => other,
    };
    match state.handler.handle_export(request, &ctx).await {
        Ok(response) => {
            let bytes = match &response {
                ExportResponse::Traces(r) => encode_message(r, encoding),
                ExportResponse::Logs(r) => encode_message(r, encoding),
                ExportResponse::Metrics(r) => encode_message(r, encoding),
            };
            (
                StatusCode::OK,
                [(header::CONTENT_TYPE, encoding.content_type())],
                bytes,
            )
                .into_response()
        }
        Err(e) => {
            let (status, code) = match &e {
                ExportError::Backpressure => {
                    (StatusCode::TOO_MANY_REQUESTS, code::RESOURCE_EXHAUSTED)
                }
                ExportError::Unsupported(_) => (StatusCode::NOT_FOUND, code::UNIMPLEMENTED),
                ExportError::Internal(_) => (StatusCode::SERVICE_UNAVAILABLE, code::UNAVAILABLE),
            };
            error_response(status, code, e.to_string(), encoding)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;
    use flate2::write::GzEncoder;
    use std::io::Write;

    #[test]
    fn content_types() {
        let mut headers = HeaderMap::new();
        assert_eq!(request_encoding(&headers), Ok(Encoding::Protobuf));
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        assert_eq!(request_encoding(&headers), Ok(Encoding::Json));
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
        assert!(request_encoding(&headers).is_err());
    }

    #[test]
    fn gzip_bodies_are_inflated() {
        let mut gz = GzEncoder::new(Vec::new(), flate2::Compression::default());
        gz.write_all(b"hello").unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
        let body = decode_body(&headers, Bytes::from(gz.finish().unwrap())).unwrap();
        assert_eq!(&body[..], b"hello");
        assert_eq!(
            decode_body(&headers, Bytes::from_static(b"not gzip"))
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST
        );
        headers.insert(header::CONTENT_ENCODING, HeaderValue::from_static("br"));
        assert_eq!(
            decode_body(&headers, Bytes::new()).unwrap_err().0,
            StatusCode::UNSUPPORTED_MEDIA_TYPE
        );
    }

    #[test]
    fn json_requests_follow_the_otlp_mapping() {
        // Hex ids, string-encoded 64-bit integers, camelCase fields
        let body = br#"{"resourceLogs":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"svc"}}]},
            "scopeLogs":[{"logRecords":[{"timeUnixNano":"1700000000000000000","severityNumber":9,
            "body":{"stringValue":"hello"},"traceId":"5b8efff798038103d269b633813fc60c","spanId":"eee19b7ec3c1b174",
            "attributes":[{"key":"n","value":{"intValue":"42"}}]}]}]}]}"#;
        let ExportRequest::Logs(request) = decode_request(Signal::Logs, body, true).unwrap() else {
            panic!("expected logs");
        };
        let record = &request.resource_logs[0].scope_logs[0].log_records[0];
        assert_eq!(record.time_unix_nano, 1_700_000_000_000_000_000);
        assert_eq!(record.trace_id.len(), 16);
        assert_eq!(record.span_id.len(), 8);
        assert!(decode_request(Signal::Metrics, b"{not json", true).is_err());
        assert!(decode_request(Signal::Traces, b"\xff\xff", false).is_err());
    }
}
