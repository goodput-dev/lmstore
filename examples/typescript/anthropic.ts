// Anthropic TypeScript SDK, traced with OpenInference, into LMStore.
//   ANTHROPIC_BASE_URL=http://localhost:8080 ANTHROPIC_API_KEY=sk-test npx tsx anthropic.ts
import { AnthropicInstrumentation } from '@arizeai/openinference-instrumentation-anthropic'
import Anthropic from '@anthropic-ai/sdk'
import { session, setup } from './_lmstore.ts'

const provider = setup('example-anthropic-ts')
const instrumentation = new AnthropicInstrumentation()
instrumentation.setTracerProvider(provider)
instrumentation.manuallyInstrument(Anthropic)

const client = new Anthropic()
await session('anthropic-ts', async () => {
  const r = await client.messages.create({
    model: process.env.EXAMPLE_MODEL ?? 'claude-3-sonnet',
    max_tokens: 32,
    messages: [{ role: 'user', content: 'What is OTLP?' }],
  })
  console.log(r.content)
})
await provider.shutdown()
