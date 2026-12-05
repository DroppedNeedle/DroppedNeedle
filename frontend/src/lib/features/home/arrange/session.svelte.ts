// One time arranging Home: the draft board, what it started as and what
// Reset puts back. Every change is to the draft; nothing is saved until Done.
// Widgets this viewer's role cannot see stay out of the board but keep their
// places, so a save never drops them from a layout others share.
import type { BoardWidth } from '$lib/ui/board/layout';
import type {
	BuiltinHomeWidget,
	BuiltinWidgetInfo,
	CustomWidgetConfig,
	EditTarget,
	PageLayoutDocument,
	ResolvedBoardItem,
	ResolvedPageLayoutDocument
} from '../queries/layouts.svelte';
import {
	BUILTIN_RULES,
	CUSTOM_RULES,
	defaultHomeDocument,
	hiddenForRole,
	plainDocument,
	sameDocument,
	toDocumentItem,
	toHomeItem,
	type HomeBoardItem
} from '../state/widgets';

/** Where arranging starts. */
export interface ArrangeStart {
	target: EditTarget;
	document: ResolvedPageLayoutDocument;
	/** The revision a save is made against. */
	revision: number;
	/** The caller has a layout of their own now (a personal board). */
	hasOwn: boolean;
	/** The house layout is saved (a house board). */
	houseCustomized: boolean;
	/** What Reset puts back: the house layout or the default, as the viewer sees it. */
	inherited: ResolvedPageLayoutDocument;
	builtins: BuiltinWidgetInfo[];
	/** Who is arranging: what their role cannot use stays off their board. */
	viewer: { isAdmin: boolean; isCurator: boolean };
}

interface Kept {
	entry: ResolvedBoardItem;
	/** The widgets before it when arranging began, nearest first. */
	after: string[];
}

/** One state of the draft, for Undo. */
interface Snapshot {
	items: HomeBoardItem[];
	hidden: BuiltinHomeWidget[];
	showYear: boolean;
}

export class HomeArrangeSession {
	readonly target: EditTarget;
	readonly revision: number;
	readonly hasOwn: boolean;
	readonly houseCustomized: boolean;
	readonly inherited: ResolvedPageLayoutDocument;
	readonly builtins: BuiltinWidgetInfo[];
	readonly #viewer: ArrangeStart['viewer'];

	items = $state.raw<HomeBoardItem[]>([]);
	hidden = $state.raw<BuiltinHomeWidget[]>([]);
	showYear = $state(true);
	/** Widgets added since the sheet opened, to slap in when it closes. */
	added = $state.raw<string[]>([]);

	#kept: Kept[] = [];
	#start = $state.raw<PageLayoutDocument>({ version: 1, items: [] });
	#edits = $state(0);

	constructor(start: ArrangeStart) {
		this.target = start.target;
		this.revision = start.revision;
		this.hasOwn = start.hasOwn;
		this.houseCustomized = start.houseCustomized;
		this.inherited = start.inherited;
		this.builtins = start.builtins;
		this.#viewer = start.viewer;
		this.#load(start.document);
		this.#start = this.document;
	}

	#load(doc: ResolvedPageLayoutDocument) {
		const kept: Kept[] = [];
		const shown: HomeBoardItem[] = [];
		doc.items.forEach((entry, index) => {
			if (hiddenForRole(entry, this.#viewer)) {
				const after = doc.items.slice(0, index).map((each) => each.id);
				kept.push({ entry, after: after.reverse() });
			} else {
				shown.push(toHomeItem(entry, entry.available));
			}
		});
		this.#kept = kept;
		this.items = shown;
		this.hidden = [...doc.hidden];
		this.showYear = doc.show_year_in_review;
	}

	/** The draft as it would be saved, the kept widgets back in their places. */
	get document(): PageLayoutDocument {
		const items = this.items.map((item) => toDocumentItem(item));
		for (const { entry, after } of this.#kept) {
			// after the nearest widget that was before it and still is; else first
			const anchor = after.find((id) => items.some((item) => item.id === id));
			const at = anchor === undefined ? 0 : items.findIndex((item) => item.id === anchor) + 1;
			items.splice(at, 0, toDocumentItem({ entry, width: entry.width, rows: entry.rows ?? 1 }));
		}
		return { version: 1, show_year_in_review: this.showYear, hidden: [...this.hidden], items };
	}

