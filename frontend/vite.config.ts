import { fileURLToPath } from 'node:url';
import { playwright } from '@vitest/browser-playwright';
import { sveltekit } from '@sveltejs/kit/vite';
import { defineConfig } from 'vitest/config';

// Browser specs read an empty public env, so a PUBLIC_API_URL set where they run cannot point their API URLs elsewhere
const envPublicStub = fileURLToPath(new URL('./src/lib/test/env-public-stub.ts', import.meta.url));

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
	plugins: [sveltekit()],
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
