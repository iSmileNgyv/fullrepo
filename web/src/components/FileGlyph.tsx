import Image from 'next/image'
import { File, FolderClosed, FolderOpen } from 'lucide-react'
import typescript from '../assets/file-icons/typescript.svg'
import javascript from '../assets/file-icons/javascript.svg'
import reactts from '../assets/file-icons/reactts.svg'
import reactjs from '../assets/file-icons/reactjs.svg'
import json from '../assets/file-icons/json.svg'
import markdown from '../assets/file-icons/markdown.svg'
import rust from '../assets/file-icons/rust.svg'
import python from '../assets/file-icons/python.svg'
import go from '../assets/file-icons/go.svg'
import css from '../assets/file-icons/css.svg'
import html from '../assets/file-icons/html.svg'
import yaml from '../assets/file-icons/yaml.svg'
import toml from '../assets/file-icons/toml.svg'
import docker from '../assets/file-icons/docker.svg'
import git from '../assets/file-icons/git.svg'
import npm from '../assets/file-icons/npm.svg'
import editorconfig from '../assets/file-icons/editorconfig.svg'
import shell from '../assets/file-icons/shell.svg'
import svg from '../assets/file-icons/svg.svg'
import java from '../assets/file-icons/java.svg'
import sql from '../assets/file-icons/sql.svg'
import { baseName, extOf } from '../lib/format'

const extensions = {
  ts: [typescript, 'TypeScript'], tsx: [reactts, 'TypeScript JSX'],
  js: [javascript, 'JavaScript'], jsx: [reactjs, 'JavaScript JSX'],
  mjs: [javascript, 'JavaScript'], cjs: [javascript, 'JavaScript'],
  json: [json, 'JSON'], jsonc: [json, 'JSON with comments'],
  md: [markdown, 'Markdown'], markdown: [markdown, 'Markdown'],
  rs: [rust, 'Rust'], py: [python, 'Python'], go: [go, 'Go'],
  css: [css, 'CSS'], scss: [css, 'SCSS'], html: [html, 'HTML'], htm: [html, 'HTML'],
  yaml: [yaml, 'YAML'], yml: [yaml, 'YAML'], toml: [toml, 'TOML'],
  sh: [shell, 'Shell'], bash: [shell, 'Shell'], zsh: [shell, 'Shell'],
  svg: [svg, 'SVG'], java: [java, 'Java'], sql: [sql, 'SQL'],
} satisfies Record<string, [typeof typescript, string]>

const filenames: Record<string, [typeof typescript, string]> = {
  dockerfile: [docker, 'Dockerfile'], '.dockerignore': [docker, 'Docker ignore'],
  '.fullrepoignore': [git, 'FullRepo ignore'], '.gitignore': [git, 'Git ignore'],
  '.gitattributes': [git, 'Git attributes'], '.editorconfig': [editorconfig, 'EditorConfig'],
  'package.json': [npm, 'Package manifest'], 'package-lock.json': [npm, 'Package lock'],
  'cargo.lock': [rust, 'Cargo lock'], 'cargo.toml': [rust, 'Cargo manifest'],
  'tsconfig.json': [typescript, 'TypeScript config'],
}

function fileType(path: string) {
  const name = baseName(path).toLowerCase()
  const ext = extOf(name)
  return filenames[name] ?? (extensions as Record<string, [typeof typescript, string]>)[ext]
}

export function fileTypeLabel(path: string) {
  return fileType(path)?.[1] ?? (extOf(path).toUpperCase() || 'File')
}

export function FileGlyph({ path, folder, open }: { path: string; folder?: boolean; open?: boolean }) {
  if (folder) {
    const Icon = open ? FolderOpen : FolderClosed
    return <Icon className="file-folder" size={15} aria-hidden />
  }
  const kind = fileType(path)
  if (!kind) return <File size={15} className="shrink-0 text-muted" aria-hidden />
  return <Image src={kind[0]} className="file-glyph" alt="" width={16} height={16} unoptimized />
}
