// What the Organize tab says about a Try it on 5 run or the last manual run:
// one line in album counts, a chip per outcome, and which actions fit.
import type {
	LibraryManagementPreviewDetailResponse,
	ManagementRecentDirectRun
} from '$lib/features/library-management/queries/types';

export type RunIcon = 'busy' | 'error' | 'warning' | 'success' | 'done' | 'refresh';

export type RunChip = { label: string; tone: 'warning' | 'error' | 'neutral' };

/** `review_parked` opens a parked plan as it is; `review_blocked` plans a finished run's blocked albums again. */
export type RunAction =
	| 'review_parked'
	| 'review_blocked'
	| 'replan_failed'
	| 'review_changes'
	| 'view_run'
	| 'undo'
	| 'undo_waiting'
	| 'dismiss';

export interface RunStatus {
	icon: RunIcon;
	text: string;
	chips: RunChip[];
	actions: RunAction[];
}

/** A run's albums by outcome. */
export interface RunCounts {
	written: number;
	organized: number;
	failed: number;
	blocked: number;
	deferred: number;
	/** The plan, or part of it, went out of date. */
	stale: boolean;
}

/** Where a Try it on 5 run stands. */
export type TryFiveState = 'unknown' | 'running' | 'failed' | 'parked' | 'done';

export function albumCount(count: number): string {
	return `${count.toLocaleString()} ${count === 1 ? 'album' : 'albums'}`;
}

export function detailCounts(detail: LibraryManagementPreviewDetailResponse): RunCounts {
	const summary = detail.summary;
	return {
		written: detail.succeeded_count ?? 0,
		organized:
			(summary?.organized_bundle_count ?? 0) -
			(summary?.deferred_no_change_bundle_count ?? 0) +
			(summary?.organized_album_count ?? 0),
		failed: detail.failed_count ?? 0,
		blocked: summary?.needs_call_bundle_count ?? 0,
		deferred: summary?.deferred_bundle_count ?? 0,
		stale: detail.stale || (summary?.stale_count ?? 0) > 0
	};
}

function recentRunCounts(run: ManagementRecentDirectRun): RunCounts {
	return {
		written: run.written_albums,
		organized: run.organized_albums,
		failed: run.failed_albums,
		blocked: run.blocked_albums,
		deferred: run.deferred_albums,
		stale: run.stale || run.stale_albums > 0
	};
}

function chips(counts: RunCounts): RunChip[] {
	const list: RunChip[] = [];
	const add = (count: number, word: string, tone: RunChip['tone']) => {
		if (count > 0) list.push({ label: `${count.toLocaleString()} ${word}`, tone });
	};
	add(counts.blocked, 'blocked', 'warning');
	add(counts.failed, 'failed', 'error');
	add(counts.deferred, 'finish later', 'neutral');
	return list;
}

function finishedIcon(counts: RunCounts, runFailed = false): RunIcon {
	return runFailed || counts.failed > 0 ? 'error' : counts.blocked > 0 ? 'warning' : 'success';
}

function followUps(counts: RunCounts): RunAction[] {
	return [
		...(counts.blocked > 0 ? (['review_blocked'] as const) : []),
		...(counts.failed > 0 ? (['replan_failed'] as const) : [])
	];
}

// A run parked before writing. Albums it checked off as already organized are
// still said, then what held the rest: blocked albums, a plan gone out of date,
// or the library switched off.
function parked(
	counts: RunCounts,
	organizedText: string,
	blockedText: string,
	withChips: boolean
): RunStatus {
	const organized = counts.organized > 0 ? organizedText : null;
	if (counts.blocked > 0) {
		return {
			icon: 'warning',
			text: organized ?? blockedText,
			chips: withChips || organized ? chips(counts) : [],
			actions: ['review_parked', 'dismiss']
		};
	}
	const text = counts.stale
		? organized
			? `${organized} The plan for the rest went out of date.`
			: 'Nothing was organized: the plan went out of date.'
		: organized
			? `${organized} Check that the library is turned on, then organize the rest.`
			: 'Nothing was organized. Check that the library is turned on, then try again.';
	return { icon: 'warning', text, chips: [], actions: ['review_changes', 'dismiss'] };
}

function isAre(count: number): string {
	return count === 1 ? 'is' : 'are';
}

export function tryFiveStatus(
	state: TryFiveState,
	requested: number,
	counts: RunCounts | null
): RunStatus {
	if (state === 'unknown') {
		return {
			icon: 'error',
			text: 'Could not check the sample run status. Check Activity for details.',
			chips: [],
			actions: ['dismiss']
		};
	}
	if (state === 'running' || !counts) {
		return {
			icon: 'busy',
			text: `Organizing ${albumCount(requested)}...`,
			chips: [],
			actions: ['undo_waiting']
		};
	}
	if (state === 'failed') {
		return {
			icon: 'error',
			text: 'Sample organize run did not complete. Check Activity for details.',
			chips: [],
			actions: ['view_run', 'dismiss']
		};
	}
	if (state === 'parked') {
		return parked(
			counts,
			`Organized ${albumCount(counts.organized)}.`,
			`None of the ${requested.toLocaleString()} could be organized. ${counts.blocked.toLocaleString()} ${isAre(counts.blocked)} blocked.`,
			false
		);
	}
	const done = counts.written + counts.organized;
	const clean = counts.blocked === 0 && counts.failed === 0;
	return {
		icon: finishedIcon(counts),
		text:
			done === 0
				? 'Nothing was organized.'
				: `Organized ${albumCount(done)}.${clean && counts.written > 0 ? ' Check them in your player before doing the rest.' : ''}`,
		chips: chips(counts),
		actions: [...followUps(counts), 'undo', 'dismiss']
	};
}

export function lastRunStatus(run: ManagementRecentDirectRun): RunStatus {
	const counts = recentRunCounts(run);
	if (run.state === 'ready') {
		return parked(
			counts,
			`Last run organized ${albumCount(counts.organized)}.`,
			`Nothing was organized. ${albumCount(counts.blocked)} ${isAre(counts.blocked)} blocked.`,
			true
		);
	}
	const done = counts.written + counts.organized;
	const runFailed = run.state === 'failed';
	if (runFailed && done === 0 && counts.failed === 0 && counts.blocked === 0) {
		return {
			icon: 'error',
			text: 'Last run failed before applying changes.',
			chips: [],
			actions: ['view_run', 'dismiss']
		};
	}
	const attention = runFailed || counts.blocked > 0 || counts.failed > 0;
	return {
		icon: finishedIcon(counts, runFailed),
		text:
			done === 0
				? 'Nothing was organized.'
				: `Last run organized ${albumCount(done)}${runFailed ? ' before it stopped' : ''}.`,
		chips: chips(counts),
		actions: [...followUps(counts), ...(attention ? (['view_run'] as const) : []), 'dismiss']
	};
}
