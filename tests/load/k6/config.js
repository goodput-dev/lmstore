// LMQL Load Test Configuration

export const config = {
  // Target server
  httpUrl: __ENV.LMQL_HTTP_URL || 'http://localhost:8080',
  otlpUrl: __ENV.LMQL_OTLP_URL || 'localhost:4317',

  // Authentication
  apiKey: __ENV.LMQL_API_KEY || '',

  // Test parameters
  virtualUsers: parseInt(__ENV.VUS) || 10,
  duration: __ENV.DURATION || '5m',

  // Thresholds
  thresholds: {
    queryP95: 1.0,        // 1 second
    queryP99: 5.0,        // 5 seconds
    ingestP95: 0.1,       // 100ms
    errorRate: 0.01,      // 1%
  }
};

export function getHeaders() {
  const headers = {
    'Content-Type': 'application/json',
  };
  if (config.apiKey) {
    headers['Authorization'] = `Bearer ${config.apiKey}`;
  }
  return headers;
}
