import { readdirSync, readFileSync, statSync } from 'node:fs';
import { dirname, join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { describe, expect, it } from 'vitest';

const srcRoot = join(dirname(fileURLToPath(import.meta.url)), '..', '..');
const FORBIDDEN_MOCK =
	/\bvi\.(?:mock|doMock)\(\s*['"](@tanstack\/svelte-query|\$lib\/api\/(?:v3\/)?client|[^'"]*\/queries\/[^'"]*)['"]/;
const NEEDS_BROWSER =
	/\.svelte['"]|['"](?:vitest-browser-svelte|vitest\/browser|\$lib\/test\/render)['"]|\$(?:state|derived|effect)\b|\b(?:document|window|HTMLElement|mount)\b|\bindexedDB\b|\bIDB[A-Z]\w*/;

// Shrinking allowlist of pre-existing specs that mock query/API modules.
// New specs must fake HTTP via `$lib/test/api` and render with a real QueryClient.
const LEGACY_MOCK_SPECS = [
	'lib/features/discover/state/deckSampler.spec.ts',
	'lib/features/player/state/player.spec.ts',
	'lib/features/player/state/scrobble.spec.ts',
	'lib/features/player/state/scrobble.svelte.spec.ts',
	'lib/queries/effects.spec.ts',
	'lib/queries/events/dispatcher.spec.ts',
	'lib/utils/logout.spec.ts',
	'lib/utils/userSessionCleanup.spec.ts'
] as const;

const specs = (readdirSync(srcRoot, { recursive: true, encoding: 'utf8' }) as string[])
	.map((entry) => entry.replaceAll('\\', '/'))
	.filter(
		(entry) => /\.(?:spec|test)\.ts$/.test(entry) && entry !== 'lib/test/spec-hygiene.spec.ts'
	)
	.filter((entry) => statSync(join(srcRoot, entry)).isFile())
	.map((path) => ({ path, source: readFileSync(join(srcRoot, path), 'utf8') }));

describe('frontend spec hygiene', () => {
	it('forbids new query/API vi.mock specs and flags stale allowlist entries', () => {
		const allowed = new Set<string>(LEGACY_MOCK_SPECS);
		const offending = specs.filter((s) => FORBIDDEN_MOCK.test(s.source)).map((s) => s.path);
		const offendingSet = new Set(offending);
		expect(offending.filter((path) => !allowed.has(path))).toEqual([]);
		expect(LEGACY_MOCK_SPECS.filter((path) => !offendingSet.has(path))).toEqual([]);
	});

	it('forbids pure-TS *.svelte.spec.ts files that do not use Svelte or DOM', () => {
		const pure = specs
			.filter((s) => /\.svelte\.(?:spec|test)\.ts$/.test(s.path) && !NEEDS_BROWSER.test(s.source))
			.map((s) => s.path);
		expect(pure).toEqual([]);
	});
});
