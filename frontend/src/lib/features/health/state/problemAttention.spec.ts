import { afterEach, describe, expect, it, vi } from 'vitest';
import { toAuthUser } from '$lib/features/auth/queries/types';
import { authStore } from '$lib/stores/authStore.svelte';
import { stubLocalStorage } from '$lib/test/fixtures';
import { problemKey, type Problem } from '../queries/problems.svelte';
import {
	isCompleteProblemsResponse,
	markProblemsSeen,
	parseSeenProblems,
	pruneSeenProblems,
	reconcileSeenProblems,
	summarizeProblemAttention,
	withSeenProblems
} from './problemAttention.svelte';

function makeProblem(overrides: Partial<Problem> = {}): Problem {
	return {
		kind: 'audio_health_attention',
		severity: 'warning',
		subject: null,
		count: 16,
		since_at: null,
		accept_folder: null,
		stale: false,
		...overrides
	};
}

function signIn(id: string): void {
	authStore.setUser(
		toAuthUser({
			id,
			display_name: id,
			role: 'admin',
			email: null,
			avatar_url: null,
			username: id,
			username_display: id
		})
	);
}

describe('problemKey', () => {
	it('identifies a problem by severity, kind, subject and disk path, ignoring counts', () => {
		const base = makeProblem();
		expect(problemKey({ ...base, count: 16 })).toBe(problemKey({ ...base, count: 17 }));
		expect(problemKey({ ...base, count: 1 })).toBe(problemKey({ ...base, count: 99 }));
		expect(problemKey({ ...base, subject: undefined })).toBe(
			problemKey({ ...base, subject: null })
		);
		expect(problemKey({ ...base, disk: null })).toBe(problemKey(base));

		expect(problemKey({ ...base, severity: 'broken' })).not.toBe(problemKey(base));
		expect(problemKey({ ...base, kind: 'disk_low' })).not.toBe(problemKey(base));
		expect(problemKey({ ...base, subject: 'library' })).not.toBe(problemKey(base));
		expect(
			problemKey({
				...base,
				disk: { path: '/music', filesystem: 'ext4', free_bytes: 1, total_bytes: 2 }
			})
		).not.toBe(problemKey(base));
	});
});

describe('parseSeenProblems', () => {
	it('reads a stored array of strings', () => {
		expect(parseSeenProblems('["a","b"]')).toEqual(['a', 'b']);
	});

	it('turns missing or corrupt storage into an empty list', () => {
		expect(parseSeenProblems(null)).toEqual([]);
		expect(parseSeenProblems('')).toEqual([]);
		expect(parseSeenProblems('{not-json')).toEqual([]);
		expect(parseSeenProblems('{"a":1}')).toEqual([]);
		expect(parseSeenProblems('"a"')).toEqual([]);
		expect(parseSeenProblems('[1,null,"a",{},"a"]')).toEqual(['a']);
	});

	it('caps and dedupes stored keys at 200', () => {
		const raw = JSON.stringify([...Array.from({ length: 250 }, (_, i) => `k${i}`), 'k0', 'k1']);
		const parsed = parseSeenProblems(raw);
		expect(parsed).toHaveLength(200);
		expect(parsed[0]).toBe('k50');
		expect(parsed[199]).toBe('k249');
	});
});

describe('withSeenProblems', () => {
	it('adds unseen problem keys, dedupes and keeps the newest 200', () => {
		const first = makeProblem();
		const second = makeProblem({ kind: 'disk_low', subject: 'library' });
		expect(withSeenProblems([], [first, second])).toEqual([problemKey(first), problemKey(second)]);
		expect(withSeenProblems([problemKey(first), problemKey(first)], [second])).toEqual([
			problemKey(first),
			problemKey(second)
		]);

		const seen = Array.from({ length: 200 }, (_, i) => `k${i}`);
		const next = withSeenProblems(seen, [
			makeProblem({
				kind: 'disk_low',
				subject: 'new-0',
				disk: { path: '/music', filesystem: 'ext4' }
			})
		]);
		expect(next).toHaveLength(200);
		expect(next[0]).toBe('k1');
		expect(next.at(-1)).toBe(
			problemKey(
				makeProblem({
					kind: 'disk_low',
					subject: 'new-0',
					disk: { path: '/music', filesystem: 'ext4' }
				})
			)
		);
	});
});

