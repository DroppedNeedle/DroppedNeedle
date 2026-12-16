// What the Organize tab's setup band and run line say about the folders'
// saved setup: automatic organizing, the rule set each folder uses, and
// which folders are left alone.

import type { LibraryManagementRootOverrides } from '$lib/features/library-management/queries/types';
import { settingsPath } from '$lib/features/settings/state/settingsPages';

export interface SetupFolder {
	id: string;
	name: string;
	/** False when the folder is left alone. */
	enabled: boolean;
	/** The rule set the folder uses, its own or the default. */
	profileId: string;
	/** The folder's own switches laid over its rule set. */
	overrides: LibraryManagementRootOverrides | null;
	downloads: boolean;
	imports: boolean;
	scans: boolean;
}

export interface SetupCell {
	/** The mono caps label, wide and on a phone. */
	label: string;
	phoneLabel: string;
	/** On or off, for the chip; null shows none. */
	on: boolean | null;
	/** The desktop line. */
	text: string;
	/** The phone line, short enough not to clip at 390px. */
	short: string;
	/** Everything, for the line's title. */
	full: string;
	/** The link's visible words, its accessible name and where it goes (before the base path). */
	link: string;
	linkName: string;
	href: string;
}

/** Two halves side by side, or one row when there is nothing to split. */
export type SetupBand =
	{ kind: 'split'; cells: [SetupCell, SetupCell] } | { kind: 'single'; cell: SetupCell };

const RULES_FOLDERS = '/library/management?tab=rules#rules-folders';
const RULES_AUTOMATIC = '/library/management?tab=rules#rules-automatic';

function plural(count: number, one: string, many: string): string {
	return `${count} ${count === 1 ? one : many}`;
}

function capitalize(text: string): string {
	return `${text.charAt(0).toUpperCase()}${text.slice(1)}`;
}

/** The short trigger names Rules uses: "downloads, imports, scans". */
function triggerNames(folder: SetupFolder): string {
	const parts: string[] = [];
	if (folder.downloads) parts.push('downloads');
	if (folder.imports) parts.push('imports');
	if (folder.scans) parts.push('scans');
	return parts.join(', ');
}

function writesAutomatically(folder: SetupFolder): boolean {
	return folder.enabled && (folder.downloads || folder.imports || folder.scans);
}

export function distinctProfileIds(folders: SetupFolder[]): string[] {
	const ids: string[] = [];
	for (const folder of folders) {
		if (folder.enabled && !ids.includes(folder.profileId)) ids.push(folder.profileId);
	}
	return ids;
}

function automaticCell(managed: SetupFolder[]): SetupCell {
	const base = { label: 'Automatic', phoneLabel: 'Auto' };
	const automatic = managed.filter(writesAutomatically);
	if (automatic.length === 0) {
		const text = 'Manual only';
		return {
			...base,
			on: false,
			text,
			short: text,
			full: text,
			link: 'Turn on',
			linkName: 'Turn on automatic organizing in Rules',
			href: RULES_AUTOMATIC
		};
	}
	const link = { link: 'Rules', linkName: 'Automatic organizing rules', href: RULES_AUTOMATIC };
	const triggers = automatic.map(triggerNames);
	const shared =
		automatic.length === managed.length && triggers.every((names) => names === triggers[0]);
	const perFolder = managed
		.map(
			(folder) => `${folder.name}: ${writesAutomatically(folder) ? triggerNames(folder) : 'off'}`
		)
		.join(' · ');
	if (shared) {
		const text = capitalize(triggers[0]);
		return {
			...base,
			...link,
			on: true,
			text,
			short: text,
			full: managed.length === 1 ? text : perFolder
		};
	}
	const text =
		automatic.length < managed.length
			? `${automatic.length} of ${plural(managed.length, 'folder', 'folders')}`
			: managed.length === 2
				? 'Both folders'
				: `All ${managed.length} folders`;
	return { ...base, ...link, on: true, text, short: text, full: perFolder };
}

function rulesCell(
	folders: SetupFolder[],
	managed: SetupFolder[],
	profileName: (id: string) => string
): SetupCell {
	const base = {
		label: 'Rules',
		phoneLabel: 'Rules',
		on: null,
		link: 'Rules',
		linkName: 'Folder rules',
		href: RULES_FOLDERS
	};
	const profileIds = distinctProfileIds(folders);
	const leftAlone = folders.length - managed.length;
	const perFolder = folders
		.map(
			(folder) => `${folder.name}: ${folder.enabled ? profileName(folder.profileId) : 'left alone'}`
		)
		.join(' · ');
	if (profileIds.length === 1 && leftAlone === 0) {
		const text = profileName(profileIds[0]);
		return { ...base, text, short: text, full: text };
	}
	const sets =
		profileIds.length === 1
			? profileName(profileIds[0])
			: plural(profileIds.length, 'rule set', 'rule sets');
	const text =
		folders.length === 2
			? perFolder
			: `${sets}${leftAlone > 0 ? ` · ${plural(leftAlone, 'folder', 'folders')} left alone` : ''}`;
	const short = `${sets}${leftAlone > 0 ? ` · ${leftAlone} left alone` : ''}`;
	return { ...base, text, short, full: perFolder };
}

export function setupBand(folders: SetupFolder[], profileName: (id: string) => string): SetupBand {
	if (folders.length === 0) {
		const text = 'Add a library folder in Settings first.';
		return {
			kind: 'single',
			cell: {
				label: 'Folders',
				phoneLabel: 'Folders',
				on: null,
				text,
				short: text,
				full: text,
				link: 'Settings',
				linkName: 'Library folders in Settings',
				href: settingsPath('library-folders')
			}
		};
	}
	const managed = folders.filter((folder) => folder.enabled);
	if (managed.length === 0) {
		const text = folders.length === 1 ? 'Left alone' : 'All folders left alone';
		return {
			kind: 'single',
			cell: {
				label: folders.length === 1 ? 'Folder' : 'Folders',
				phoneLabel: folders.length === 1 ? 'Folder' : 'Folders',
				on: false,
				text,
				short: text,
				full: text,
				link: 'Turn on in Rules',
				linkName: 'Turn on in Rules',
				href: RULES_FOLDERS
			}
		};
	}
	return {
		kind: 'split',
		cells: [automaticCell(managed), rulesCell(folders, managed, profileName)]
	};
}
