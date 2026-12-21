import { defineEventHandler, getRequestIP, getRequestURL, proxyRequest, setHeader } from 'h3'

export const rustBackendHandler = defineEventHandler(event => {
  const request = getRequestURL(event)
  const config = useRuntimeConfig(event)
  const backend = config.rustBackendUrl
  // Use only the configured internal origin. Preserve the encoded path and query.
  const target = new URL(backend)
  target.pathname = request.pathname
  target.search = request.search
  return proxyRequest(event, target.href, {
    headers: {
      'x-magnat-peer-ip': getRequestIP(event) || 'unknown',
      'x-magnat-web-build-id': request.pathname === '/api/app-version' ? config.public.webBuildId : '',
      'x-magnat-configured-origin': request.pathname === '/api/auth/qr/create' ? process.env.MAGNAT_SERVER_URL || '' : '',
    },
    fetchOptions: { redirect: 'manual' },
    onResponse(event, response) {
      if (response.status === 200 && request.pathname.startsWith('/api/releases/files/')) {
        const length = response.headers.get('content-length')
        if (length !== null) setHeader(event, 'Content-Length', Number(length))
      }
    },
  })
})