	get dirty(): boolean {
		return !sameDocument(this.document, this.#start);
	}

	/** The count the Arrange bar shows: none once the draft is back where it started. */
	get changes(): number {
		return this.dirty ? Math.max(this.#edits, 1) : 0;
	}

	/** Every widget on the board, the kept ones included. */
	get total(): number {
		return this.items.length + this.#kept.length;
	}

	get customCount(): number {
		return (
			this.items.filter((item) => item.entry.kind === 'custom').length +
			this.#kept.filter(({ entry }) => entry.kind === 'custom').length
		);
	}

	/** The draft matches what Reset would put back. */
	get inheritedNow(): boolean {
		return sameDocument(this.document, plainDocument(this.inherited));
	}

	#snapshot(): Snapshot {
		return { items: this.items, hidden: this.hidden, showYear: this.showYear };
	}

	#undoTo(before: Snapshot) {
		return () => {
			this.items = before.items;
			this.hidden = before.hidden;
			this.showYear = before.showYear;
			this.#edits += 1;
		};
	}

	/** A move or resize from the board. */
	arranged(items: HomeBoardItem[]) {
		this.items = items;
		this.#edits += 1;
	}

	/** Takes a widget off; a built-in goes on the hidden list. Returns its Undo. */
	hide(item: HomeBoardItem): () => void {
		const before = this.#snapshot();
		this.items = this.items.filter((each) => each.id !== item.id);
		if (item.entry.kind === 'builtin' && !this.hidden.includes(item.entry.widget)) {
			this.hidden = [...this.hidden, item.entry.widget];
		}
		this.#edits += 1;
		return this.#undoTo(before);
	}

	setYear(show: boolean) {
		this.showYear = show;
		this.#edits += 1;
	}

	#place(item: HomeBoardItem, at: number) {
		const next = [...this.items];
		next.splice(Math.min(Math.max(at, 0), next.length), 0, item);
		this.items = next;
		this.added = [...this.added, item.id];
		this.#edits += 1;
	}

	/** Puts a built-in on the board at `at`, from the hidden list or new. */
	showBuiltin(widget: BuiltinHomeWidget, at: number) {
		if (this.items.some((item) => item.entry.kind === 'builtin' && item.entry.widget === widget))
			return;
		const info = this.builtins.find((each) => each.widget === widget);
		// at its width and rows on the default Home
		const usual = defaultHomeDocument().items.find(
			(each) => each.kind === 'builtin' && each.widget === widget
		);
		const entry: ResolvedBoardItem = {
			kind: 'builtin',
			id: this.#freeId(`bi_${widget}`),
			widget,
			width: usual?.width ?? BUILTIN_RULES[widget].allowedWidths[0],
			rows: usual?.rows ?? null,
			available: info?.available ?? true,
			unavailable_reason: info?.unavailable_reason ?? null
		};
		this.hidden = this.hidden.filter((each) => each !== widget);
		this.#place(toHomeItem(entry, entry.available), at);
	}

	/** Adds a custom widget the builder made. */
	addCustom(config: CustomWidgetConfig, width: BoardWidth, rows: number, at: number): string {
		const entry: ResolvedBoardItem = {
			kind: 'custom',
			id: this.#freeId(`c_${randomPart()}`),
			config,
			width,
			rows: CUSTOM_RULES[config.widget].maxRows > 1 ? rows : null,
			available: true,
			unavailable_reason: null
		};
		this.#place(toHomeItem(entry, true), at);
		return entry.id;
	}

	/** Saves the builder's changes to a custom widget on the board. */
	editCustom(id: string, config: CustomWidgetConfig, width: BoardWidth, rows: number) {
		this.items = this.items.map((item) => {
			if (item.id !== id || item.entry.kind !== 'custom') return item;
			const entry: ResolvedBoardItem = {
				...item.entry,
				config,
				width,
				rows,
				available: true,
				unavailable_reason: null
			};
			return toHomeItem(entry, true);
		});
		this.#edits += 1;
	}

	/** Removes a custom widget. Returns its Undo. */
	removeCustom(id: string): () => void {
		const before = this.#snapshot();
		this.items = this.items.filter((item) => item.id !== id);
		this.#edits += 1;
		return this.#undoTo(before);
	}

	/** Puts the inherited layout back in the draft. Returns its Undo. */
	reset(): () => void {
		const before = { ...this.#snapshot(), kept: this.#kept };
		this.#load(this.inherited);
		this.#edits += 1;
		return () => {
			this.#kept = before.kept;
			this.#undoTo(before)();
		};
	}

	#freeId(wanted: string): string {
		const taken = [
			...this.items.map((item) => item.id),
			...this.#kept.map(({ entry }) => entry.id)
		];
		if (!taken.includes(wanted)) return wanted;
		for (let n = 2; ; n += 1) if (!taken.includes(`${wanted}_${n}`)) return `${wanted}_${n}`;
	}
}

function randomPart(): string {
	const bytes = new Uint8Array(4);
	crypto.getRandomValues(bytes);
	return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
}
