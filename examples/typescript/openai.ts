// OpenAI Node SDK, traced with OpenInference, into LMStore.
//   OPENAI_BASE_URL=http://localhost:8080/v1 OPENAI_API_KEY=sk-test npx tsx openai.ts
import { OpenAIInstrumentation } from '@arizeai/openinference-instrumentation-openai'
import OpenAI from 'openai'
import { model, session, setup } from './_lmstore.ts'

const provider = setup('example-openai-ts')
const instrumentation = new OpenAIInstrumentation()
instrumentation.setTracerProvider(provider)
instrumentation.manuallyInstrument(OpenAI) // ESM: patch the imported module

const client = new OpenAI()
await session('openai-ts', async () => {
  for (const question of ['What is OTLP?', 'And OpenInference?']) {
    const r = await client.chat.completions.create({
      model: model(),
      messages: [{ role: 'user', content: question }],
      max_tokens: 32,
    })
    console.log(r.choices[0].message.content)
  }
})
await provider.shutdown()
