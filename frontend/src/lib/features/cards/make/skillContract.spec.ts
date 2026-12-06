import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';
import { ACTION_REGISTRY, READ_FEED_REGISTRY } from '../runtime/manifest';
import { buildAgentSkill, buildBlockAgentSkill } from './agentSkill';

// The agent skill, the frame's `window.dn` and docs/custom-cards.md describe
// one surface. Each read, action and dn call is named in all three, and the
// skill and the docs agree on what each read takes, so none can drift.
const read = (path: string) => readFileSync(fileURLToPath(new URL(path, import.meta.url)), 'utf8');
const sdk = read('../frame/sdk.ts');
const docs = read('../../../../../../docs/custom-cards.md');
const skill = buildAgentSkill({ pluginRoutes: [], namedFeeds: [] });
const blockSkill = buildBlockAgentSkill({ pluginRoutes: [], namedFeeds: [] });

const READS = Object.keys(READ_FEED_REGISTRY).sort();
const ACTIONS = Object.keys(ACTION_REGISTRY);

/** The members one frozen object in the frame's SDK has, getters included. */
function membersOf(name: string): string[] {
	const start = sdk.indexOf(`const ${name} = Object.freeze({`);
	expect(start, name).toBeGreaterThan(-1);
	const body = sdk.slice(start, sdk.indexOf('\n});', start));
	return [...body.matchAll(/^\t(?:get\s+)?([a-z][A-Za-z]*)\s*(?:<[^>]*>)?\s*[(:]/gm)].map(
		(m) => m[1]!
	);
}

/** Every call on `window.dn`: `read`, `player.play`, `storage.get` and so on. */
const SURFACE = (() => {
	const nested: Record<string, string> = {
		player: 'dnPlayer',
		plugin: 'dnPlugin',
		storage: 'dnStorage'
	};
	return membersOf('dnApi')
		.filter((member) => member !== 'api')
		.flatMap((member) =>
			nested[member] ? membersOf(nested[member]).map((inner) => `${member}.${inner}`) : [member]
		);
})();

/** Whether a text names a dn call: `dn.player.play`, or `.play(` beside its `dn.player`. */
function names(text: string, call: string): boolean {
	const [parent, member] = call.split('.');
	if (!member) return text.includes(`dn.${parent}`);
	return (
		text.includes(`dn.${call}`) || (text.includes(`dn.${parent}.`) && text.includes(`.${member}(`))
	);
}

/** One section of the docs, from its heading to the next of the same depth. */
function docsSection(heading: string): string {
	const start = docs.indexOf(heading);
	expect(start, heading).toBeGreaterThan(-1);
	const end = docs.indexOf('\n### ', start + heading.length);
	return docs.slice(start, end < 0 ? undefined : end);
}

/** What the docs' Reads table says each read takes. */
const DOCS_READS = (() => {
	const rows = new Map<string, string[]>();
	for (const line of docsSection('### Reads').split('\n')) {
		const cells = line.split(' | ');
		const id = /^\| `([a-z_]+\.[a-z_]+)`/.exec(line)?.[1];
		if (!id) continue;
		const takes = (cells[2] ?? '').replace(/\([^)]*\)/g, '');
		rows.set(id, [...takes.matchAll(/`([a-z_]+)`/g)].map((m) => m[1]!).sort());
	}
	return rows;
})();

/** What the skill says each read takes. */
function skillParams(id: string): string[] {
	const lines = skill.split('\n');
	const at = lines.findIndex((line) => line.startsWith(`- ${id}:`));
	expect(at, id).toBeGreaterThan(-1);
	const next = lines[at + 1] ?? '';
	if (!next.startsWith('  params:') || next.includes('also dn.')) return [];
	return next
		.replace('  params:', '')
		.replace(/\([^)]*\)/g, '')
		.split(',')
		.map((param) => param.trim())
		.filter(Boolean)
		.sort();
}

describe('the agent skill, the frame and the docs', () => {
	it('find the dn surface in the frame', () => {
		expect(SURFACE).toEqual(
			expect.arrayContaining(['read', 'feed', 'player.play', 'storage.get', 'cover', 'on', 'log'])
		);
	});

	it('name every read the bridge answers', () => {
		for (const id of READS) expect(skill, id).toContain(`- ${id}:`);
		expect([...DOCS_READS.keys()].sort()).toEqual(READS);
	});

	it('agree on what each read takes', () => {
		for (const id of READS) expect(DOCS_READS.get(id), id).toEqual(skillParams(id));
	});

	it('name every action a card may declare', () => {
		const manifest = docsSection('### The file');
		for (const action of ACTIONS) {
			expect(skill, action).toContain(`- ${action}: `);
			expect(manifest, action).toContain(`\`${action}\``);
		}
	});

	it('name every call on window.dn', () => {
		const reference = docsSection('### `window.dn`');
		for (const call of SURFACE) {
			expect(names(skill, call), `skill: dn.${call}`).toBe(true);
			expect(names(reference, call), `docs: dn.${call}`).toBe(true);
		}
	});

	it('list the same card classes as the docs', () => {
		const css = docsSection('### Card CSS');
		const documented = [...css.matchAll(/`(\.dn-[a-z0-9-]+)`/g)].map((m) => m[1]!);
		for (const name of documented) {
			expect(skill, name).toContain(name);
			expect(blockSkill, `block skill: ${name}`).toContain(name);
		}
	});

	it('keep the Custom block agent skill aligned with window.dn and free of secrets or URLs', () => {
		for (const id of READS) expect(blockSkill, id).toContain(`- ${id}:`);
		for (const action of ACTIONS) expect(blockSkill, action).toContain(`- ${action}: `);
		for (const call of SURFACE) {
			if (call === 'settings') continue;
			expect(names(blockSkill, call), `blockSkill: dn.${call}`).toBe(true);
		}
		expect(blockSkill).toContain('16 KB');
		expect(blockSkill).toContain('dn-block');
		expect(blockSkill).not.toMatch(/https?:\/\//i);
		expect(blockSkill).not.toMatch(/\bdnk_|Bearer\s|Authorization:/i);
	});
});
