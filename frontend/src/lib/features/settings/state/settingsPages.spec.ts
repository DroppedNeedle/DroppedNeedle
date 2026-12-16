import { readdirSync, readFileSync } from 'node:fs';
import { join, relative } from 'node:path';
import { fileURLToPath } from 'node:url';

import { expect, it } from 'vitest';

import { SETTINGS_BLOCKS } from './settingsPages';

// A link to a block lands only when exactly one element on its page carries
// the id: missing, the link stops at the top of the page; twice, it lands on
// whichever drew first. A block is marked with `settingsBlock('id')`, or with
// `block="id"` on a component that marks its own root.
const src = fileURLToPath(new URL('../../../..', import.meta.url));
const MARK = /settingsBlock\(\s*'([\w-]+)'|\bblock="([\w-]+)"/g;

function svelteFiles(dir: string): string[] {
	return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
		const path = join(dir, entry.name);
		if (entry.isDirectory()) return svelteFiles(path);
		return entry.name.endsWith('.svelte') ? [path] : [];
	});
}

it('marks every block in the list exactly once, and nothing else', () => {
	const marks = new Map<string, string[]>();
	for (const path of svelteFiles(src)) {
		for (const found of readFileSync(path, 'utf8').matchAll(MARK)) {
			const id = found[1] ?? found[2];
			marks.set(id, [...(marks.get(id) ?? []), relative(src, path)]);
		}
	}
	const twice = [...marks].filter(([, files]) => files.length > 1);
	expect(Object.keys(SETTINGS_BLOCKS).filter((id) => !marks.has(id))).toEqual([]);
	expect([...marks.keys()].filter((id) => !Object.hasOwn(SETTINGS_BLOCKS, id))).toEqual([]);
	expect(twice).toEqual([]);
});
