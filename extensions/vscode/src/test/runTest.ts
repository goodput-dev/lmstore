// Runs the integration suite inside a downloaded VS Code
// (`npm run test:vscode`). Needs a display: on headless Linux run it under
// `xvfb-run -a`.
import * as path from 'node:path'
import { runTests } from '@vscode/test-electron'

async function main() {
  const extensionDevelopmentPath = path.resolve(__dirname, '../..')
  const extensionTestsPath = path.resolve(__dirname, './suite/index')
  await runTests({
    extensionDevelopmentPath,
    extensionTestsPath,
    launchArgs: ['--disable-extensions', '--disable-gpu', '--no-sandbox', ...(process.env.LMSTORE_TEST_HEADLESS ? ['--ozone-platform=headless'] : [])],
  })
}

main().catch((err) => {
  console.error('Integration tests failed:', err)
  process.exit(1)
})
