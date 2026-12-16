// One Settings page drawn as folded rows, with one save for the whole page.
// Every settings section made under `createSettingsPage` joins the page: its
// bar shows while any section is unsaved, names the rows that changed and
// saves them all. A section's checks (`beforeSave`) all run before anything
// is saved, so a cancelled confirm saves nothing. A refused section keeps its
// edit and stays unsaved while the others save; its row opens and the field
// the server refused takes focus. Rows open and close here, so a landing or
// a refused save can open one.
import { getContext, setContext, tick } from 'svelte';
import { SvelteSet } from 'svelte/reactivity';

import { ApiError } from '$lib/api/errors';
import { toastStore } from '$lib/stores/toast';
import { hostSettingsSections, type JoinedSection } from '$lib/ui/settingsSection.svelte';
import { SETTINGS_BLOCKS, type SettingsBlockId, type SettingsPageId } from '../state/settingsPages';
import { blockTitle } from './settingsSearch';

const PAGE = Symbol('settings-page');
const ROW = Symbol('settings-row');

interface Member {
	section: JoinedSection;
	/** The row the section was made in, if any. */
	home: SettingsBlockId | undefined;
}

/** The rows of `member` with unsaved edits. */
function changedRows({ section, home }: Member): SettingsBlockId[] {
	if (!section.dirty) return [];
	const rowOf = section.rowOf;
	const rows = rowOf
		? section.changed.map((field) => rowOf(field) as SettingsBlockId | undefined)
		: [home];
	const named = rows.filter((row): row is SettingsBlockId => row !== undefined);
	return named.length > 0 ? named : home ? [home] : [];
}

/** The row a refused or failed save points at. */
function failedRow(member: Member): SettingsBlockId | undefined {
	const { section } = member;
	const field = section.refused;
	const row = field ? (section.rowOf?.(field) as SettingsBlockId | undefined) : undefined;
	return row ?? changedRows(member)[0] ?? member.home;
}

/**
 * Why a section was not saved, naming its row once, and the field too when
 * the row holds more than one. Read once the row is open.
 */
function failureLine(member: Member): string {
	const { section } = member;
	const row = failedRow(member);
	const reason = section.error ?? 'Could not save. Try again.';
	if (!row) return reason;
	const title = section.name ?? blockTitle(row);
	const refusal = section.refusal;
	if (!refusal) return `${title}: ${reason}`;
	const fields =
		document
			.getElementById(`${row}-body`)
			?.querySelectorAll('input:not([type="hidden"]), select, textarea').length ?? 0;
	if (fields <= 1) return `${title}: ${refusal.reason}`;
	// "AcoustID user key" in the AcoustID row is "user key"
	const label = refusal.label.toLowerCase().startsWith(`${title.toLowerCase()} `)
		? refusal.label.slice(title.length + 1)
		: refusal.label;
	return `${title}, ${label}: ${refusal.reason}`;
}

function said(error: unknown): string {
	if (error instanceof ApiError && error.status >= 400 && error.status < 500) return error.message;
	if (error instanceof Error && !(error instanceof ApiError) && error.message) return error.message;
	return 'Could not save. Try again.';
}

/**
 * Call while the page's component initialises, before it makes any section.
 * `open` names rows that start open, such as Health's status.
 */
