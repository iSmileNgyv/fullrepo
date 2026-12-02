import { bundledLanguages, createHighlighter } from 'shiki'
import type { HighlighterGeneric } from 'shiki'
import { createJavaScriptRegexEngine } from 'shiki/engine/javascript'
import { baseName, extOf } from './format'

export interface Token {
  content: string
  /** inline style carrying `--shiki-light` / `--shiki-dark` custom properties */
  style?: Record<string, string>
}

const LANG_BY_EXT: Record<string, string> = {
  rs: 'rust', ts: 'typescript', tsx: 'tsx', js: 'javascript', jsx: 'jsx', mjs: 'javascript',
  cjs: 'javascript', json: 'json', md: 'markdown', yml: 'yaml', yaml: 'yaml', toml: 'toml',
  py: 'python', java: 'java', kt: 'kotlin', go: 'go', rb: 'ruby', php: 'php', c: 'c',
  h: 'c', cpp: 'cpp', cc: 'cpp', hpp: 'cpp', cs: 'csharp', sh: 'bash', bash: 'bash',
  zsh: 'bash', sql: 'sql', html: 'html', htm: 'html', css: 'css', scss: 'scss', xml: 'xml',
  svg: 'xml', vue: 'vue', swift: 'swift', gradle: 'groovy', dockerfile: 'docker', tf: 'hcl',
  lua: 'lua', ini: 'ini', properties: 'properties', proto: 'proto', graphql: 'graphql',
}

const LANG_BY_NAME: Record<string, string> = {
  dockerfile: 'docker', makefile: 'make', 'cargo.lock': 'toml', '.gitignore': 'ini',
}

export function languageFor(path: string): string | null {
  const byName = LANG_BY_NAME[baseName(path).toLowerCase()]
  const lang = byName ?? LANG_BY_EXT[extOf(path)]
  return lang && lang in bundledLanguages ? lang : null
}

type Hl = HighlighterGeneric<string, string>
let highlighter: Promise<Hl> | null = null

function getHighlighter(): Promise<Hl> {
  highlighter ??= createHighlighter({
    themes: ['github-light', 'github-dark'],
    langs: [],
    engine: createJavaScriptRegexEngine(),
  }) as Promise<Hl>
  return highlighter
}

/** Highlight to one token list per line. Falls back to plain lines on any failure. */
export async function highlightLines(code: string, path: string): Promise<Token[][]> {
  const plain = () => code.split('\n').map((line) => [{ content: line }])
  const lang = languageFor(path)
  if (!lang) return plain()
  try {
    const hl = await getHighlighter()
    await hl.loadLanguage(lang)
    const { tokens } = hl.codeToTokens(code, {
      lang,
      themes: { light: 'github-light', dark: 'github-dark' },
      defaultColor: false,
    })
    return tokens.map((line) =>
      line.map((t) => ({ content: t.content, style: t.htmlStyle as Record<string, string> })),
    )
  } catch {
    return plain()
  }
}
