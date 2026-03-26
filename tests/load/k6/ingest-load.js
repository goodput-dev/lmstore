// LMQL Ingest Load Test
//
// Tests OTLP ingest performance using HTTP/JSON protocol.
// Note: For true gRPC testing, use a dedicated gRPC load testing tool.
//
// Usage: k6 run --env LMQL_HTTP_URL=http://localhost:8080 ingest-load.js

import http from 'k6/http';
import { check, sleep } from 'k6';
import { Rate, Trend, Counter } from 'k6/metrics';
import { config, getHeaders } from './config.js';
import { randomString, randomIntBetween } from 'https://jslib.k6.io/k6-utils/1.2.0/index.js';

// Custom metrics
const ingestDuration = new Trend('lmql_ingest_duration', true);
const ingestErrors = new Rate('lmql_ingest_errors');
const spansIngested = new Counter('lmql_spans_ingested');

// Test scenarios
export const options = {
  scenarios: {
    // Sustained high throughput
    sustained: {
      executor: 'constant-arrival-rate',
      rate: 1000,          // 1000 batches per second
      timeUnit: '1s',
      duration: config.duration,
      preAllocatedVUs: 50,
      maxVUs: 100,
    },
  },
  thresholds: {
    'lmql_ingest_duration': [`p(95)<${config.thresholds.ingestP95 * 1000}`],
    'lmql_ingest_errors': [`rate<${config.thresholds.errorRate}`],
    'http_req_failed': ['rate<0.01'],
  },
};

// Service names for generating spans
const services = [
  'api-gateway',
  'user-service',
  'order-service',
  'payment-service',
  'inventory-service',
  'notification-service',
];

const operations = [
  'HTTP GET',
  'HTTP POST',
  'gRPC call',
  'database query',
  'cache lookup',
  'external API',
];

function generateSpan(traceId, parentSpanId) {
  const spanId = randomString(16, 'abcdef0123456789');
  const service = services[randomIntBetween(0, services.length - 1)];
  const operation = operations[randomIntBetween(0, operations.length - 1)];
  const startTime = Date.now() * 1000000; // nanoseconds
  const duration = randomIntBetween(1, 500) * 1000000; // 1-500ms in ns

  return {
    traceId: traceId,
    spanId: spanId,
    parentSpanId: parentSpanId || '',
    name: operation,
    kind: 'SPAN_KIND_SERVER',
    startTimeUnixNano: startTime.toString(),
    endTimeUnixNano: (startTime + duration).toString(),
    attributes: [
      { key: 'service.name', value: { stringValue: service } },
      { key: 'http.method', value: { stringValue: 'GET' } },
      { key: 'http.status_code', value: { intValue: 200 } },
      { key: 'http.url', value: { stringValue: `/api/v1/${operation.toLowerCase().replace(' ', '/')}` } },
    ],
    status: { code: 'STATUS_CODE_OK' },
  };
}

function generateTrace(spanCount) {
  const traceId = randomString(32, 'abcdef0123456789');
  const spans = [];

  // Root span
  const rootSpan = generateSpan(traceId, null);
  spans.push(rootSpan);

  // Child spans
  for (let i = 1; i < spanCount; i++) {
    const parentIdx = randomIntBetween(0, spans.length - 1);
    spans.push(generateSpan(traceId, spans[parentIdx].spanId));
  }

  return spans;
}

function generateOtlpPayload(batchSize) {
  const spans = [];
  const spansPerTrace = randomIntBetween(3, 10);
  const traceCount = Math.ceil(batchSize / spansPerTrace);

  for (let i = 0; i < traceCount; i++) {
    spans.push(...generateTrace(spansPerTrace));
  }

  // OTLP JSON format
  return {
    resourceSpans: [
      {
        resource: {
          attributes: [
            { key: 'service.name', value: { stringValue: 'load-test' } },
            { key: 'service.version', value: { stringValue: '1.0.0' } },
          ],
        },
        scopeSpans: [
          {
            scope: {
              name: 'k6-load-test',
              version: '1.0.0',
            },
            spans: spans.slice(0, batchSize),
          },
        ],
      },
    ],
  };
}

export default function () {
  // Generate batch of spans (10-100 spans per batch)
  const batchSize = randomIntBetween(10, 100);
  const payload = JSON.stringify(generateOtlpPayload(batchSize));

  const params = {
    headers: {
      ...getHeaders(),
      'Content-Type': 'application/json',
    },
  };

  const startTime = Date.now();
  // Note: Using HTTP endpoint. For actual OTLP ingestion,
  // would need proper /v1/traces endpoint or gRPC client
  const response = http.post(`${config.httpUrl}/v1/traces`, payload, params);
  const duration = Date.now() - startTime;

  // Record metrics
  ingestDuration.add(duration);

  const success = check(response, {
    'status is 2xx': (r) => r.status >= 200 && r.status < 300,
  });

  if (success) {
    spansIngested.add(batchSize);
    ingestErrors.add(0);
  } else {
    ingestErrors.add(1);
    if (response.status !== 404) {
      // 404 is expected if endpoint not implemented
      console.log(`Ingest failed: status ${response.status}, body: ${response.body}`);
    }
  }

  // Minimal delay to maintain high throughput
  sleep(0.01);
}

export function handleSummary(data) {
  return {
    'stdout': textSummary(data),
    'results/ingest-load-summary.json': JSON.stringify(data, null, 2),
  };
}

function textSummary(data) {
  let summary = '\n=== LMQL Ingest Load Test Summary ===\n\n';

  const totalSpans = data.metrics.lmql_spans_ingested?.values.count || 0;
  const duration = data.state.testRunDurationMs / 1000;
  const throughput = totalSpans / duration;

  summary += `  Total Spans Ingested: ${totalSpans}\n`;
  summary += `  Test Duration: ${duration.toFixed(2)}s\n`;
  summary += `  Throughput: ${throughput.toFixed(2)} spans/sec\n`;
  summary += `  Ingest Duration P95: ${data.metrics.lmql_ingest_duration?.values['p(95)'] || 'N/A'}ms\n`;
  summary += `  Ingest Error Rate: ${(data.metrics.lmql_ingest_errors?.values.rate || 0) * 100}%\n`;

  return summary;
}
