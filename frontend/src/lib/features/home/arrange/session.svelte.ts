// One time arranging Home: the draft board, what it started as and what
// Reset puts back. Every change is to the draft; nothing is saved until Done.
// Widgets this viewer's role cannot see stay out of the board but keep their
// places, so a save never drops them from a layout others share. A card from
// the person's library sits in a spot of its own, with its own settings; a
// card deleted while arranging leaves every spot at once.
import { cardConsole } from '$lib/features/cards/console/log.svelte';
import { offNote, type CardSources } from '$lib/features/cards/state/sources';
import type {
	CardSettingValue,
	CodeCardsPolicy,
	CustomCardSummary
} from '$lib/features/cards/queries/cards.svelte';
import { fitsAt, resizeTo } from '$lib/ui/board/boardEngine';
import {
	DESKTOP_TRACKS,
	byPlace,
	compactRows,
	desktopSpan,
	placeGrid,
	type BoardItemMeta,
	type BoardWidth
} from '$lib/ui/board/layout';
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
	/**
	 * Who may make and place Code cards here, and whether the page's
	 * content-security policy lets any run; Admins only and not running
	 * when unset.
	 */
	codeCards?: { policy: CodeCardsPolicy; canAuthor: boolean; cspEnforced: boolean };
}

/** At most this many Code card spots on one board, as the server checks. */
export const MAX_CODE_SPOTS = 4;

/** What placing a card needs to know about it. */
export type PlaceableCard = Pick<
	CustomCardSummary,
	'id' | 'kind' | 'scope' | 'title' | 'stock' | 'content_hash' | 'capabilities'
>;

type CardEntry = Extract<ResolvedBoardItem, { kind: 'card' }>;

function entryRunsCode(entry: ResolvedBoardItem): boolean {
	return (
		entry.kind === 'card' &&
		(entry.card_kind === 'code' || entry.card_capabilities?.has_custom_code === true)
	);
}

/**
 * A widget this viewer's role cannot use, kept off their board. It follows
 * the widgets beside it on its row, or, alone on its row, the widgets after
 * it, so rows moving while arranging carry it with them.
 */
interface Kept {
	entry: ResolvedBoardItem;
	/** The widgets on its row when arranging began. */
	mates: string[];
	/** The widgets on the rows below it, in reading order. */
	following: string[];
}

/** One state of the draft, for Undo. */
interface Snapshot {
	items: HomeBoardItem[];
	hidden: BuiltinHomeWidget[];
	showYear: boolean;
}

export class HomeArrangeSession {
	readonly target: EditTarget;
	/** The revision a save is made against; a card delete that strips the saved board moves it on. */
	revision = $state(0);
	readonly hasOwn: boolean;
	readonly houseCustomized: boolean;
	readonly inherited: ResolvedPageLayoutDocument;
	readonly builtins: BuiltinWidgetInfo[];
	readonly codeCards: NonNullable<ArrangeStart['codeCards']>;
	readonly #viewer: ArrangeStart['viewer'];

