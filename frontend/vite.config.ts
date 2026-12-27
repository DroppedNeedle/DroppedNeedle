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

// Serves what Vitest browser specs load from the server itself: the real built
// runtime shell with its exact sealed CSP headers, so CodeCardFrame tests verify
// real Chromium sandboxing, and cover images, which an <img> requests directly.
function testServerMiddleware(): Plugin {
	return {
		name: 'dn-test-server-middleware',
		configureServer(server) {
			if (!process.env.VITEST) return;
			server.middlewares.use((req, res, next) => {
				const rawUrl = req.url ?? '';
				const [urlPath, query = ''] = rawUrl.split('?', 2);
				// An HTML answer would make every real cover <img> fail at a load-dependent moment.
				if (urlPath.startsWith('/api/v3/covers/')) {
					res.statusCode = 200;
					res.setHeader('Content-Type', 'image/gif');
					res.end(
						Buffer.from('R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7', 'base64')
					);
					return;
				}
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

type ModuleInfoLike = {
	importers?: readonly string[];
	dynamicImporters?: readonly string[];
	importedIds?: readonly string[];
	exportedBindings?: Record<string, string[]> | null;
	ast?: { body?: readonly unknown[] } | null;
};

type GetModuleInfo = (id: string) => ModuleInfoLike | null;

// Minimal modules needed by root +layout and shell-free routes (/login, /setup).
// Kept strictly independent of shell-core so boot pages never pull the app shell.
const BOOT_CORE_PATHS = new Set([
	'/src/lib/features/auth/queries/types.ts',
	'/src/lib/media/icons/JellyfinIcon.svelte',
	'/src/lib/media/icons/PlexIcon.svelte',
	'/src/lib/queries/IndexedDbPersister.svelte.ts',
	'/src/lib/queries/QueryClient.ts',
	'/src/lib/queries/QueryProvider.svelte',
	'/src/lib/queries/events/MuxEventStream.ts',
	'/src/lib/queries/keys.ts',
	'/src/lib/queries/musicbrainz/sourceScope.svelte.ts',
	'/src/lib/queries/persistedCache.ts',
	'/src/lib/queries/staleTime.ts',
	'/src/lib/stores/authStore.svelte.ts',
	'/src/lib/stores/serviceStatus.ts',
	'/src/lib/stores/theme.svelte.ts',
	'/src/lib/ui/outsideLink.ts',
	'/src/lib/utils/basePath.ts',
	'/src/lib/utils/fullPageLoad.ts',
	'/src/lib/utils/pageErrors.ts',
	'/src/lib/utils/serviceError.ts',
	'/src/lib/utils/signInReturn.ts',
	'/src/lib/utils/userSessionCleanup.ts'
]);

// Authenticated shell / Home shared modules (events, effects, stores, shared
// media, core utils). Route-only media and utility files are intentionally
// omitted so Rollup chunks them naturally with their routes.
const SHELL_CORE_PATHS = new Set([
	'/src/lib/features/downloads/state/batchDownloadStatus.svelte.ts',
	'/src/lib/features/downloads/state/discographyDownload.svelte.ts',
	'/src/lib/features/jam/queries/jam.svelte.ts',
	'/src/lib/features/jam/state/copy.ts',
	'/src/lib/features/jam/state/jamDrawer.svelte.ts',
	'/src/lib/features/jam/state/loadHost.ts',
	'/src/lib/features/player/state/queueMenuExtra.svelte.ts',
	'/src/lib/features/playlists/state/playlistModal.svelte.ts',
	'/src/lib/media/AlbumImage.svelte',
	'/src/lib/media/ArtistImage.svelte',
	'/src/lib/media/BaseImage.svelte',
	'/src/lib/media/MediaTile.svelte',
	'/src/lib/media/coverRefresh.svelte.ts',
	'/src/lib/media/coverWarmCoordinator.ts',
	'/src/lib/media/icons/GitHubIcon.svelte',
	'/src/lib/media/icons/LocalFilesIcon.svelte',
	'/src/lib/media/icons/NavidromeIcon.svelte',
	'/src/lib/media/icons/YouTubeIcon.svelte',
	'/src/lib/media/imageSuffix.ts',
	'/src/lib/media/lazyImage.ts',
	'/src/lib/queries/effects.ts',
	'/src/lib/queries/events/dispatcher.ts',
	'/src/lib/queries/featureKeys.ts',
	'/src/lib/queries/readNow.ts',
	'/src/lib/queries/remotes/params.ts',
	'/src/lib/shell/version.svelte.ts',
	'/src/lib/stores/customCss.svelte.ts',
	'/src/lib/stores/customCssRules.json',
	'/src/lib/stores/library.ts',
	'/src/lib/stores/sidebar.svelte.ts',
	'/src/lib/stores/syncStatus.svelte.ts',
	'/src/lib/stores/toast.ts',
	'/src/lib/stores/version.svelte.ts',
	'/src/lib/utils/blobDownload.ts',
	'/src/lib/utils/entityRoutes.ts',
	'/src/lib/utils/errorHandling.ts',
	'/src/lib/utils/formatting.ts',
	'/src/lib/utils/keyboard.ts',
	'/src/lib/utils/logout.ts',
	'/src/lib/utils/serverClock.ts'
]);

const LUCIDE_ICON_FILE_RE =
	/\/node_modules\/lucide-svelte\/dist\/icons\/(?!index\.js$)([a-z0-9-]+)\.(?:svelte|js)$/;
const LUCIDE_SPEC_SLUG_RE = /(?:^|\/)([a-z0-9-]+)\.(?:svelte|js)$/;
const sharedIconCache = new WeakMap<GetModuleInfo, Set<string>>();

function normalizePath(id: string): string {
	return id.replace(/\\/g, '/').split('?', 1)[0];
}

function isSharedIconHost(normalized: string): boolean {
	const srcIndex = normalized.indexOf('/src/lib/');
	if (srcIndex >= 0) {
		const rel = normalized.slice(srcIndex);
		if (BOOT_CORE_PATHS.has(rel) || SHELL_CORE_PATHS.has(rel)) return true;
	}
	return (
		normalized.includes('/src/lib/shell/') ||
		(normalized.includes('/src/lib/ui/') && !normalized.includes('/src/lib/ui/board/')) ||
		normalized.endsWith('/src/routes/+layout.svelte') ||
		normalized.endsWith('/src/routes/+page.svelte')
	);
}

/**
 * Computes which Lucide icon slugs belong in the shared `icons` chunk for this
 * Rollup build: icons used by the shell, `lib/ui`, root layout, or 2+ routes.
 * Single-route icons return `undefined` in `manualChunks` so they stay in their
 * route's chunk instead of loading on Home.
 */
function getSharedLucideSlugs(iconId: string, getModuleInfo: GetModuleInfo): Set<string> {
	const cached = sharedIconCache.get(getModuleInfo);
	if (cached) return cached;

	const shared = new Set<string>();
	sharedIconCache.set(getModuleInfo, shared);

	// Find the lucide-svelte barrel by walking up importers inside lucide-svelte.
	let barrelId: string | null = null;
	const seenUp = new Set<string>();
	const queue = [iconId];
	while (queue.length > 0) {
		const cur = queue.shift()!;
		if (seenUp.has(cur)) continue;
		seenUp.add(cur);
		const norm = normalizePath(cur);
		if (norm.endsWith('/node_modules/lucide-svelte/dist/lucide-svelte.js')) {
			barrelId = cur;
			break;
		}
		if (!norm.includes('/node_modules/lucide-svelte/')) continue;
		for (const imp of getModuleInfo(cur)?.importers ?? []) {
			if (!seenUp.has(imp)) queue.push(imp);
		}
	}
	if (!barrelId) return shared;

	// Map every exported icon/alias symbol name to its canonical icon slug.
	const exportToSlug = new Map<string, string>();
	const seenDown = new Set<string>();
	const downQueue = [barrelId];
	while (downQueue.length > 0) {
		const cur = downQueue.shift()!;
		if (seenDown.has(cur)) continue;
		seenDown.add(cur);
		const norm = normalizePath(cur);
		if (!norm.includes('/node_modules/lucide-svelte/dist/')) continue;
		if (LUCIDE_ICON_FILE_RE.test(norm)) continue;
		const info = getModuleInfo(cur);
		if (!info) continue;
		const bindings = info.exportedBindings;
		if (bindings) {
			for (const [spec, names] of Object.entries(bindings)) {
				const match = LUCIDE_SPEC_SLUG_RE.exec(spec);
				if (!match || match[1] === 'index') continue;
				const slug = match[1];
				for (const name of names) {
					if (name !== '*') exportToSlug.set(name, slug);
				}
			}
		}
		for (const dep of info.importedIds ?? []) {
			if (!seenDown.has(dep)) downQueue.push(dep);
		}
	}

	// Collect direct app importers per icon slug from each importer's parsed AST.
	const slugConsumers = new Map<string, Set<string>>();
	const addConsumer = (slug: string, appId: string) => {
		let set = slugConsumers.get(slug);
		if (!set) {
			set = new Set();
			slugConsumers.set(slug, set);
		}
		set.add(appId);
	};

	for (const importerId of getModuleInfo(barrelId)?.importers ?? []) {
		const norm = normalizePath(importerId);
		if (norm.includes('/node_modules/lucide-svelte/')) continue;
		const body = getModuleInfo(importerId)?.ast?.body;
		if (!Array.isArray(body)) continue;
		for (const node of body) {
			if (
				!node ||
				typeof node !== 'object' ||
				(node as { type?: string }).type !== 'ImportDeclaration'
			) {
				continue;
			}
			const decl = node as {
				source?: { value?: unknown };
				specifiers?: readonly {
					type?: string;
					imported?: { name?: string; value?: string };
				}[];
			};
			if (decl.source?.value !== 'lucide-svelte') continue;
			for (const spec of decl.specifiers ?? []) {
				if (spec.type !== 'ImportSpecifier') continue;
				const name = spec.imported?.name ?? spec.imported?.value;
				if (!name) continue;
				const slug = exportToSlug.get(name);
				if (slug) addConsumer(slug, importerId);
			}
		}
	}

	// Check whether an app module is statically reachable from the shell,
	// shared lib/ui kit, root layout, or Home.
	const sharedHostCache = new Map<string, boolean>();
	function reachesSharedHost(modId: string): boolean {
		const hit = sharedHostCache.get(modId);
		if (hit !== undefined) return hit;

		let found = false;
		const visited = new Set<string>();
		const stack = [modId];
		while (stack.length > 0) {
			const cur = stack.pop()!;
			if (visited.has(cur)) continue;
			visited.add(cur);
			const norm = normalizePath(cur);
			if (isSharedIconHost(norm)) {
				found = true;
				break;
			}
			for (const parent of getModuleInfo(cur)?.importers ?? []) {
				if (!visited.has(parent)) stack.push(parent);
			}
		}
		sharedHostCache.set(modId, found);
		return found;
	}

	for (const [slug, consumers] of slugConsumers) {
		for (const consumer of consumers) {
			if (reachesSharedHost(consumer)) {
				shared.add(slug);
				break;
			}
		}
	}

	return shared;
}

function manualChunks(id: string, meta: { getModuleInfo: GetModuleInfo }): string | undefined {
	const path = normalizePath(id);
	if (path.includes('/node_modules/lucide-svelte/')) {
		// Barrel and alias re-export files are side-effect free and tree-shaken away.
		if (
			path.endsWith('/lucide-svelte/dist/lucide-svelte.js') ||
			path.endsWith('/lucide-svelte/dist/icons/index.js') ||
			path.includes('/lucide-svelte/dist/aliases/')
		) {
			return undefined;
		}
		const iconMatch = LUCIDE_ICON_FILE_RE.exec(path);
		if (iconMatch) {
			const slug = iconMatch[1];
			// Direct imports of `lucide-svelte/icons/<name>` bypass the barrel: check importers directly.
			const info = meta.getModuleInfo(id);
			const directAppImporters = (info?.importers ?? []).filter(
				(imp) => !normalizePath(imp).includes('/node_modules/lucide-svelte/')
			);
			if (
				directAppImporters.length > 0 &&
				directAppImporters.some((imp) => isSharedIconHost(normalizePath(imp)))
			) {
				return 'icons';
			}
			return getSharedLucideSlugs(id, meta.getModuleInfo).has(slug) ? 'icons' : undefined;
		}
		// Shared Lucide runtime (`Icon.svelte`, `defaultAttributes.js`, `utils/`).
		return 'icons';
	}
	if (
		path.includes('/node_modules/@tanstack/') &&
		!path.includes('/node_modules/@tanstack/svelte-query-devtools')
	) {
		return 'query';
	}
	if (path.includes('/node_modules/svelte/')) return 'svelte';

	const srcIndex = path.indexOf('/src/lib/');
	if (srcIndex >= 0) {
		const rel = path.slice(srcIndex);
		if (BOOT_CORE_PATHS.has(rel)) return 'boot-core';
		if (SHELL_CORE_PATHS.has(rel)) return 'shell-core';
	}
	return undefined;
}

export default defineConfig({
	plugins: [testServerMiddleware(), sveltekit()],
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
