// LMQL Query Load Test
//
// Tests query endpoint performance under load.
// Usage: k6 run --env LMQL_HTTP_URL=http://localhost:8080 query-load.js

import http from 'k6/http';
import { check, sleep } from 'k6';
import { Rate, Trend } from 'k6/metrics';
import { config, getHeaders } from './config.js';

// Custom metrics
const queryDuration = new Trend('lmql_query_duration', true);
const queryErrors = new Rate('lmql_query_errors');

// Test scenarios
export const options = {
  scenarios: {
    // Sustained load
    sustained: {
      executor: 'constant-vus',
      vus: config.virtualUsers,
      duration: config.duration,
    },
    // Spike test (optional)
    // spike: {
    //   executor: 'ramping-vus',
    //   startVUs: 0,
    //   stages: [
    //     { duration: '1m', target: 50 },
    //     { duration: '30s', target: 100 },
    //     { duration: '1m', target: 50 },
    //     { duration: '30s', target: 0 },
    //   ],
    // },
  },
  thresholds: {
    'lmql_query_duration': [`p(95)<${config.thresholds.queryP95 * 1000}`],
    'lmql_query_errors': [`rate<${config.thresholds.errorRate}`],
    'http_req_failed': ['rate<0.01'],
  },
};

// Sample queries to run
const queries = [
  // Simple count query
  {
    name: 'count_spans',
    query: 'from spans() | count',
  },
  // Recent spans
  {
    name: 'recent_spans',
    query: 'from spans() | where timestamp > now() - 1h | limit 100',
  },
  // Filter by service
  {
    name: 'service_filter',
    query: 'from spans() | where service.name == "api-gateway" | limit 50',
  },
  // Aggregation
  {
    name: 'latency_percentiles',
    query: `
      from spans()
      | where timestamp > now() - 1h
      | summarize p50 = percentile(duration_ms, 50),
                 p99 = percentile(duration_ms, 99)
        by service.name
    `,
  },
  // Trace lookup
  {
    name: 'trace_lookup',
    query: 'from traces() | where trace_id == "abc123" | limit 1',
  },
];

export default function () {
  // Select a random query
  const queryDef = queries[Math.floor(Math.random() * queries.length)];

  const payload = JSON.stringify({
    query: queryDef.query,
    format: 'json',
  });

  const params = {
    headers: getHeaders(),
    tags: { query_name: queryDef.name },
  };

  const startTime = Date.now();
  const response = http.post(`${config.httpUrl}/query`, payload, params);
  const duration = Date.now() - startTime;

  // Record metrics
  queryDuration.add(duration, { query: queryDef.name });

  // Check response
  const success = check(response, {
    'status is 200': (r) => r.status === 200,
    'response has data': (r) => {
      try {
        const body = JSON.parse(r.body);
        return body.data !== undefined || body.results !== undefined;
      } catch {
        return false;
      }
    },
  });

  if (!success) {
    queryErrors.add(1);
    console.log(`Query failed: ${queryDef.name}, status: ${response.status}`);
  } else {
    queryErrors.add(0);
  }

  // Small delay between queries
  sleep(0.1);
}

export function handleSummary(data) {
  return {
    'stdout': textSummary(data, { indent: '  ' }),
    'results/query-load-summary.json': JSON.stringify(data, null, 2),
  };
}

function textSummary(data, opts) {
  const indent = opts.indent || '';
  let summary = '\n=== LMQL Query Load Test Summary ===\n\n';

  summary += `${indent}Total Requests: ${data.metrics.http_reqs.values.count}\n`;
  summary += `${indent}Failed Requests: ${data.metrics.http_req_failed.values.rate * 100}%\n`;
  summary += `${indent}Query Duration P95: ${data.metrics.lmql_query_duration?.values['p(95)'] || 'N/A'}ms\n`;
  summary += `${indent}Query Duration P99: ${data.metrics.lmql_query_duration?.values['p(99)'] || 'N/A'}ms\n`;
  summary += `${indent}Query Error Rate: ${(data.metrics.lmql_query_errors?.values.rate || 0) * 100}%\n`;

  return summary;
}
