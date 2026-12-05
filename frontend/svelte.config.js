import adapter from '@sveltejs/adapter-static';
import { vitePreprocess } from '@sveltejs/vite-plugin-svelte';

// The Docker image builds with DROPPEDNEEDLE_BASE_PATH_PLACEHOLDER=1, baking
// every root-relative URL behind this literal token so the server can stamp
// in any BASE_PATH at startup (server/src/web.rs). Local dev builds keep ''
// and ship no token.
const BASE_PATH_PLACEHOLDER = '/__DROPPEDNEEDLE_BASE__';
/** @type {import('@sveltejs/kit').Config} */
const config = {
	preprocess: vitePreprocess(),

	kit: {
		adapter: adapter({
			pages: 'build',
			assets: 'build',
			fallback: 'index.html',
			// The server compresses responses on the fly (brotli and gzip, in
			// server/src/app.rs) and immutable assets are cached for a year, so
			// build-time .br and .gz copies would only add about 3 MB to the bundle.
			precompress: false
		}),
		paths: {
			base: process.env.DROPPEDNEEDLE_BASE_PATH_PLACEHOLDER === '1' ? BASE_PATH_PLACEHOLDER : ''
		},
		appDir: '_app'
	}
};

export default config;
