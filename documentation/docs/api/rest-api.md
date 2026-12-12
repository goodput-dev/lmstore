# LMStore REST API

LMStore provides a REST API for executing LMQL queries and managing the server.

## Base URL

```
http://localhost:8080
```

Routes are at the root (`/query`, `/query/explain`, `/health`, `/status`,
`/metrics`, `/admin/...`); there is no `/api` prefix. The listen address is
`server.http_address` (`LMQL_SERVER_HTTP_ADDRESS`, `--http-address`).

## Authentication

Authentication is on by default. A request authenticates with one of:

- a **config API key** (`--api-key`, `LMQL_AUTH_API_KEYS`), which acts as a
  server administrator;
- a **project API key** (`lms_key_...`) created in the web UI or with
  `POST /api/projects/{project}/keys`, which reads only its project;
- the **session cookie** set by `POST /api/auth/login` (the web UI).

Send a key as a header:

```bash
curl -H "Authorization: Bearer <key>" ...   # or: -H "X-API-Key: <key>"
```

`/health`, `/metrics`, the sign-in endpoints and the web UI's files are
public. Without any configured key or user every other route answers `401`;
`LMQL_AUTH_ENABLED=false` (or `--no-auth`) turns authentication off for local
development. Users, roles, keys and quotas are described in
[Accounts, projects and keys](accounts.md), which also lists the `/api/*`
endpoints.

## Endpoints

### POST /query

Execute an LMQL query.

**Request**

```http
POST /query HTTP/1.1
Authorization: Bearer <key>
Content-Type: application/json

{
  "query": "from spans() | where span.start_time > ago(1h) | limit 10",
  "project": "default",
  "timeout_ms": 30000
}
```

`timeout_ms` is optional (default 30000). `project` (or the `x-lmql-project`
header) names the project for sources that name none. A signed-in user who
can read several projects must name one; see
[Querying a project](accounts.md#querying-a-project).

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
  "error": "Parse error",
  "code": "PARSE_ERROR",
  "details": "parse error at line 1, column 15: ..."
}
```

### POST /query/explain

Return the query plan without executing it. Same request body as `/query`.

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
curl -X POST http://localhost:8080/query \
  -H "Authorization: Bearer $LMSTORE_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"query": "from spans() | limit 10"}'

# Query with a longer timeout
curl -X POST http://localhost:8080/query \
  -H "Authorization: Bearer $LMSTORE_API_KEY" \
  -H "Content-Type: application/json" \
  -d '{"query": "from spans() | summarize count() by span.name", "timeout_ms": 60000}'
```

### Python

```python
import requests

response = requests.post(
    "http://localhost:8080/query",
    headers={"Authorization": f"Bearer {api_key}"},
    json={"query": "from spans() | limit 10"},
)

result = response.json()
for row in result["rows"]:
    print(row["span.name"], row["span.duration_ms"])
```

### JavaScript

```javascript
const response = await fetch("http://localhost:8080/query", {
  method: "POST",
  headers: {
    "Authorization": `Bearer ${apiKey}`,
    "Content-Type": "application/json",
  },
  body: JSON.stringify({
    query: "from spans() | limit 10"
  })
});

const result = await response.json();
console.log(result.rows);
```

## Rate Limiting

The HTTP API has one rate limiter for the whole server (not per client or
IP): 100 requests per second with bursts of up to 200. It is not configurable
yet.

When rate limited, the API returns HTTP 429:

```json
{
  "error": {
    "code": "RATE_LIMITED",
    "message": "Too many requests, please try again later"
  }
}
```
