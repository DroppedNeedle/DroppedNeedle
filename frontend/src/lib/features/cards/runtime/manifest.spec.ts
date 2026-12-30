import { describe, expect, it } from 'vitest';
import {
	ACTION_REGISTRY,
	READ_FEED_LIST,
	READ_FEED_REGISTRY,
	isCanonicalReadId,
	parseCodeCardManifest,
	resolveCardSettings
} from './manifest';

function wrapHtml(manifest: unknown, body = '<div>Hello</div>'): string {
	return `<script type="application/json" id="dn-card">${JSON.stringify(manifest)}</script>\n${body}`;
}

describe('READ_FEED_REGISTRY', () => {
	it('registers all 30 canonical snake_case read feeds matching server validate/mod.rs', () => {
		expect(READ_FEED_LIST).toHaveLength(30);
		expect(Object.keys(READ_FEED_REGISTRY)).toHaveLength(30);
		expect(isCanonicalReadId('library.stats')).toBe(true);
		expect(isCanonicalReadId('listening.top_albums')).toBe(true);
		expect(isCanonicalReadId('smart_playlists.tracks')).toBe(true);
		expect(isCanonicalReadId('sound.clock')).toBe(true);
		expect(isCanonicalReadId('sound.tags')).toBe(true);
		expect(isCanonicalReadId('admin.downloads')).toBe(true);
		expect(isCanonicalReadId('admin.health')).toBe(true);
		expect(isCanonicalReadId('admin.audio_health')).toBe(true);
		expect(isCanonicalReadId('library.unknown')).toBe(false);
		expect(READ_FEED_REGISTRY['smart_playlists.list'].personalOnly).toBe(true);
		expect(READ_FEED_REGISTRY['sound.clock'].personalOnly).toBe(true);
		expect(READ_FEED_REGISTRY['sound.tags'].personalOnly).toBe(false);
		expect(READ_FEED_REGISTRY['admin.downloads'].adminOnly).toBe(true);
		expect(READ_FEED_REGISTRY['admin.audio_health'].adminOnly).toBe(true);
		expect(Object.keys(ACTION_REGISTRY)).toEqual([
			'play',
			'queue',
			'control',
			'open',
			'favorite',
			'rate'
		]);
	});
});

describe('parseCodeCardManifest', () => {
	it('parses a valid code card manifest and fills defaults', () => {
		const res = parseCodeCardManifest(
			wrapHtml({
				api: 1,
				name: 'Listening Pulse',
				description: 'Tracks your weekly plays.',
				reads: ['library.stats', 'listening.recent'],
				does: ['play', 'open'],
				storage: true
			})
		);
		expect(res.ok).toBe(true);
		if (!res.ok) return;
		expect(res.manifest.name).toBe('Listening Pulse');
		expect(res.manifest.stock).toBe('plain');
		expect(res.manifest.default_width).toBe('half');
		expect(res.manifest.default_rows).toBe(1);
		expect(res.manifest.capabilities.sizes).toEqual(['half', 'three_quarter', 'full']);
		expect(res.manifest.capabilities.rows).toEqual([1]);
		expect(res.manifest.capabilities.reads).toEqual(['library.stats', 'listening.recent']);
		expect(res.manifest.capabilities.does).toEqual(['play', 'open']);
		expect(res.manifest.capabilities.storage).toBe(true);
		expect(res.manifest.capabilities.uses_personal_sources).toBe(false);
	});

	it('marks smart_playlists reads as uses_personal_sources and omits full on paper stock', () => {
		const res = parseCodeCardManifest(
			wrapHtml({
				api: 1,
				name: 'Smart Rotation',
				stock: 'paper',
				reads: ['smart_playlists.list']
			})
		);
		expect(res.ok).toBe(true);
		if (!res.ok) return;
		expect(res.manifest.capabilities.sizes).toEqual(['half', 'three_quarter']);
		expect(res.manifest.capabilities.uses_personal_sources).toBe(true);
	});

	it('ignores commented-out manifest scripts and finds the live one', () => {
		const html = `<!-- <script type="application/json" id="dn-card">{"api":99}</script> -->
			<script id="dn-card" type="application/json">{"api":1,"name":"Clean"}</script>`;
		const res = parseCodeCardManifest(html);
		expect(res.ok).toBe(true);
		if (res.ok) expect(res.manifest.name).toBe('Clean');
	});

	it('rejects unknown fields, wrong api version, torn stock, full on paper, and unknown reads', () => {
		expect(parseCodeCardManifest('<div>No manifest</div>').ok).toBe(false);
		expect(parseCodeCardManifest(wrapHtml({ api: 2, name: 'Bad' })).ok).toBe(false);
		expect(parseCodeCardManifest(wrapHtml({ api: 1, name: 'Bad', extra: true })).ok).toBe(false);
		expect(parseCodeCardManifest(wrapHtml({ api: 1, name: 'Bad', stock: 'torn' })).ok).toBe(false);
		expect(
			parseCodeCardManifest(wrapHtml({ api: 1, name: 'Bad', stock: 'paper', sizes: ['full'] })).ok
		).toBe(false);
		expect(
			parseCodeCardManifest(wrapHtml({ api: 1, name: 'Bad', reads: ['secret.leak'] })).ok
		).toBe(false);
	});

	it('rejects duplicate manifests, duplicate reads, invalid plugin paths, and invalid feed slugs', () => {
		const dupHtml = `${wrapHtml({ api: 1, name: 'A' })}\n${wrapHtml({ api: 1, name: 'B' })}`;
		expect(parseCodeCardManifest(dupHtml).ok).toBe(false);
		expect(
			parseCodeCardManifest(
				wrapHtml({ api: 1, name: 'A', reads: ['library.stats', 'library.stats'] })
			).ok
		).toBe(false);
		expect(
			parseCodeCardManifest(
				wrapHtml({
					api: 1,
					name: 'A',
					plugins: [{ plugin: 'radio', method: 'GET', path: '../escape' }]
				})
			).ok
		).toBe(false);
		expect(parseCodeCardManifest(wrapHtml({ api: 1, name: 'A', feeds: ['Bad_Slug'] })).ok).toBe(
			false
		);
	});

	it('validates settings and resolves defaults + overrides cleanly', () => {
		const res = parseCodeCardManifest(
			wrapHtml({
				api: 1,
				name: 'Configured',
				settings: [
					{ id: 'count', label: 'Items', type: 'number', min: 1, max: 12, default: 6 },
					{ id: 'mode', label: 'Mode', type: 'choice', options: ['grid', 'list'], default: 'grid' },
					{ id: 'compact', label: 'Compact', type: 'switch', default: true }
				]
			})
		);
		expect(res.ok).toBe(true);
		if (!res.ok) return;
		expect(
			resolveCardSettings(res.manifest.capabilities.settings, {
				count: 99,
				mode: 'list'
			})
		).toEqual({
			count: 12,
			mode: 'list',
			compact: true
		});
	});
});
