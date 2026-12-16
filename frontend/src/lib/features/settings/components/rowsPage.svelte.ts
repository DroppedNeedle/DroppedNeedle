// One page of folded rows, in either area: which rows are open, which have
// been drawn, and which hold unsaved edits. Rows open and close here, so a
// landing or a refused save can open one. How a page saves is the area's:
// `settingsPage.svelte.ts` joins a Settings page's sections in one bar, and
// `profileSection.svelte.ts` leaves each Profile form its own Save.
import { getContext, setContext } from 'svelte';
import { SvelteSet } from 'svelte/reactivity';

import type { BlockId } from '../state/settingsPages';
import type { RowIcon } from './blockSearch';

const PAGE = Symbol('settings-page');
const ROW = Symbol('settings-row');

export interface Folds {
	/** The page's blocks, from the list: a page of one or two opens them by itself. */
	blocks: readonly BlockId[];
	open: readonly BlockId[];
	title: (block: BlockId) => string;
	icon: (block: BlockId) => RowIcon | undefined;
	/** True when the row has unsaved edits. */
	isChanged: (row: BlockId) => boolean;
}

/** What a row reads from the page it sits on. */
export interface RowsPage {
	isChanged: (row: BlockId) => boolean;
	isOpen: (row: BlockId) => boolean;
	/** The row's body has been drawn, so it stays mounted while folded. */
	isDrawn: (row: BlockId) => boolean;
	open: (row: BlockId) => void;
	toggle: (row: BlockId) => void;
	/** Adds a row in page order; called by the row as it is made. Returns its leave. */
	addRow: (row: BlockId) => () => void;
	title: (row: BlockId) => string;
	icon: (row: BlockId) => RowIcon | undefined;
}

export function createFolds({ blocks, open, title, icon, isChanged }: Folds) {
	// Rows in page order: each row adds itself as it is made.
	const rows = new SvelteSet<BlockId>();
	const opened = new SvelteSet<BlockId>(open);
	// Rows closed by hand on a page that opens its rows by itself.
	const shut = new SvelteSet<BlockId>();
	// Rows whose body has been drawn: it stays mounted while folded.
	const seen = new SvelteSet<BlockId>(open);
	// Counted from the list, so no body is drawn while the rows are still being made.
	const opensAll = blocks.length <= 2;

	function isOpen(row: BlockId): boolean {
		return opensAll ? !shut.has(row) : opened.has(row);
	}

	function openRow(row: BlockId): void {
		seen.add(row);
		opened.add(row);
		shut.delete(row);
	}

	const folds: RowsPage = {
		isChanged,
		isOpen,
		isDrawn: (row) => isOpen(row) || seen.has(row),
		open: openRow,
		toggle(row) {
			if (!isOpen(row)) return openRow(row);
			seen.add(row);
			opened.delete(row);
			shut.add(row);
		},
		addRow(row) {
			rows.add(row);
			setContext(ROW, row);
			return () => rows.delete(row);
		},
		title,
		icon
	};
	return { folds, rows };
}

/** Makes `page` the page its rows read. */
export function provideRowsPage(page: RowsPage): void {
	setContext(PAGE, page);
}

/** The row being made, for a form or draft made inside it. Call while it initialises. */
export function currentRow<B extends BlockId = BlockId>(): B | undefined {
	return getContext<B | undefined>(ROW);
}

/** The page a part sits on, or undefined outside one (the setup guide). */
export function rowsPageIfAny(): RowsPage | undefined {
	return getContext<RowsPage | undefined>(PAGE);
}

/** The page a row sits on. */
export function settingsPageOf(): RowsPage {
	const page = getContext<RowsPage | undefined>(PAGE);
	if (!page) throw new Error('A settings row sits inside a page of rows.');
	return page;
}
