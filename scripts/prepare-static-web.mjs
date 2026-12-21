import { createHash, randomBytes } from 'node:crypto'
import { readdir, mkdir, writeFile, readFile } from 'node:fs/promises'
import { join } from 'node:path'
import { operationDocumentation } from '../server/openapi/operations.ts'

const output = process.argv[2] || '.output/public'
const mode = process.argv[3] || 'finish'
if (mode === 'id') {
  process.stdout.write(`${Date.now().toString(36)}-${randomBytes(6).toString('hex')}`)
  process.exit(0)
}
const buildId = process.env.MAGNAT_WEB_BUILD_ID
if (!buildId || !/^[a-zA-Z0-9._-]{1,256}$/.test(buildId)) throw new Error('Missing build identifier')
await mkdir(join(output, 'docs'), { recursive: true })
const publicPaths = new Set(['/api/health', '/api/app-version', '/api/auth/brand', ...['claim', 'create', 'inspect', 'poll'].map(action => `/api/auth/qr/${action}`), '/api/releases/latest', '/api/releases/files/{version}/{asset}'])
const paths = {}
for (const file of await readdir('server/api', { recursive: true })) {
  const match = file.match(/^(.*)\.(get|post|put|patch|delete|head|options)\.ts$/)
  if (!match) continue
  const [, stem, method] = match
  const path = `/api/${stem.replace(/(^|\/)index$/, '').replace(/\[([^\]]+)\]/g, '{$1}')}`.replace(/\/$/, '')
  const [summary, description] = operationDocumentation[`${method.toUpperCase()} ${path}`] || [`${method.toUpperCase()} ${path}`]
  const parameters = [...path.matchAll(/\{([^}]+)\}/g)].map(([, name]) => ({ name, in: 'path', required: true, schema: { type: 'string' } }))
  paths[path] ??= {}
  paths[path][method] = {
    summary, ...(description ? { description } : {}), tags: [path.split('/')[2]],
    ...(parameters.length ? { parameters } : {}),
    ...(!publicPaths.has(path) ? { security: [path === '/api/releases/plan' ? { releaseBuildToken: [] } : { bearerAuth: [] }] } : {}),
    responses: { '200': { description: 'Success' }, 'default': { description: 'API error' } },
  }
}
await writeFile(join(output, 'docs/openapi.json'), JSON.stringify({ openapi: '3.0.3', info: { title: 'Magnat API', version: '1.0.0' }, servers: [{ url: '/' }], paths, components: { securitySchemes: { bearerAuth: { type: 'http', scheme: 'bearer', bearerFormat: 'JWT' }, releaseBuildToken: { type: 'http', scheme: 'bearer' } } } }, null, 2))
await writeFile(join(output, 'docs/index.html'), `<!doctype html><html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1"><title>Magnat API — Swagger UI</title><link rel="stylesheet" href="/docs/assets/swagger-ui.css"><script src="/docs/assets/swagger-ui-bundle.js" defer></script><script src="/docs/init.js" defer></script></head><body><div id="swagger-ui"></div></body></html>`)
// Only the application's generated HTML can supply script hashes. Editor HTML
// uses its separate CSP and is never included in the shell's policy.
const hashes = new Set()
for (const name of ['index.html', '200.html', '404.html']) {
  const html = await readFile(join(output, name), 'utf8')
  for (const match of html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi)) {
    if (!/\bsrc\s*=/i.test(match[1]) && match[2]) hashes.add(`'sha256-${createHash('sha256').update(match[2]).digest('base64')}'`)
  }
}
// Keep build-only metadata outside the publicly served directory.
await writeFile(join(output, '..', 'web-build-id'), buildId)
await writeFile(join(output, '..', 'script-hashes'), [...hashes].join(' '))
console.log(`Static web build: ${Object.values(paths).reduce((total, methods) => total + Object.keys(methods).length, 0)} documented API handlers, ${hashes.size} inline script hashes`)
