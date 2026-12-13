import type { NextConfig } from 'next'

const backend = new URL(process.env.FULLREPO_SERVER ?? 'http://localhost:8081').origin

const config: NextConfig = {
  output: 'standalone',
  poweredByHeader: false,
  devIndicators: false,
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
