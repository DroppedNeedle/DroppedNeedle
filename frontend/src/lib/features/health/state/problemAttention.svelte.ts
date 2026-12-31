// Per-admin memory of health problems already seen in the header mark, kept in
// this browser through createUserChoice. A new broken or warning problem shouts
// once; after it is seen the mark stays a quiet bell with a severity dot, and
// count drift on the same problem stays quiet.
import { createUserChoice } from '$lib/stores/userChoice.svelte';
import {
	countBySeverity,
	problemKey,
	type Problem,
	type ProblemSeverity
} from '../queries/problems.svelte';

const MAX_SEEN_PROBLEMS = 200;

export interface ProblemAttentionSummary {
	counts: Record<ProblemSeverity, number>;
	/** Highest unseen broken or warning severity, or null when calm. */
	loudSeverity: 'broken' | 'warning' | null;
	/** Loud button label, empty when calm. */
	loudLabel: string;
	/** Keys of current problems not yet seen. */
	newKeys: string[];
	/** Worst active severity for the quiet dot, or null when healthy. */
	dotSeverity: ProblemSeverity | null;
	/** Accessible name for the quiet bell, naming every active group. */
	quietLabel: string;
}

/** Read stored seen keys, treating corrupt JSON as an empty list. */
export function parseSeenProblems(raw: string | null): string[] {
	if (!raw) return [];
	let parsed: unknown;
	try {
		parsed = JSON.parse(raw);
	} catch {
		return [];
	}
	if (!Array.isArray(parsed)) return [];
	const keys: string[] = [];
	for (const item of parsed) {
		if (typeof item !== 'string' || keys.includes(item)) continue;
		keys.push(item);
	}
	return capKeys(keys);
}

function dedupeKeys(keys: readonly string[]): string[] {
	const next: string[] = [];
	for (const key of keys) {
		if (!next.includes(key)) next.push(key);
	}
	return next;
}

function capKeys(keys: string[]): string[] {
	return keys.length > MAX_SEEN_PROBLEMS ? keys.slice(-MAX_SEEN_PROBLEMS) : keys;
}

function sameKeys(a: readonly string[], b: readonly string[]): boolean {
	return a.length === b.length && a.every((key, index) => key === b[index]);
}

/** True when every check answered, so the list is not missing rows. */
export function isCompleteProblemsResponse(problems: readonly Problem[]): boolean {
	return !problems.some((problem) => problem.kind === 'could_not_check');
}

/** Add the current problems' keys to the seen set, deduped and bounded. */
export function withSeenProblems(seen: readonly string[], problems: readonly Problem[]): string[] {
	const next = dedupeKeys(seen);
	for (const problem of problems) {
		const key = problemKey(problem);
		if (!next.includes(key)) next.push(key);
	}
	return capKeys(next);
}

/** Drop seen keys that resolved, but only when the response was complete. */
export function reconcileSeenProblems(
	seen: readonly string[],
	problems: readonly Problem[]
): string[] {
	if (!isCompleteProblemsResponse(problems)) return seen.slice();
	const current = problems.map(problemKey);
	const next = dedupeKeys(seen).filter((key) => current.includes(key));
	return capKeys(next);
}

/** What the header mark should show for the current problems and seen keys. */
export function summarizeProblemAttention(
	problems: readonly Problem[],
	seen: readonly string[]
): ProblemAttentionSummary {
	const counts = countBySeverity([...problems]);
	const newKeys: string[] = [];
	for (const problem of problems) {
		const key = problemKey(problem);
		if (!seen.includes(key) && !newKeys.includes(key)) newKeys.push(key);
	}
	const broken = problems.filter((problem) => problem.severity === 'broken');
	const warning = problems.filter((problem) => problem.severity === 'warning');
	const unseenBroken = broken.filter((problem) => !seen.includes(problemKey(problem))).length;
	const unseenWarning = warning.filter((problem) => !seen.includes(problemKey(problem))).length;

	let loudSeverity: 'broken' | 'warning' | null = null;
	let loudLabel = '';
	if (unseenBroken > 0) {
		loudSeverity = 'broken';
		const someSeen = broken.length > unseenBroken;
		loudLabel = someSeen
			? `${unseenBroken} new ${unseenBroken === 1 ? 'needs' : 'need'} you`
			: `${unseenBroken} ${unseenBroken === 1 ? 'needs' : 'need'} you`;
	} else if (unseenWarning > 0) {
		loudSeverity = 'warning';
		const someSeen = warning.length > unseenWarning;
		loudLabel = someSeen ? `${unseenWarning} new to look at` : `${unseenWarning} to look at`;
	}

	const dotSeverity: ProblemSeverity | null =
		counts.broken > 0 ? 'broken' : counts.warning > 0 ? 'warning' : counts.info > 0 ? 'info' : null;
	const parts: string[] = [];
	if (counts.broken > 0)
		parts.push(`${counts.broken} ${counts.broken === 1 ? 'needs' : 'need'} you`);
	if (counts.warning > 0) parts.push(`${counts.warning} worth a look`);
	if (counts.info > 0) parts.push(`${counts.info} for your information`);
	const quietLabel = parts.length > 0 ? `Health notifications: ${parts.join(', ')}` : '';

	return { counts, loudSeverity, loudLabel, newKeys, dotSeverity, quietLabel };
}

/** Seen problem keys for the signed-in admin in this browser. */
export const seenProblemsChoice = createUserChoice<string[]>({
	keyPrefix: 'droppedneedle_health_seen',
	fallback: [],
	parse: parseSeenProblems
});

/** Remember every current problem as seen; no write when nothing changed. */
export function markProblemsSeen(problems: readonly Problem[]): void {
	const current = seenProblemsChoice.value;
	const next = withSeenProblems(current, problems);
	if (sameKeys(current, next)) return;
	seenProblemsChoice.set(next);
}

/** Forget seen keys that resolved in a complete response; no write when unchanged. */
export function pruneSeenProblems(problems: readonly Problem[]): void {
	if (!isCompleteProblemsResponse(problems)) return;
	const current = seenProblemsChoice.value;
	if (current.length === 0) return;
	const next = reconcileSeenProblems(current, problems);
	if (sameKeys(current, next)) return;
	seenProblemsChoice.set(next);
}
