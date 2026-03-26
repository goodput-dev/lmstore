# LMStore REST API

LMStore provides a REST API for executing LMQL queries and managing the server.

## Base URL

```
http://localhost:8080/api
```

## Endpoints

### POST /query

Execute an LMQL query.

**Request**

```http
POST /api/query HTTP/1.1
Content-Type: application/json

{
  "query": "from spans() | where span.start_time > ago(1h) | limit 10"
}
```

**Response**

```json
{
  "stats": {
    "rows_returned": 10,
    "segments_scanned": 5,
    "execution_time_ms": 42
  },
  "rows": [
    {
      "span.name": "http.request",
      "span.duration_ms": 125,
      "span.resource.service_name": "api-gateway"
    }
  ]
}
```

**Error Response**

```json
{
  "error": {
    "code": "PARSE_ERROR",
    "message": "Unexpected token at line 1, column 15"
  }
}
```

### GET /health

Health check endpoint.

**Response**

```json
{
  "status": "ok"
}
```

### GET /status

Server status and statistics.

**Response**

```json
{
  "status": "running",
  "version": "0.1.0",
  "node_mode": "full",
  "uptime_secs": 3600,
  "stats": {
    "segment_count": 42,
    "spans_received": 1250000,
    "spans_valid": 1249850,
    "spans_rejected": 150,
    "segments_created": 42,
    "bytes_written": 536870912
  }
}
```

**Fields**

| Field | Description |
|-------|-------------|
| `status` | Server status: `running` |
| `version` | LMQL version |
| `node_mode` | Node mode: `full`, `ingest_only`, or `query_only` |
| `uptime_secs` | Server uptime in seconds |
| `stats.segment_count` | Total number of segments |
| `stats.spans_received` | Total spans received |
| `stats.spans_valid` | Total valid spans processed |
| `stats.spans_rejected` | Total spans rejected (validation errors) |

**Note**: In `query_only` mode, ingest statistics (`spans_received`, `spans_valid`, etc.) will be zero since query nodes do not receive OTLP data.

### GET /metrics

Prometheus-formatted metrics endpoint.

**Response**

```
# HELP lmql_server_uptime_seconds Server uptime in seconds
# TYPE lmql_server_uptime_seconds gauge
lmql_server_uptime_seconds 3600

# HELP lmql_spans_received_total Total spans received
# TYPE lmql_spans_received_total counter
lmql_spans_received_total 1250000

# HELP lmql_segments_total Total number of segments
# TYPE lmql_segments_total gauge
lmql_segments_total 42
```

## Query Parameters

### format

Output format: `json` (default), `csv`

```http
POST /api/query?format=csv
```

### timeout

Query timeout in milliseconds (default: 30000)

```http
POST /api/query?timeout=60000
```

## Error Codes

| Code | Description |
|------|-------------|
| `PARSE_ERROR` | Query syntax error |
| `TYPE_ERROR` | Invalid type or operation |
| `EXECUTION_ERROR` | Runtime error during query execution |
| `TIMEOUT` | Query exceeded timeout |
| `INTERNAL_ERROR` | Internal server error |

## Examples

### cURL

```bash
# Simple query
curl -X POST http://localhost:8080/api/query \
  -H "Content-Type: application/json" \
  -d '{"query": "from spans() | limit 10"}'

# Query with timeout
curl -X POST "http://localhost:8080/api/query?timeout=60000" \
  -H "Content-Type: application/json" \
  -d '{"query": "from spans() | summarize count() by span.name"}'

# CSV output
curl -X POST "http://localhost:8080/api/query?format=csv" \
  -H "Content-Type: application/json" \
  -d '{"query": "from spans() | select span.name, span.duration_ms | limit 100"}'
```

### Python

```python
import requests

response = requests.post(
    "http://localhost:8080/api/query",
    json={"query": "from spans() | limit 10"}
)

result = response.json()
for row in result["rows"]:
    print(row["span.name"], row["span.duration_ms"])
```

### JavaScript

```javascript
const response = await fetch("http://localhost:8080/api/query", {
  method: "POST",
  headers: { "Content-Type": "application/json" },
  body: JSON.stringify({
    query: "from spans() | limit 10"
  })
});

const result = await response.json();
console.log(result.rows);
```

## Rate Limiting

The API implements rate limiting to prevent abuse:

- Default: 100 requests per minute per IP
- Configurable via `LMQL_RATE_LIMIT` environment variable

When rate limited, the API returns HTTP 429:

```json
{
  "error": {
    "code": "RATE_LIMITED",
    "message": "Too many requests, please try again later"
  }
}
```
