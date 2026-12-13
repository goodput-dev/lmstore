// Shared setup for the TypeScript examples: a tracer provider that exports
// OTLP/HTTP (protobuf) to LMStore.
//
// Environment (all optional):
//   OTEL_EXPORTER_OTLP_ENDPOINT  LMStore's OTLP/HTTP base URL (http://localhost:4318)
//   LMSTORE_INGEST_KEY           a project ingest key (lms_ingest_...)
//   OTEL_SERVICE_NAME            service name the spans are stored under
//   OPENAI_BASE_URL / ANTHROPIC_BASE_URL point the SDKs at simllm or a real provider
import { context, trace } from '@opentelemetry/api'
import { AsyncLocalStorageContextManager } from '@opentelemetry/context-async-hooks'
import { OTLPTraceExporter } from '@opentelemetry/exporter-trace-otlp-proto'
import { resourceFromAttributes } from '@opentelemetry/resources'
import { SimpleSpanProcessor, TracerProvider } from '@opentelemetry/sdk-trace'

const ENDPOINT = (process.env.OTEL_EXPORTER_OTLP_ENDPOINT ?? 'http://localhost:4318').replace(/\/$/, '')
export const SESSION_ID = process.env.LMSTORE_EXAMPLE_SESSION ?? 'example-session-1'

export function setup(service: string): TracerProvider {
  const key = process.env.LMSTORE_INGEST_KEY
  const exporter = new OTLPTraceExporter({
    url: `${ENDPOINT}/v1/traces`,
    headers: key ? { Authorization: `Bearer ${key}` } : {},
  })
  const provider = new TracerProvider({
    resource: resourceFromAttributes({ 'service.name': process.env.OTEL_SERVICE_NAME ?? service }),
    spanProcessors: [new SimpleSpanProcessor({ exporter })],
  })
  context.setGlobalContextManager(new AsyncLocalStorageContextManager().enable())
  trace.setGlobalTracerProvider(provider)
  return provider
}

/** The model to ask for (simllm serves gpt-4o-mini and claude-3-sonnet). */
export const model = () => process.env.EXAMPLE_MODEL ?? 'gpt-4o-mini'

/** Run fn inside an agent span that carries the session id. */
export async function session<T>(name: string, fn: () => Promise<T>): Promise<T> {
  const tracer = trace.getTracer('example')
  return tracer.startActiveSpan(
    `invoke_agent ${name}`,
    { attributes: { 'gen_ai.operation.name': 'invoke_agent', 'gen_ai.conversation.id': SESSION_ID } },
    async (span) => {
      try {
        return await fn()
      } finally {
        span.end()
      }
    },
  )
}
