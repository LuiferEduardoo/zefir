import adapter from '@sveltejs/adapter-static';
import { sveltekit } from '@sveltejs/kit/vite';
import { defineConfig } from 'vitest/config';

const target = process.env.ZEFIR_API ?? 'http://127.0.0.1:8443';

/** Dev/preview proxy for `/api` and `/healthz`. */
function proxy() {
	return {
		target,
		// The server compares `Origin` with `Host` for its CSRF check: keep the
		// browser's `Host` header so both match.
		changeOrigin: false,
		configure(server: { on(event: string, cb: (res: { headers: Record<string, unknown> }) => void): void }) {
			server.on('proxyRes', (res) => {
				// Server-Sent Events must stream through as they arrive.
				if (String(res.headers['content-type'] ?? '').startsWith('text/event-stream')) {
					res.headers['cache-control'] = 'no-cache, no-transform';
					res.headers['x-accel-buffering'] = 'no';
				}
			});
		}
	};
}

export default defineConfig({
	plugins: [sveltekit({ adapter: adapter({ fallback: 'index.html' }) })],
	server: { proxy: { '/api': proxy(), '/healthz': proxy() } },
	preview: { proxy: { '/api': proxy(), '/healthz': proxy() } },
	test: { include: ['src/**/*.test.ts'], environment: 'node' }
});
