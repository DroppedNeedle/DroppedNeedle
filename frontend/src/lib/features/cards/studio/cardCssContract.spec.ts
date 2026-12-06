import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { SYNCED_CSS_TOKENS } from '../runtime/theme';

// The card CSS a Code card may rely on is a public contract: the classes
// and variables docs/custom-cards.md names are the ones the frame's
// stylesheet defines, in the source and in the committed runtime shell
// the server sends, and the stylesheet holds no colour of its own.
const read = (path: string) => readFileSync(fileURLToPath(new URL(path, import.meta.url)), 'utf8');
const css = read('../frame/dn-card.css');
const shell = read('../../../../../../server/src/cards/runtime_shell.html');
const docs = read('../../../../../../docs/custom-cards.md');

const section = (() => {
	const start = docs.indexOf('### Card CSS');
	const end = docs.indexOf('\n### ', start + 1);
	return docs.slice(start, end);
})();
const documented = [...new Set([...section.matchAll(/`(\.dn-[a-z0-9-]+)`/g)].map((m) => m[1]!))];
const defined = [...new Set([...css.matchAll(/(\.dn-[a-z0-9-]+)(?![\w-])/g)].map((m) => m[1]!))];
const selector = (name: string) =>
	new RegExp(`${name.replace(/[.*+?^${}()|[\]\\-]/g, '\\$&')}(?![\\w-])`);

describe('the card CSS contract', () => {
	it('documents exactly the classes the frame stylesheet defines', () => {
		expect(documented.length).toBeGreaterThan(0);
		expect([...documented].sort()).toEqual([...defined].sort());
	});

	it('ships every documented class in the runtime shell the server sends', () => {
		for (const name of documented) expect(shell, name).toMatch(selector(name));
	});

	it('names only variables the frame syncs from the page', () => {
		const variables = [...section.matchAll(/`(--[a-z0-9-]+)`/g)].map((m) => m[1]!);
		expect(variables.length).toBeGreaterThan(0);
		for (const name of variables) expect(SYNCED_CSS_TOKENS, name).toContain(name);
	});

	it('keeps paper stock and reduced motion as documented', () => {
		expect(section).toContain('data-surface="paper"');
		expect(css).toContain("html[data-surface='paper']");
		expect(section).toContain('data-reduced-motion="true"');
		expect(css).toContain("html[data-reduced-motion='true']");
	});

	it('holds no colour of its own: every colour is a theme variable', () => {
		const rules = css.replace(/\/\*[\s\S]*?\*\//g, '');
		expect(rules).not.toMatch(/#[0-9a-f]{3,8}(?![\w-])/i);
		expect(rules).not.toMatch(/\b(?:rgba?|hsla?|oklch|lab|lch)\(/i);
	});
});