	items = $state.raw<HomeBoardItem[]>([]);
	/** The plugin routes and named feeds cards may call, as this viewer sees them; unknown until read. */
	sources = $state.raw<CardSources | null>(null);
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
		this.codeCards = start.codeCards ?? {
			policy: 'admins_only',
			canAuthor: start.viewer.isAdmin,
			cspEnforced: false
		};
		this.#viewer = start.viewer;
		this.#load(start.document);
		this.#start = this.document;
	}

	#load(doc: ResolvedPageLayoutDocument) {
		const placed = placeGrid(doc.items);
		const kept: Kept[] = [];
		const shown: HomeBoardItem[] = [];
		for (const entry of placed) {
			if (hiddenForRole(entry, this.#viewer)) kept.push({ entry, mates: [], following: [] });
			else shown.push(toHomeItem(entry, entry.available));
		}
		for (const each of kept) {
			const row = each.entry.row ?? 0;
			each.mates = shown.filter((item) => item.row === row).map((item) => item.id);
			each.following = shown.filter((item) => (item.row ?? 0) > row).map((item) => item.id);
		}
		this.#kept = kept;
		this.items = shown;
		this.hidden = [...doc.hidden];
		this.showYear = doc.show_year_in_review;
	}

	/**
	 * The draft as it would be saved: every widget placed, and rows nothing
	 * is on closed up. A kept widget goes back on its row-mate's row, at the
	 * first free row below when its tracks were taken; one that was alone on
	 * its row goes on a row of its own just before the first widget still
	 * here that followed it, or last.
	 */
	get document(): PageLayoutDocument {
		let placed = this.items.slice();
		const find = (ids: string[]) =>
			ids.map((id) => placed.find((each) => each.id === id)).find((each) => each !== undefined);
		for (const { entry, mates, following } of this.#kept) {
			const item = toHomeItem(entry, false);
			const col = item.col ?? 0;
			const beside = find(mates);
			if (beside) {
				let row = beside.row ?? 0;
				while (!fitsAt(placed, item, row, col)) row += 1;
				placed.push({ ...item, row });
				continue;
			}
			const after = find(following);
			const row = after
				? (after.row ?? 0)
				: placed.reduce((deepest, each) => Math.max(deepest, each.row ?? 0), -1) + 1;
			if (!fitsAt(placed, item, row, col)) {
				placed = placed.map((each) =>
					(each.row ?? 0) >= row ? { ...each, row: (each.row ?? 0) + 1 } : each
				);
			}
			placed.push({ ...item, row });
		}
		const items = compactRows(placed.sort(byPlace)).map((item) => toDocumentItem(item));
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

	/** Code card spots on the board (including Studio cards with custom code), at most four. */
	get codeCardSpotCount(): number {
		return (
			this.items.filter((item) => entryRunsCode(item.entry)).length +
			this.#kept.filter(({ entry }) => entryRunsCode(entry)).length
		);
	}

	/** How many spots on the board hold this card. */
	cardSpots(cardId: string): number {
		return this.items.filter((item) => item.entry.kind === 'card' && item.entry.card_id === cardId)
			.length;
	}

	get customCount(): number {
		const isCustom = (entry: ResolvedBoardItem) => entry.kind === 'custom' || entry.kind === 'card';
		return (
			this.items.filter((item) => isCustom(item.entry)).length +
			this.#kept.filter(({ entry }) => isCustom(entry)).length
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

	// On `row` where it has free tracks, the first run from the left; else on
	// a new row there, the rows below moving down one with their gaps.
	#place(item: HomeBoardItem, row: number) {
		const span = desktopSpan(item.width);
		let col = 0;
		while (col + span <= DESKTOP_TRACKS && !fitsAt(this.items, item, row, col)) col += 1;
		const shifted =
			col + span <= DESKTOP_TRACKS
				? this.items
				: this.items.map((each) =>
						(each.row ?? 0) >= row ? { ...each, row: (each.row ?? 0) + 1 } : each
					);
		const placed = { ...item, col: col + span <= DESKTOP_TRACKS ? col : 0, row };
		this.items = [...shifted, placed].sort(byPlace);
		this.added = [...this.added, item.id];
		this.#edits += 1;
	}

	/** Puts a built-in on the board on desktop row `row`, from the hidden list or new. */
	showBuiltin(widget: BuiltinHomeWidget, row: number) {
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
		this.#place(toHomeItem(entry, entry.available), row);
	}

	/** Adds a custom widget the builder made, on desktop row `row`. */
	addCustom(config: CustomWidgetConfig, width: BoardWidth, rows: number, row: number): string {
		const entry: ResolvedBoardItem = {
			kind: 'custom',
			id: this.#freeId(`c_${randomPart()}`),
			config,
			width,
			rows: CUSTOM_RULES[config.widget].maxRows > 1 ? rows : null,
			available: true,
			unavailable_reason: null
		};
		this.#place(toHomeItem(entry, true), row);
		return entry.id;
	}

	/** Saves the builder's changes to a custom widget on the board. */
	editCustom(id: string, config: CustomWidgetConfig, width: BoardWidth, rows: number) {
		const items = this.items.map((item) => {
			if (item.id !== id || item.entry.kind !== 'custom') return item;
			const entry: ResolvedBoardItem = {
				...item.entry,
				config,
				width,
				rows,
				col: item.col,
				row: item.row,
				available: true,
				unavailable_reason: null
			};
			return toHomeItem(entry, true);
		});
		// a wider widget keeps its place and moves what it now covers down
		this.items = resizeTo(items, id, width, rows);
		this.#edits += 1;
	}

	/** Removes a custom widget. Returns its Undo. */
	removeCustom(id: string): () => void {
		const before = this.#snapshot();
		this.items = this.items.filter((item) => item.id !== id);
		this.#edits += 1;
		return this.#undoTo(before);
	}

	/** Puts a card from the library on desktop row `row`, as a spot of its own. */
	addCard(
		card: PlaceableCard,
		width: BoardWidth,
		rows: number,
		row: number,
		settings: Record<string, CardSettingValue> = {}
	): string {
		const entry: CardEntry = {
			kind: 'card',
			id: this.#freeId(`cs_${randomPart()}`),
			card_id: card.id,
			card_kind: card.kind,
			card_scope: card.scope,
			card_title: card.title,
			card_stock: card.stock,
			card_hash: card.content_hash,
			card_capabilities: card.capabilities,
			settings,
			width,
			rows,
			available: true,
			unavailable_reason: null
		};
		this.#place(toHomeItem(entry, true), row);
		return entry.id;
	}

	/** One spot's own settings, and its size when that changed too. */
	updateCardSettings(
		spotId: string,
		settings: Record<string, CardSettingValue>,
		size?: { width: BoardWidth; rows: number }
	) {
		const items = this.items.map((item) =>
			item.id === spotId && item.entry.kind === 'card'
				? toHomeItem({ ...item.entry, settings, ...this.#where(item) }, item.available)
				: item
		);
		// a wider spot keeps its place and moves what it now covers down
		this.items = size ? resizeTo(items, spotId, size.width, size.rows) : items;
		this.#edits += 1;
	}

	/** A card saved while arranging: every spot of it shows the new copy. */
	refreshCard(card: PlaceableCard) {
		const fresh = (entry: CardEntry): CardEntry => ({
			...entry,
			card_title: card.title,
			card_stock: card.stock,
			card_hash: card.content_hash,
			card_capabilities: card.capabilities
		});
		this.items = this.items.map((item) =>
			item.entry.kind === 'card' && item.entry.card_id === card.id
				? toHomeItem({ ...fresh(item.entry), ...this.#where(item) }, item.available)
				: item
		);
		this.#kept = this.#kept.map((each) =>
			each.entry.kind === 'card' && each.entry.card_id === card.id
				? { ...each, entry: fresh(each.entry) }
				: each
		);
	}

	/**
	 * A card was deleted: its spots leave the draft. The server took them off
	 * the saved board in the same write and moved its revision on by one, so
	 * the draft follows it there rather than meeting a stale revision at Done.
	 */
	removeCardById(cardId: string): number {
		const holds = (entry: { kind: string; card_id?: string }) =>
			entry.kind === 'card' && entry.card_id === cardId;
		const before = this.items.length + this.#kept.length;
		this.items = this.items.filter((item) => !holds(item.entry));
		this.#kept = this.#kept.filter(({ entry }) => !holds(entry));
		const removed = before - this.items.length - this.#kept.length;
		const start = this.#start;
		if (this.revision > 0 && start.items.some(holds)) {
			this.revision += 1;
			this.#start = { ...start, items: start.items.filter((item) => !holds(item)) };
		}
		return removed;
	}

	/** What a card spot's tape says while arranging, and whether it has an Edit. */
	chrome(item: HomeBoardItem): Pick<BoardItemMeta, 'tapeTag' | 'tapeNote' | 'editableCustom'> {
		const entry = item.entry;
		if (entry.kind !== 'card') return {};
		const code = entry.card_kind === 'code';
		const runsCode = entryRunsCode(entry);
		const errors = runsCode ? cardConsole.errorCount(entry.card_id) : 0;
		const sources = this.sources;
		// with code cards off nothing runs, so no source is singled out as off
		const off =
			runsCode && this.codeCards.policy !== 'off' && entry.available && sources
				? offNote(entry.card_capabilities, sources.routes, sources.feeds, this.#viewer.isAdmin)
				: '';
		const note = [errors ? `${errors} ${errors === 1 ? 'error' : 'errors'} - Console` : '', off]
			.filter(Boolean)
			.join(' · ');
		return {
			tapeTag: code ? 'Code card' : 'Studio card',
			tapeNote: note || undefined,
			editableCustom: this.spotHasSettings(entry) || this.canEditCard(entry)
		};
	}

	/** The card behind a spot declares settings for each spot. */
	spotHasSettings(entry: ResolvedBoardItem): boolean {
		return entry.kind === 'card' && (entry.card_capabilities?.settings?.length ?? 0) > 0;
	}

	/**
	 * Whether this person may change the card itself from here. A pure Studio
	 * card runs no code, so the code card policy never stops its edit; a Studio
	 * card with custom code blocks follows the code card policy.
	 */
	canEditCard(entry: ResolvedBoardItem): boolean {
		if (entry.kind !== 'card') return false;
		const runsCode = entryRunsCode(entry);
		if (runsCode && this.codeCards.policy === 'off') return false;
		if (entry.card_scope === 'house') return this.target === 'house' && this.#viewer.isAdmin;
		return this.target === 'own' && (!runsCode || this.codeCards.canAuthor);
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

	// where a widget is on the board now, which its saved entry may not say yet
	#where(item: HomeBoardItem) {
		return { width: item.width, rows: item.rows, col: item.col, row: item.row };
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
