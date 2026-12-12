import type { DocActor, DocPageSummary } from '../../lib/api'

export const contextTitles: Record<string, string> = {
  overview: 'Overview',
  architecture: 'Architecture',
  business_rules: 'Business rules',
  coding_standards: 'Coding standards',
  access_rules: 'Access rules',
  known_issues: 'Known issues',
}

export function actorLabel(actor: DocActor | null | undefined): string {
  if (!actor) return 'system'
  const kind = actor.actorKind === 'ai' ? `agent${actor.agent ? ` ${actor.agent}` : ''}` : 'human'
  return actor.email ? `${kind} (${actor.email})` : kind
}

export function byOrder(a: DocPageSummary, b: DocPageSummary): number {
  return a.position - b.position || a.title.localeCompare(b.title)
}

export const draftKey = (repo: string, id: string) => `fullrepo:doc-draft:${repo}:${id}`