export function createSettingsPage(pageId: SettingsPageId, open: readonly SettingsBlockId[] = []) {
	const members = new SvelteSet<Member>();
	// Rows in page order: each row adds itself as it is made.
	const rows = new SvelteSet<SettingsBlockId>();
	const opened = new SvelteSet<SettingsBlockId>(open);
	// Rows closed by hand on a page that opens its rows by itself.
	const shut = new SvelteSet<SettingsBlockId>();
	// Rows whose body has been drawn: it stays mounted while folded.
	const seen = new SvelteSet<SettingsBlockId>(open);
	let saving = $state(false);
	let failure = $state<string | null>(null);

	hostSettingsSections({
		join(section) {
			const member = { section, home: getContext<SettingsBlockId | undefined>(ROW) };
			members.add(member);
			return () => members.delete(member);
		}
	});

	const unsaved = $derived([...members].filter((member) => member.section.dirty));
	const changed = $derived(unsaved.flatMap(changedRows));
	const blocked = $derived.by(() => {
		for (const member of unsaved) {
			const held = member.section.blocked;
			if (held) {
				const row =
					(member.section.rowOf?.(held.field) as SettingsBlockId | undefined) ??
					changedRows(member)[0];
				const title = member.section.name ?? (row ? blockTitle(row) : null);
				return title ? `${title}: ${held.reason}` : held.reason;
			}
		}
		return null;
	});
	// A page with one or two rows opens them by itself. Counted from the
	// page's blocks, so no body is drawn while the rows are still being made.
	const opensAll = Object.values(SETTINGS_BLOCKS).filter((page) => page === pageId).length <= 2;

	function isOpen(row: SettingsBlockId): boolean {
		return opensAll ? !shut.has(row) : opened.has(row);
	}

	function openRow(row: SettingsBlockId): void {
		seen.add(row);
		opened.add(row);
		shut.delete(row);
	}

	function toggle(row: SettingsBlockId): void {
		if (!isOpen(row)) return openRow(row);
		seen.add(row);
		opened.delete(row);
		shut.add(row);
	}

	function focusRefused(row: SettingsBlockId): void {
		const body = document.getElementById(`${row}-body`);
		const target =
			body?.querySelector<HTMLElement>('[aria-invalid="true"]') ??
			document.getElementById(`${row}-toggle`);
		// clear of the bar pinned at the foot
		target?.focus({ preventScroll: true });
		target?.scrollIntoView({ block: 'center' });
	}

	async function save(): Promise<void> {
		const pending = unsaved;
		if (pending.length === 0 || blocked) return;
		saving = true;
		failure = null;
		try {
			for (const member of pending) {
				try {
					if (member.section.beforeSave && !(await member.section.beforeSave())) return;
				} catch (error) {
					const row = failedRow(member);
					failure = row ? `${blockTitle(row)}: ${said(error)}` : said(error);
					return;
				}
			}
			const failed: Member[] = [];
			for (const member of pending) if (!(await member.section.save())) failed.push(member);
			if (failed.length === 0) {
				toastStore.show({ message: 'Saved.', type: 'success' });
				return;
			}
			for (const member of failed) {
				const row = failedRow(member);
				if (row) openRow(row);
			}
			await tick();
			failure = failed.map(failureLine).join(' ');
			const first = failedRow(failed[0]);
			if (first) focusRefused(first);
		} finally {
			saving = false;
		}
	}

	function discard(): void {
		for (const member of unsaved) member.section.discard();
		failure = null;
	}

	const page = {
		/** True while any section on the page has unsaved edits. */
		get dirty() {
			return unsaved.length > 0;
		},
		/** True when the row has unsaved edits. */
		isChanged: (row: SettingsBlockId) => changed.includes(row),
		isOpen,
		/** The row's body has been drawn, so it stays mounted while folded. */
		isDrawn: (row: SettingsBlockId) => isOpen(row) || seen.has(row),
		open: openRow,
		toggle,
		/** Adds a row in page order; called by the row as it is made. */
		addRow(row: SettingsBlockId): () => void {
			rows.add(row);
			setContext(ROW, row);
			return () => rows.delete(row);
		},
		save,
		discard,
		/** The page bar's props: `<SaveBar {...page.bar} />`. */
		get bar() {
			// A named form ("Ada's quota") is called by its name, not its row's.
			const unnamed = unsaved.filter((member) => !member.section.name).flatMap(changedRows);
			const names = [
				...[...rows].filter((row) => unnamed.includes(row)).map(blockTitle),
				...unsaved.flatMap((member) => member.section.name ?? [])
			];
			const status = failure
				? { tone: 'error' as const, message: failure }
				: blocked
					? // what is still to fill in, not a failure
						{ tone: 'info' as const, message: blocked }
					: names.length > 0
						? { tone: 'info' as const, message: `Unsaved: ${names.join(', ')}` }
						: null;
			return {
				onsave: save,
				ondiscard: discard,
				dirty: unsaved.length > 0,
				saving,
				disabled: Boolean(blocked),
				status
			};
		}
	};
	setContext(PAGE, page);
	return page;
}

export type SettingsPage = ReturnType<typeof createSettingsPage>;

/** The page a part sits on, or undefined outside a Settings page (the setup guide). */
export function settingsPageIfAny(): SettingsPage | undefined {
	return getContext<SettingsPage | undefined>(PAGE);
}

/** The page a row sits on. */
export function settingsPageOf(): SettingsPage {
	const page = getContext<SettingsPage | undefined>(PAGE);
	if (!page) throw new Error('A settings row sits inside a page made with createSettingsPage.');
	return page;
}
