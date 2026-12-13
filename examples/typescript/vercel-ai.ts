// Vercel AI SDK with its OpenTelemetry integration (@ai-sdk/otel), into LMStore.
//   OPENAI_BASE_URL=http://localhost:8080/v1 OPENAI_API_KEY=sk-test npx tsx vercel-ai.ts
import { createOpenAI } from '@ai-sdk/openai'
import { OpenTelemetry } from '@ai-sdk/otel'
import { generateText, registerTelemetry } from 'ai'
import { model, session, setup } from './_lmstore.ts'

const provider = setup('example-vercel-ai')
registerTelemetry(new OpenTelemetry())

// .chat(): simllm and most OpenAI-compatible servers speak Chat Completions
const openai = createOpenAI({ baseURL: process.env.OPENAI_BASE_URL })
await session('vercel-ai', async () => {
  const { text } = await generateText({ model: openai.chat(model()), prompt: 'What is OTLP?', maxOutputTokens: 32 })
  console.log(text)
})
await provider.shutdown()
