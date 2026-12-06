import { describe, expect, it } from 'vitest';
import { lintCardCode } from '../make/paste';
import { parseCodeCardManifest } from '../runtime/manifest';
import { openAsCode } from './openAsCode';
import { TEMPLATES } from './templates';

const artist = { id: 'ar-1', name: 'Radiohead' };

describe('Open as code', () => {
	for (const template of TEMPLATES) {
		it(`writes ${template.label} as a Code card the server takes, with nothing the frame blocks`, () => {
			const start = template.build({ artist });
			const html = openAsCode(start);
			const parsed = parseCodeCardManifest(html);
			expect(parsed.ok, parsed.ok ? '' : parsed.message).toBe(true);
			expect(lintCardCode(html)).toEqual([]);
			if (!parsed.ok) return;
			const reads = [...new Set(start.definition.sources.map((source) => source.read))].sort();
			expect(parsed.manifest.capabilities.reads).toEqual(reads);
			expect(parsed.manifest.name).toBe(start.title);
			expect(parsed.manifest.default_width).toBe(start.width);
			expect(parsed.manifest.default_rows).toBe(start.rows);
		});
	}

	it('turns torn stock into paper, which a Code card can use, and leaves out full width', () => {
		const notice = TEMPLATES.find((template) => template.id === 'notice');
		const parsed = parseCodeCardManifest(openAsCode(notice!.build({ artist: null })));
		expect(parsed.ok && parsed.manifest.stock).toBe('paper');
		expect(parsed.ok && parsed.manifest.capabilities.sizes).not.toContain('full');
	});

	it('declares play and open only when a Buttons block uses them', () => {
		const pick = parseCodeCardManifest(openAsCode(TEMPLATES[0]!.build({ artist })));
		expect(pick.ok && pick.manifest.capabilities.does).toEqual(['play', 'open']);
		const lossless = TEMPLATES.find((template) => template.id === 'lossless');
		const ticket = parseCodeCardManifest(openAsCode(lossless!.build({ artist })));
		expect(ticket.ok && ticket.manifest.capabilities.does).toEqual([]);
	});

	it('keeps a hand-edited cover size or Show at list out of the markup', () => {
		const start = TEMPLATES.find((template) => template.id === 'blank')!.build({ artist });
		start.definition.bands[0]!.columns[0]!.blocks.push({
			id: 'k1',
			kind: 'cover',
			options: { size: 'lg" onerror="alert(1)' },
			show_at: ['half', 'x" onload="alert(1)' as 'half']
		});
		const html = openAsCode(start);
		expect(html).toContain('<img class="dn-cover blk cover md" data-block="k1" data-at="half"');
		expect(html).not.toContain('onerror');
		expect(html).not.toContain('onload');
	});

	it('prints fixed words as text, never as markup', () => {
		const start = TEMPLATES.find((template) => template.id === 'blank')!.build({ artist });
		start.definition.bands[0]!.columns[0]!.blocks.push({
			id: 'k1',
			kind: 'headline',
			text: '</script><img src=x onerror=alert(1)>'
		});
		const html = openAsCode(start);
		expect(html).toContain('&lt;/script&gt;&lt;img src=x onerror=alert(1)&gt;');
		expect(html.match(/<\/script>/g)).toHaveLength(2);
		expect(parseCodeCardManifest(html).ok).toBe(true);
	});

	it('merges custom block capabilities and emits valid Code card HTML', () => {
		const start = TEMPLATES.find((template) => template.id === 'pick')!.build({ artist });
		start.definition.bands[0]!.columns[0]!.blocks.push({
			id: 'c1',
			kind: 'custom',
			text: 'Stats widget',
			code: {
				html: `<style>.mini { color: var(--dn-title); }</style><div class="mini" id="mini">Hi</div><script type="module">document.getElementById('mini').textContent = 'Live';</script>`,
				height: 140,
				reads: ['library.stats'],
				does: ['favorite'],
				storage: true,
				plugins: [{ plugin: 'demo', method: 'GET', path: 'ping' }],
				feeds: ['radio-news']
			}
		});
		const html = openAsCode(start);
		const parsed = parseCodeCardManifest(html);
		expect(parsed.ok, parsed.ok ? '' : parsed.message).toBe(true);
		expect(lintCardCode(html)).toEqual([]);
		if (!parsed.ok) return;
		expect(parsed.manifest.capabilities.reads).toEqual(['library.albums', 'library.stats']);
		expect(parsed.manifest.capabilities.does).toEqual(['play', 'open', 'favorite']);
		expect(parsed.manifest.capabilities.storage).toBe(true);
		expect(parsed.manifest.capabilities.plugins).toEqual([
			{ plugin: 'demo', method: 'GET', path: 'ping' }
		]);
		expect(parsed.manifest.capabilities.feeds).toEqual(['radio-news']);
		expect(html).toContain('<div class="blk custom" data-block="c1" style="height: 140px">');
		expect(html).toContain('.mini { color: var(--dn-title); }');
		expect(html).toContain("document.getElementById('mini').textContent = 'Live';");
	});

	it('preserves $-patterns in custom CSS and non-JS JSON script tags in custom markup', () => {
		const start = TEMPLATES.find((template) => template.id === 'blank')!.build({ artist });
		start.definition.bands[0]!.columns[0]!.blocks.push({
			id: 'c1',
			kind: 'custom',
			text: 'Data block',
			code: {
				html: `<style>.tag::after { content: "$& $\` $'"; }</style><script type="application/json" id="seed">{"count":42}</script><div id="v"></div><script type="module">const d = JSON.parse(document.getElementById('seed').textContent); document.getElementById('v').textContent = String(d.count);</script>`,
				height: 112
			}
		});
		const html = openAsCode(start);
		const parsed = parseCodeCardManifest(html);
		expect(parsed.ok, parsed.ok ? '' : parsed.message).toBe(true);
		expect(lintCardCode(html)).toEqual([]);
		expect(html).toContain('.tag::after { content: "$& $` $\'"; }');
		expect(html).toContain('<script type="application/json" id="seed">{"count":42}</script>');
		expect(html).not.toContain('await (async () => {\n{"count":42}');
	});

	it('preserves hide_when_empty on blocks without breaking manifest or lint checks', () => {
		const start = TEMPLATES.find((template) => template.id === 'blank')!.build({ artist });
		start.definition.sources.push({ id: 'a', read: 'following.concerts', params: { limit: 1 } });
		start.definition.bands[0]!.columns[0]!.blocks.push({
			id: 'g1',
			kind: 'gig',
			source: 'a',
			options: { hide_when_empty: true }
		});
		const html = openAsCode(start);
		const parsed = parseCodeCardManifest(html);
		expect(parsed.ok, parsed.ok ? '' : parsed.message).toBe(true);
		expect(lintCardCode(html)).toEqual([]);
		expect(html).toContain('"hideEmpty": true');
	});
});
