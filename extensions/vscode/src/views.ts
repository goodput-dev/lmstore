import * as vscode from 'vscode'
import type { LmstoreClient } from './client'
import { formatDuration } from './format'
import { eventSessions, rootSpans, traceSpans, traceSummaries, type Window } from './lmql'
import {
  joinTraces,
  sessionDescription,
  sessions,
  spanTree,
  traceDescription,
  type SessionSummary,
  type SpanNode,
  type TraceSummary,
} from './model'

/** What the views need from the extension: the client and the project. */
export interface Source {
  client(): LmstoreClient | undefined
  project(): string | undefined
  window(): Window
}

export type Item =
  | { kind: 'trace'; trace: TraceSummary }
  | { kind: 'span'; traceId: string; span: SpanNode }
  | { kind: 'session'; session: SessionSummary }
  | { kind: 'message'; text: string; error?: boolean }

function message(text: string, error = false): Item {
  return { kind: 'message', text, error }
}

abstract class BaseProvider implements vscode.TreeDataProvider<Item> {
  protected readonly changed = new vscode.EventEmitter<Item | undefined>()
  readonly onDidChangeTreeData = this.changed.event

  constructor(protected source: Source) {}

  refresh(): void {
    this.changed.fire(undefined)
  }

  abstract getTreeItem(item: Item): vscode.TreeItem
  abstract getChildren(item?: Item): Promise<Item[]>

  protected messageItem(item: Extract<Item, { kind: 'message' }>): vscode.TreeItem {
    const t = new vscode.TreeItem(item.text)
    t.iconPath = new vscode.ThemeIcon(item.error ? 'warning' : 'info')
    return t
  }
}

export class TracesProvider extends BaseProvider {
  private spans = new Map<string, SpanNode[]>()

  override refresh(): void {
    this.spans.clear()
    super.refresh()
  }

  getTreeItem(item: Item): vscode.TreeItem {
    if (item.kind === 'message') return this.messageItem(item)
    if (item.kind === 'trace') {
      const t = new vscode.TreeItem(item.trace.name, vscode.TreeItemCollapsibleState.Collapsed)
      t.id = `trace:${item.trace.traceId}`
      t.description = traceDescription(item.trace)
      t.tooltip = `${item.trace.service}\n${item.trace.traceId}`
      t.contextValue = 'trace'
      t.iconPath = new vscode.ThemeIcon(
        item.trace.errors ? 'error' : 'pass',
        new vscode.ThemeColor(item.trace.errors ? 'errorForeground' : 'testing.iconPassed'),
      )
      return t
    }
    if (item.kind === 'span') {
      const s = item.span
      const t = new vscode.TreeItem(
        s.name,
        s.children.length ? vscode.TreeItemCollapsibleState.Collapsed : vscode.TreeItemCollapsibleState.None,
      )
      t.id = `span:${item.traceId}:${s.spanId}`
      t.description = [formatDuration(s.durationMs), s.model].filter(Boolean).join(' · ')
      t.tooltip = s.status
      t.contextValue = 'span'
      const isError = s.status.startsWith('error')
      t.iconPath = new vscode.ThemeIcon(
        isError ? 'error' : s.model ? 'sparkle' : s.attributes['gen_ai.tool.name'] ? 'tools' : 'circle-small',
        isError ? new vscode.ThemeColor('errorForeground') : undefined,
      )
      t.command = { command: 'lmstore.showDetails', title: 'Show details', arguments: [item] }
      return t
    }
    return new vscode.TreeItem('')
  }

  async getChildren(item?: Item): Promise<Item[]> {
    const client = this.source.client()
    if (!client) return []
    try {
      if (!item) {
        const w = this.source.window()
        const project = this.source.project()
        const [summaries, roots] = await Promise.all([
          client.query(traceSummaries(w), project),
          client.query(rootSpans(w), project),
        ])
        const traces = joinTraces(summaries.rows, roots.rows).slice(0, 100)
        if (traces.length === 0) return [message(`No traces in the last ${w}.`)]
        return traces.map((trace) => ({ kind: 'trace', trace }))
      }
      if (item.kind === 'trace') {
        let tree = this.spans.get(item.trace.traceId)
        if (!tree) {
          const r = await client.query(traceSpans(item.trace.traceId), this.source.project())
          tree = spanTree(r.rows)
          this.spans.set(item.trace.traceId, tree)
        }
        return tree.map((span) => ({ kind: 'span', traceId: item.trace.traceId, span }))
      }
      if (item.kind === 'span') {
        return item.span.children.map((span) => ({ kind: 'span', traceId: item.traceId, span }))
      }
    } catch (e) {
      return [message(e instanceof Error ? e.message : String(e), true)]
    }
    return []
  }
}

export class SessionsProvider extends BaseProvider {
  getTreeItem(item: Item): vscode.TreeItem {
    if (item.kind === 'message') return this.messageItem(item)
    if (item.kind === 'session') {
      const s = item.session
      const t = new vscode.TreeItem(s.sessionId.length > 24 ? `${s.sessionId.slice(0, 24)}…` : s.sessionId)
      t.id = `session:${s.sessionId}`
      t.description = sessionDescription(s)
      t.tooltip = s.sessionId
      t.contextValue = 'session'
      t.iconPath = new vscode.ThemeIcon('comment-discussion')
      t.command = { command: 'lmstore.openInBrowser', title: 'Open in web UI', arguments: [item] }
      return t
    }
    return new vscode.TreeItem('')
  }

  async getChildren(item?: Item): Promise<Item[]> {
    const client = this.source.client()
    if (!client || item) return []
    try {
      const r = await client.query(eventSessions(this.source.window()), this.source.project())
      const list = sessions(r.rows).slice(0, 100)
      return list.map((session) => ({ kind: 'session', session }))
    } catch (e) {
      return [message(e instanceof Error ? e.message : String(e), true)]
    }
  }
}
