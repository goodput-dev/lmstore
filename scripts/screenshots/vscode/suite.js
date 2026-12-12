// Loaded by VS Code as --extensionTestsPath: connects the LMStore extension
// to a running server, shows its views, then waits so the window can be
// captured over the DevTools protocol.
const vscode = require('vscode')
exports.run = async function () {
  const ext = vscode.extensions.getExtension('goodput.lmstore')
  await ext.activate()
  const ok = await vscode.commands.executeCommand('lmstore.connect', process.env.LMSTORE_URL, process.env.LMSTORE_KEY)
  console.log('connected', ok)
  await vscode.commands.executeCommand('workbench.view.extension.lmstore')
  await new Promise((r) => setTimeout(r, 3000))
  await vscode.commands.executeCommand('lmstore.refresh')
  require('fs').writeFileSync(process.env.SHOT_READY, 'ready')
  await new Promise((r) => setTimeout(r, Number(process.env.SHOT_WAIT_MS || 120000)))
}
