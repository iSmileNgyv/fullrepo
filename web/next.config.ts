import type { NextConfig } from 'next'

const backend = new URL(process.env.FULLREPO_SERVER ?? 'http://localhost:8081').origin

/** The same headers the Rust server sends (security.rs), now that Next serves the pages. */
const security = [
  { key: 'X-Content-Type-Options', value: 'nosniff' },
  { key: 'X-Frame-Options', value: 'DENY' },
  {
    key: 'Content-Security-Policy',
    value: "default-src 'self'; script-src 'self' 'unsafe-inline' 'unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: https:; font-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'self'; form-action 'self'",
  },
  { key: 'Referrer-Policy', value: 'strict-origin-when-cross-origin' },
  { key: 'Permissions-Policy', value: 'geolocation=(), microphone=(), camera=(), payment=(), usb=(), magnetometer=(), gyroscope=(), accelerometer=()' },
]

const config: NextConfig = {
  output: 'standalone',
  poweredByHeader: false,
  devIndicators: false,
  async headers() {
    return [
      { source: '/:path*', headers: security },
      // Pages may show private data: never cached. Hashed build assets keep Next's long cache.
      { source: '/((?!_next/static/).*)', headers: [{ key: 'Cache-Control', value: 'no-store, no-cache, must-revalidate, private' }] },
    ]
  },
  // Local convenience. Deployment routes these prefixes directly at the edge.
  async rewrites() {
    if (process.env.FULLREPO_EDGE_PROXY === '1') return []
    return ['/api/:path*', '/auth/:path*', '/mcp', '/.well-known/:path*', '/healthz'].map((source) => ({
      source,
      destination: `${backend}${source}`,
    }))
  },
}

export default config
