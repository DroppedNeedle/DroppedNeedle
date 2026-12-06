import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { playwright } from '@vitest/browser-playwright';
import { sveltekit } from '@sveltejs/kit/vite';
import { defineConfig, type Plugin } from 'vitest/config';

// Browser specs read an empty public env, so a PUBLIC_API_URL set where they run cannot point their API URLs elsewhere
const envPublicStub = fileURLToPath(new URL('./src/lib/test/env-public-stub.ts', import.meta.url));
const runtimeShellPath = fileURLToPath(
	new URL('../server/src/cards/runtime_shell.html', import.meta.url)
);

const SEALED_RUNTIME_CSP =
	"default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; " +
	"img-src blob: data:; font-src blob: data:; connect-src 'none'; media-src 'none'; " +
	"frame-src 'none'; worker-src 'none'; object-src 'none'; base-uri 'none'; " +
	"form-action 'none'; frame-ancestors 'self'; sandbox allow-scripts";

const STALL_RUNTIME_HTML =
	'<!doctype html><html><head><meta charset="utf-8"></head><body><div id="root"></div><script>' +
	'window.addEventListener("message",function(e){if(e.source===window.parent&&e.data&&e.data.type==="dn:connect"&&e.ports&&e.ports[0]){var p=e.ports[0];p.start();p.postMessage({type:"dn:connected"});}});' +
	'window.parent.postMessage({type:"dn:hello"},"*");' +
	'</script></body></html>';

// Serves the real built runtime shell with its exact sealed CSP headers during
// Vitest browser specs so CodeCardFrame tests verify real Chromium sandboxing.
function cardRuntimeTestMiddleware(): Plugin {
	return {
		name: 'dn-card-runtime-test-middleware',
		configureServer(server) {
			if (!process.env.VITEST) return;
			server.middlewares.use((req, res, next) => {
				const rawUrl = req.url ?? '';
				const [urlPath, query = ''] = rawUrl.split('?', 2);
				if (urlPath !== '/api/v3/custom-cards/runtime') return next();
				res.statusCode = 200;
				res.setHeader('Content-Type', 'text/html; charset=utf-8');
				res.setHeader('Content-Security-Policy', SEALED_RUNTIME_CSP);
				res.setHeader('X-Content-Type-Options', 'nosniff');
				res.setHeader('Referrer-Policy', 'no-referrer');
				res.setHeader('X-DNS-Prefetch-Control', 'off');
				res.setHeader('Cache-Control', 'no-store');
				if (query.includes('stall=1')) {
					res.end(STALL_RUNTIME_HTML);
					return;
				}
				res.end(readFileSync(runtimeShellPath, 'utf8'));
			});
		}
	};
}

function manualChunks(id: string): string | undefined {
	const path = id.replace(/\\/g, '/');
	if (path.includes('/node_modules/lucide-svelte/')) return 'icons';
	if (
		path.includes('/node_modules/@tanstack/') &&
		!path.includes('/node_modules/@tanstack/svelte-query-devtools')
	) {
		return 'query';
	}
	if (path.includes('/node_modules/svelte/')) return 'svelte';
	if (
		path.includes('/src/lib/media/') ||
		path.includes('/src/lib/utils/') ||
		path.includes('/src/lib/stores/') ||
		path.includes('/src/lib/queries/')
	) {
		return 'core';
	}
	return undefined;
}

export default defineConfig({
	plugins: [cardRuntimeTestMiddleware(), sveltekit()],
	build: {
		rollupOptions: {
			output: {
				manualChunks
			}
		}
	},
	test: {
		expect: { requireAssertions: true },
		projects: [
			{
				extends: true,
				resolve: {
					alias: { '$env/static/public': envPublicStub }
				},
				test: {
					name: 'client',
					// Browser tests must see real Tailwind/daisyUI styles for
					// layout-dependent assertions (GH-281 sidebar scrolling); other
					// CSS stays stubbed to keep unstyled-DOM specs unchanged
					css: { include: [/src[/\\]app\.css$/] },
					browser: {
						enabled: true,
						headless: true,
						provider: playwright(),
						instances: [{ browser: 'chromium' }],
						// GH runners see the default bind as internet-exposed, which disables
						// CDP/exec + failure screenshots; loopback avoids that, and the
						// browser/vitest pair must match (@vitest/browser pins vitest exactly)
						api: { host: '127.0.0.1' }
					},
					include: ['src/**/*.svelte.{test,spec}.{js,ts}'],
					exclude: ['src/lib/server/**'],
					setupFiles: ['./vitest-setup-client.ts']
				}
			},
			{
				extends: true,
				test: {
					name: 'server',
					environment: 'node',
					include: ['src/**/*.{test,spec}.{js,ts}'],
					exclude: ['src/**/*.svelte.{test,spec}.{js,ts}']
				}
			}
		]
	}
});
