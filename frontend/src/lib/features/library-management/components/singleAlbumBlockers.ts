// What stops or warns about one album, said once per problem. A blocker names
// its files; a file held only because another file in its album is blocked
// (BUNDLE_BLOCKED) waits with it and is counted, not listed.
import type { LibraryManagementPlanItem } from '$lib/features/library-management/queries/types';
import {
	firstDeferredSource,
	managementReasonLabel,
	managementStringList,
	qualifiedManagementReasonLabel,
	titleManagementValue
} from './LibraryManagementDisplay';

const BUNDLE_BLOCKED = 'BUNDLE_BLOCKED';

export interface AlbumBlocker {
	key: string;
	code: string | null;
	label: string;
	message: string | null;
	action: string | null;
	/** Library-relative files with this problem that the message does not already name. */
	paths: string[];
}

export interface AlbumBlockers {
	/** Files that stop the album by themselves. */
	primaryCount: number;
	/** Files that only wait for the others. */
	waitingCount: number;
	groups: AlbumBlocker[];
}

/** A warning or blocker string as a sentence: codes get their label. */
function formatWarningText(value: string): string {
	if (/^[A-Z0-9_]+$/.test(value)) return managementReasonLabel(value);
	if (/^[a-z0-9_]+$/.test(value)) return titleManagementValue(value);
	return value;
}

function isStopped(item: LibraryManagementPlanItem): boolean {
	return item.eligibility === 'blocked' || item.eligibility === 'stale';
}

export function albumBlockers(items: readonly LibraryManagementPlanItem[]): AlbumBlockers {
	const stopped = items.filter(isStopped);
	const waiting = stopped.filter((item) => item.reason_code === BUNDLE_BLOCKED);
	const primary = stopped.filter((item) => item.reason_code !== BUNDLE_BLOCKED);
	const listed = primary.length > 0 ? primary : waiting;

	const groups = new Map<string, AlbumBlocker>();
	// Groups whose sentence names the file itself: one entry per code, every file listed.
	const perFile = new Set<AlbumBlocker>();
	const add = (
		key: string,
		make: () => AlbumBlocker,
		path: string | null | undefined,
		namesFile = false
	) => {
		let group = groups.get(key);
		if (!group) {
			group = make();
			groups.set(key, group);
			if (namesFile) perFile.add(group);
		}
		if (path && !group.paths.includes(path) && (namesFile || !group.message?.includes(path))) {
			group.paths.push(path);
		}
	};

	for (const item of listed) {
		const code = item.reason_code ?? null;
		const message = item.reason?.message?.trim() || null;
		const path = item.source_relative_path;
		if (code) {
			const namesFile = Boolean(path && message?.includes(path));
			const key = namesFile ? `code:${code}` : `code:${code}\u0000${message ?? ''}`;
			add(
				key,
				() => ({
					key,
					code,
					label: qualifiedManagementReasonLabel(code, firstDeferredSource(item)),
					message,
					action: item.reason?.action?.trim() || null,
					paths: []
				}),
				path,
				namesFile
			);
		}
		for (const blocker of managementStringList(item.capability.blockers)) {
			const raw = blocker.trim();
			if (!raw || raw === message || raw === code) continue;
			const text = formatWarningText(raw);
			if (text === message) continue;
			add(
				`text:${text}`,
				() => ({
					key: `text:${text}`,
					code: null,
					label: text,
					message: null,
					action: null,
					paths: []
				}),
				item.source_relative_path
			);
		}
	}

	// One file keeps its own sentence, which names it; several are listed under the label.
	for (const group of perFile) {
		if (group.paths.length === 1) group.paths = [];
		else group.message = null;
	}

	return {
		primaryCount: listed.length,
		waitingCount: primary.length > 0 ? waiting.length : 0,
		groups: [...groups.values()]
	};
}

/** Every warning on an album's files, each sentence once. */
export function albumWarningLines(items: readonly LibraryManagementPlanItem[]): string[] {
	const list: string[] = [];
	const add = (text: string) => {
		const trimmed = text.trim();
		if (trimmed && !list.includes(trimmed)) list.push(trimmed);
	};
	for (const item of items) {
		for (const warning of managementStringList(item.capability.warnings)) {
			add(formatWarningText(warning));
		}
		for (const loss of managementStringList(item.capability.representation_losses)) {
			add(formatWarningText(loss));
		}
		if (item.eligibility === 'warning' && item.reason_code) {
			add(
				item.reason?.message ||
					qualifiedManagementReasonLabel(item.reason_code, firstDeferredSource(item))
			);
		}
	}
	return list;
}
