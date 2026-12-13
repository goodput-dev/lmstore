// Mastra agent with Mastra's OpenTelemetry exporter, into LMStore.
//   OPENAI_BASE_URL=http://localhost:8080/v1 OPENAI_API_KEY=sk-test node mastra.ts
import { createOpenAI } from '@ai-sdk/openai'
import { Agent } from '@mastra/core/agent'
import { Mastra } from '@mastra/core/mastra'
import { Observability } from '@mastra/observability'
import { OtelExporter } from '@mastra/otel-exporter'

const endpoint = (process.env.OTEL_EXPORTER_OTLP_ENDPOINT ?? 'http://localhost:4318').replace(/\/$/, '')
const key = process.env.LMSTORE_INGEST_KEY
const serviceName = process.env.OTEL_SERVICE_NAME ?? 'example-mastra'

const exporter = new OtelExporter({
  provider: {
    custom: {
      endpoints: { traces: `${endpoint}/v1/traces` },
      protocol: 'http/protobuf',
      headers: key ? { Authorization: `Bearer ${key}` } : {},
    },
  },
  signals: { logs: false },
})

const openai = createOpenAI({ baseURL: process.env.OPENAI_BASE_URL })
const agent = new Agent({
  id: 'helper',
  name: 'helper',
  instructions: 'Answer in one sentence.',
  model: openai.chat(process.env.EXAMPLE_MODEL ?? 'gpt-4o-mini'),
})

const mastra = new Mastra({
  agents: { helper: agent },
  observability: new Observability({ configs: { otel: { serviceName, exporters: [exporter] } } }),
})

const r = await mastra.getAgent('helper').generate('What is OTLP?')
console.log(r.text)
await mastra.shutdown()
