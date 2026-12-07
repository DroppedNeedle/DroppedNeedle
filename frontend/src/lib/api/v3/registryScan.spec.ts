import { describe, expect, it } from 'vitest';
import { countV3Calls, extractV3Operations, extractV3Templates } from './registryScan';

describe('registry scan', () => {
	it('extracts single- and double-quoted templates', () => {
		const source = `a: () => v3('/api/v3/a'),\nb: () => v3("/api/v3/b/{id}", { path: { id } });`;

		expect(extractV3Templates(source)).toEqual(['/api/v3/a', '/api/v3/b/{id}']);
	});

	it('ignores the builder definition and typed client calls', () => {
		const source = `export function v3<const T>(t: T) {}\nawait api.v3.GET(ep);\nconst x = v3BaseUrl();`;

		expect(countV3Calls(source)).toBe(0);
		expect(extractV3Templates(source)).toEqual([]);
	});

	it('counts dynamic templates as calls but extracts nothing', () => {
		const source = `other: (t) => v3(t)`;

		expect(countV3Calls(source)).toBe(1);
		expect(extractV3Templates(source)).toEqual([]);
	});

	it('resolves HTTP methods across direct calls, helpers, channels, and browser sinks', () => {
		const ops = extractV3Operations([
			{
				path: 'lib/api/helpers.ts',
				source: `
					export function coverUrl(id: string) {
						return v3('/api/v3/covers/{id}', { path: { id } });
					}
					export async function downloadArchive(url: string) {
						return api.raw(url);
					}
					export function probePanel(name: string) {
						const address = v3('/api/v3/plugins/{name}/ui/panel', { path: { name } });
						api.head(address);
						return address;
					}
				`
			},
			{
				path: 'lib/features/demo.svelte',
				source: `
					<script lang="ts">
						import { coverUrl, downloadArchive, probePanel } from '$lib/api/helpers';
						const itemUrl = (id: string) => v3('/api/v3/items/{id}', { path: { id } });
						api.v3.GET(itemUrl('1'));
						api.v3.DELETE(itemUrl('1'));
						api.v3.POST(withRawQuery(v3('/api/v3/plugins/ext/{name}/{subpath}'), { q: 1 }));
						api.upload(v3('/api/v3/uploads'), form);
						sendJsonBeacon(v3('/api/v3/playback/stop'), {});
						function stream(url = v3('/api/v3/events/stream')) { openEventStream(url); }
						downloadArchive(v3('/api/v3/download/album/{id}'));
						audioEl.src = getApiUrl(v3('/api/v3/audio/{id}'));
						let src = $state('');
						async function init() { src = getApiUrl(await probePanel('demo')); }
						const displayOnly = getApiUrl(v3('/api/v3/auth/oidc/callback'));
					</script>
					<img src={coverUrl('1')} alt="" />
					<iframe {src}></iframe>
				`
			}
		]);

		expect([...ops].sort()).toEqual([
			'DELETE /api/v3/items/{id}',
			'GET /api/v3/audio/{id}',
			'GET /api/v3/covers/{id}',
			'GET /api/v3/download/album/{id}',
			'GET /api/v3/events/stream',
			'GET /api/v3/items/{id}',
			'GET /api/v3/plugins/{name}/ui/panel',
			'HEAD /api/v3/plugins/{name}/ui/panel',
			'POST /api/v3/playback/stop',
			'POST /api/v3/plugins/ext/{name}/{subpath}',
			'POST /api/v3/uploads'
		]);
	});

	it('keeps identically named local variables isolated across functions', () => {
		const ops = extractV3Operations([
			{
				path: 'lib/features/scoped.ts',
				source: `
					export function readOne() {
						const url = v3('/api/v3/only-get');
						return api.v3.GET(url);
					}
					export function writeOne() {
						const url = v3('/api/v3/only-post');
						return api.v3.POST(url);
					}
				`
			}
		]);

		expect([...ops].sort()).toEqual(['GET /api/v3/only-get', 'POST /api/v3/only-post']);
	});
});