describe('isCompleteProblemsResponse', () => {
	it('is false when a check could not run', () => {
		expect(isCompleteProblemsResponse([])).toBe(true);
		expect(isCompleteProblemsResponse([makeProblem()])).toBe(true);
		expect(
			isCompleteProblemsResponse([
				makeProblem(),
				makeProblem({ kind: 'could_not_check', subject: 'library', count: 1 })
			])
		).toBe(false);
	});
});

describe('reconcileSeenProblems', () => {
	it('prunes resolved keys only on a complete response', () => {
		const warning = makeProblem();
		const broken = makeProblem({
			kind: 'download_client_down',
			severity: 'broken',
			subject: 'slskd',
			count: 1
		});
		const seen = [problemKey(warning), problemKey(broken)];

		expect(reconcileSeenProblems(seen, [broken])).toEqual([problemKey(broken)]);
		expect(
			reconcileSeenProblems(seen, [
				broken,
				makeProblem({ kind: 'could_not_check', subject: 'library', count: 1 })
			])
		).toEqual(seen);
	});

	it('re-alerts a problem that resolved and returned', () => {
		const warning = makeProblem();
		const key = problemKey(warning);
		const afterClear = reconcileSeenProblems([key], []);
		expect(afterClear).toEqual([]);

		const back = summarizeProblemAttention([makeProblem({ count: 16 })], afterClear);
		expect(back.loudSeverity).toBe('warning');
		expect(back.loudLabel).toBe('1 to look at');
		expect(back.newKeys).toEqual([key]);
	});
});

describe('summarizeProblemAttention', () => {
	it('is empty when nothing is wrong', () => {
		expect(summarizeProblemAttention([], [])).toEqual({
			counts: { broken: 0, warning: 0, info: 0 },
			loudSeverity: null,
			loudLabel: '',
			newKeys: [],
			dotSeverity: null,
			quietLabel: ''
		});
	});

	it('shouts for a new warning and stays calm across count drift', () => {
		const warning = makeProblem({ count: 16 });
		const key = problemKey(warning);
		const fresh = summarizeProblemAttention([warning], []);
		expect(fresh.loudSeverity).toBe('warning');
		expect(fresh.loudLabel).toBe('1 to look at');
		expect(fresh.dotSeverity).toBe('warning');
		expect(fresh.quietLabel).toBe('Health notifications: 1 worth a look');
		expect(fresh.newKeys).toEqual([key]);

		for (const count of [17, 15]) {
			const drifted = summarizeProblemAttention([makeProblem({ count })], [key]);
			expect(drifted.loudSeverity).toBeNull();
			expect(drifted.loudLabel).toBe('');
			expect(drifted.newKeys).toEqual([]);
			expect(drifted.dotSeverity).toBe('warning');
			expect(drifted.quietLabel).toBe('Health notifications: 1 worth a look');
		}
	});

	it('orders severity broken > warning > info for loud state and dot', () => {
		const broken = makeProblem({
			kind: 'download_client_down',
			severity: 'broken',
			subject: 'slskd',
			count: 1
		});
		const warning = makeProblem();
		const info = makeProblem({
			kind: 'provider_degraded',
			severity: 'info',
			subject: 'musicbrainz',
			count: 1
		});

		const all = summarizeProblemAttention([broken, warning, info], []);
		expect(all.loudSeverity).toBe('broken');
		expect(all.loudLabel).toBe('1 needs you');
		expect(all.dotSeverity).toBe('broken');
		expect(all.newKeys).toEqual([problemKey(broken), problemKey(warning), problemKey(info)]);
		expect(all.quietLabel).toBe(
			'Health notifications: 1 needs you, 1 worth a look, 1 for your information'
		);

		const warningLoud = summarizeProblemAttention([broken, warning, info], [problemKey(broken)]);
		expect(warningLoud.loudSeverity).toBe('warning');
		expect(warningLoud.loudLabel).toBe('1 to look at');
		expect(warningLoud.dotSeverity).toBe('broken');

		const calm = summarizeProblemAttention(
			[broken, warning, info],
			[problemKey(broken), problemKey(warning)]
		);
		expect(calm.loudSeverity).toBeNull();
		expect(calm.loudLabel).toBe('');
		expect(calm.dotSeverity).toBe('broken');
		expect(calm.newKeys).toEqual([problemKey(info)]);
		expect(calm.quietLabel).toBe(
			'Health notifications: 1 needs you, 1 worth a look, 1 for your information'
		);
	});

	it('formats singular and plural loud labels and marks new among seen', () => {
		const brokenA = makeProblem({
			kind: 'download_client_down',
			severity: 'broken',
			subject: 'slskd',
			count: 1
		});
		const brokenB = makeProblem({
			kind: 'download_client_down',
			severity: 'broken',
			subject: 'sabnzbd',
			count: 1
		});
		expect(summarizeProblemAttention([brokenA, brokenB], []).loudLabel).toBe('2 need you');
		expect(summarizeProblemAttention([brokenA, brokenB], [problemKey(brokenA)]).loudLabel).toBe(
			'1 new needs you'
		);
		expect(summarizeProblemAttention([brokenA, brokenB], [problemKey(brokenA)]).quietLabel).toBe(
			'Health notifications: 2 need you'
		);

		const warningA = makeProblem({ kind: 'disk_low', subject: 'library' });
		const warningB = makeProblem({ kind: 'disk_low', subject: 'downloads' });
		expect(summarizeProblemAttention([warningA, warningB], []).loudLabel).toBe('2 to look at');
		expect(summarizeProblemAttention([warningA, warningB], [problemKey(warningA)]).loudLabel).toBe(
			'1 new to look at'
		);
		expect(summarizeProblemAttention([warningA, warningB], [problemKey(warningA)]).quietLabel).toBe(
			'Health notifications: 2 worth a look'
		);
	});

	it('starts info-only problems quiet', () => {
		const info = makeProblem({
			kind: 'provider_degraded',
			severity: 'info',
			subject: 'musicbrainz',
			count: 1
		});
		const summary = summarizeProblemAttention([info], []);
		expect(summary.loudSeverity).toBeNull();
		expect(summary.loudLabel).toBe('');
		expect(summary.dotSeverity).toBe('info');
		expect(summary.newKeys).toEqual([problemKey(info)]);
		expect(summary.quietLabel).toBe('Health notifications: 1 for your information');
	});
});

