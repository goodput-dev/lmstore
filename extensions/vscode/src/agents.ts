// What "Connect this editor's agents" writes. Pure functions, tested in
// plain Node.
//
// - GitHub Copilot Chat reads `github.copilot.chat.otel.*` settings. They
//   have no headers field, so the ingest key goes in the endpoint path
//   (`/k/<key>`), which LMStore's OTLP/HTTP receiver accepts.
// - Cline's exporter is configured only by `CLINE_OTEL_*` environment
//   variables read when VS Code starts, so the extension produces them for
//   the user's shell profile instead of writing settings.

/** The OTLP/HTTP base URL: the setting, else the server's host on port 4318. */
export function otlpBase(serverUrl: string, override?: string): string {
  if (override && override.trim()) return override.trim().replace(/\/+$/, '')
  try {
    const u = new URL(serverUrl)
    u.port = '4318'
    u.pathname = ''
    return u.toString().replace(/\/+$/, '')
  } catch {
    return 'http://localhost:4318'
  }
}

/** The endpoint for clients that cannot send headers: the key in the path. */
export function keyedEndpoint(base: string, ingestKey?: string): string {
  return ingestKey ? `${base}/k/${encodeURIComponent(ingestKey)}` : base
}

/** The Copilot Chat settings that export to LMStore. */
export function copilotSettings(base: string, ingestKey?: string, captureContent = false): Record<string, unknown> {
  return {
    'github.copilot.chat.otel.enabled': true,
    'github.copilot.chat.otel.exporterType': 'otlp-http',
    'github.copilot.chat.otel.otlpEndpoint': keyedEndpoint(base, ingestKey),
    'github.copilot.chat.otel.captureContent': captureContent,
  }
}

/** Cline's environment variables (Cline compares the flag to "true"). */
export function clineEnv(base: string, ingestKey?: string): Record<string, string> {
  return {
    CLINE_OTEL_TELEMETRY_ENABLED: 'true',
    CLINE_OTEL_LOGS_EXPORTER: 'otlp',
    CLINE_OTEL_METRICS_EXPORTER: 'otlp',
    CLINE_OTEL_EXPORTER_OTLP_PROTOCOL: 'http/protobuf',
    CLINE_OTEL_EXPORTER_OTLP_ENDPOINT: keyedEndpoint(base, ingestKey),
  }
}

/** Environment variables as shell lines (POSIX, or PowerShell on Windows). */
export function shellLines(env: Record<string, string>, platform: string = process.platform): string {
  const quote = (v: string) => `'${v.replace(/'/g, `'\\''`)}'`
  return Object.entries(env)
    .map(([k, v]) => (platform === 'win32' ? `$env:${k} = "${v.replace(/"/g, '`"')}"` : `export ${k}=${quote(v)}`))
    .join('\n')
}

/** Hide the key in text shown to the user. */
export function redact(text: string, ingestKey?: string): string {
  if (!ingestKey) return text
  const shown = ingestKey.length > 14 ? `${ingestKey.slice(0, 14)}…` : '…'
  return text.split(encodeURIComponent(ingestKey)).join(shown).split(ingestKey).join(shown)
}
