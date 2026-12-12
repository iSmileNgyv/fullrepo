import { cpSync } from 'node:fs'

const output = new URL('../.next/', import.meta.url)
cpSync(new URL('static/', output), new URL('standalone/.next/static/', output), { recursive: true })
process.env.HOSTNAME ??= '127.0.0.1'
await import(new URL('standalone/server.js', output))