describe('problem attention storage actions', () => {
	afterEach(() => {
		authStore.clear();
		vi.unstubAllGlobals();
		vi.restoreAllMocks();
	});

	it('marks new problems seen once and skips unchanged writes', () => {
		const storage = stubLocalStorage();
		signIn('admin-state-mark');
		const problem = makeProblem();

		markProblemsSeen([problem]);
		expect(storage.store.get('droppedneedle_health_seen:admin-state-mark')).toBe(
			JSON.stringify([problemKey(problem)])
		);
		const writes = storage.setItem.mock.calls.length;
		markProblemsSeen([problem]);
		expect(storage.setItem).toHaveBeenCalledTimes(writes);
	});

	it('prunes resolved keys on complete responses and holds them on partial ones', () => {
		const storage = stubLocalStorage();
		signIn('admin-state-prune');
		const warning = makeProblem();
		const broken = makeProblem({
			kind: 'download_client_down',
			severity: 'broken',
			subject: 'slskd',
			count: 1
		});
		markProblemsSeen([warning, broken]);
		const writes = storage.setItem.mock.calls.length;

		pruneSeenProblems([
			broken,
			makeProblem({ kind: 'could_not_check', severity: 'warning', subject: 'library', count: 1 })
		]);
		expect(storage.setItem).toHaveBeenCalledTimes(writes);
		expect(
			JSON.parse(storage.store.get('droppedneedle_health_seen:admin-state-prune') ?? 'null')
		).toEqual([problemKey(warning), problemKey(broken)]);

		pruneSeenProblems([broken]);
		expect(
			JSON.parse(storage.store.get('droppedneedle_health_seen:admin-state-prune') ?? 'null')
		).toEqual([problemKey(broken)]);
		const afterPrune = storage.setItem.mock.calls.length;
		pruneSeenProblems([broken]);
		expect(storage.setItem).toHaveBeenCalledTimes(afterPrune);
	});
});
