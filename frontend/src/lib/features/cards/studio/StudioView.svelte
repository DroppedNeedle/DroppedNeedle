<!--
	The Card Studio, pushed into the Add widgets sheet (almost fullscreen on
	desktop). New, it opens on "Start from": uniform tiles of starter cards
	drawn with the viewer's own music. Then the card sits large on a cutting
	mat on the left with direct click-and-drag block moving, beside a right
	Inspector rail with two tabs: Inspector (wide Add block button and
	expandable top-to-bottom hierarchy) and Card (title, stock, bands,
	sources, Open as code). A phone shows the proof on top and the blocks as
	slips, with Add, Inspector and Card pushed in place.
-->
<script lang="ts">
	import { onDestroy, untrack } from 'svelte';
	import { MediaQuery } from 'svelte/reactivity';
	import { ChevronDown, Plus, RotateCw, Settings2 } from 'lucide-svelte';
	import { ApiError } from '$lib/api/errors';
	import { applyEffects, cardsChanged, houseCardsChanged } from '$lib/queries/effects';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Tabs from '$lib/ui/Tabs.svelte';
	import { cardConsole } from '../console/log.svelte';
	import type { SkillNamedFeed } from '../make/agentSkill';
	import {
		createCreateCardMutation,
		createCreateHouseCardMutation,
		createUpdateCardMutation,
		createUpdateHouseCardMutation,
		getCardQuery,
		getMyCardsQuery,
		type CreateCustomCardRequest,
		type CustomCardDetail,
		type CustomCardScope,
		type UpdateCustomCardRequest
	} from '../queries/cards.svelte';
	import { GONE_LINE, OPEN_FAILED_LINE, RELOADED_LINE, SAVE_CARD, STALE_LINE } from '../make/copy';
	import { PROOF_WIDTH_SHORT, themeOfPage, type ProofView } from '../make/proof';
	import type { SheetBar } from '../state/sheetBar.svelte';
	import type { CardRouteState } from '../state/sources';
	import { createVisualData } from '../visual/data.svelte';
	import {
		allowsFull,
		blockById,
		definitionProblem,
		fromWire,
		hasCustomCode,
		usesPersonalSources,
		visualCapabilities
	} from '../visual/document';
	import { NONE_HIDDEN, breakpointOf } from '../visual/layout';
	import BlockCodeEditor from './BlockCodeEditor.svelte';
	import BlockPicker from './BlockPicker.svelte';
	import CardTab from './CardTab.svelte';
	import { createStudioChoices } from './choices.svelte';
	import EditTab from './EditTab.svelte';
	import InspectorTree from './InspectorTree.svelte';
	import { openAsCode } from './openAsCode';
	import StudioPlate from './StudioPlate.svelte';
	import StudioSlips from './StudioSlips.svelte';
	import { StudioDraft } from './studio.svelte';
	import TemplateTile from './TemplateTile.svelte';
	import { TEMPLATES, type StudioStart, type TemplateContext } from './templates';
	import {
		NEEDS_TITLE,
		PERSONAL_ON_HOUSE,
		START_LINE,
		STUDIO_TABS,
		EJECT_FAILED,
		EJECT_FAILED_SAVED,
		ejectedDescription,
		type StudioTab
	} from './copy';
	import './studio.css';

	interface Props {
		bar: SheetBar;
		/** The card to edit; a new card when unset. */
		cardId?: string | null;
		/** Where a new card is kept: the person's own, or the house's while arranging it. */
		scope: CustomCardScope;
		/** Spots this card has on the board being arranged. */
		spots?: number;
		/** Why the board cannot take one more card, or nothing when it can. */
		placeBlocked?: string;
		/** Why the board cannot take one more code-running card (e.g. 4-code cap). */
		codePlaceBlocked?: string;
		/** Code cards are on for this viewer: Open as code and Custom blocks are offered. */
		codeOn: boolean;
		/** Plugin routes offered to cards, as this viewer sees them. */
		pluginRoutes?: readonly CardRouteState[];
		/** Named feeds this viewer may read. */
		namedFeeds?: readonly SkillNamedFeed[];
		/** The page's content-security policy is on; without it no custom block runs. */
		cspEnforced?: boolean;
		/** A card was saved: new (`made`), or an edit. */
		onsaved: (card: CustomCardDetail, made: boolean) => void;
		/** Open as code made `code`; `studio` is this card as saved, `made` when it was new. */
		onejected: (code: CustomCardDetail, studio: CustomCardDetail, made: boolean) => void;
	}

	let {
		bar,
		cardId = null,
		scope,
		spots = 0,
		placeBlocked = '',
		codePlaceBlocked = '',
		codeOn,
		pluginRoutes = [],
		namedFeeds = [],
		cspEnforced = false,
		onsaved,
		onejected
	}: Props = $props();

	function randomPart(): string {
		const bytes = new Uint8Array(6);
		crypto.getRandomValues(bytes);
		return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
	}

	// the card being edited: the one opened, or the new one once its first save lands
	let editing = $state(untrack(() => cardId));
	const draftId = `studio-draft-${randomPart()}`;
	const activeCardId = $derived(editing ?? draftId);
	// the card as last saved here, and whether this view made it
	let lastSaved = $state<CustomCardDetail | null>(null);
	let madeHere = false;
	const draft = new StudioDraft();
	const wide = new MediaQuery('min-width: 1024px');

	let stage = $state<'start' | 'opening' | 'live'>(untrack(() => cardId) ? 'opening' : 'start');
	let tab = $state<StudioTab>('edit');
	let pushed = $state<'add' | StudioTab | null>(null);
	let expandedId = $state<string | null>(null);
	let editingCodeBlockId = $state<string | null>(null);
	let runEpoch = $state(0);
	let stripOpen = $state(false);
	let hidden = $state(0);
	let hiddenIds = $state<ReadonlySet<string>>(NONE_HIDDEN);
	let stale = $state(false);
	let revision = $state(0);
	let seededHash = '';
	let reseed = false;
	let ejecting = $state(false);
	let saved = $state<{ width: ProofView['width']; rows: number; description: string } | null>(null);
	let view = $state<ProofView>({
		width: 'half',
		rows: 1,
		phone: typeof window !== 'undefined' && window.innerWidth < 768,
		theme: themeOfPage()
	});

	const create = createCreateCardMutation();
	const createHouse = createCreateHouseCardMutation();
	const update = createUpdateCardMutation();
	const updateHouse = createUpdateHouseCardMutation();
	const saving = $derived(
		create.isPending || createHouse.isPending || update.isPending || updateHouse.isPending
	);

	const library = getMyCardsQuery(
		() => 'all',
		() => Boolean(editing)
	);
	const summary = $derived(library.data?.items.find((item) => item.id === editing));
	const detail = getCardQuery(
		() => editing,
		() => summary?.content_hash
	);
	const cardScope = $derived<CustomCardScope>(summary?.scope ?? scope);
	const house = $derived(cardScope === 'house');

	const data = createVisualData(
		() => draft.definition.sources,
		() => stage === 'live'
	);
	const choices = createStudioChoices(() => stage === 'live');
	// the artist the library holds most albums by, for Gap hunter's tile
	const top = createVisualData(
		() => [
			{ id: 'a', read: 'library.artists', params: { limit: 1, sort: 'album_count', order: 'desc' } }
		],
		() => stage === 'start'
	);
	const context = $derived.by((): TemplateContext => {
		const state = top.state('a');
		const first = state?.status === 'ready' ? state.answer.items[0] : null;
		return { artist: first ? { id: first.key, name: first.title } : null };
	});
	const templates = $derived(
		TEMPLATES.filter((template) => !template.houseOnly || house).map((template) => ({
			template,
			start: template.build(context)
		}))
	);

	const caps = $derived(visualCapabilities(draft.definition, draft.stock));
	const at = $derived(breakpointOf(view.width, view.phone));
	const fullProof = $derived(!view.phone && view.width === 'full');
	const editingCodeBlock = $derived.by(() => {
		if (!editingCodeBlockId) return null;
		const found = blockById(draft.definition, editingCodeBlockId);
		return found?.kind === 'custom' ? found : null;
	});
	const effectivePlaceBlocked = $derived(
		hasCustomCode(draft.definition) ? codePlaceBlocked || placeBlocked : placeBlocked
	);

	$effect(() => {
		if (editingCodeBlockId && (!editingCodeBlock || stage !== 'live')) {
			editingCodeBlockId = null;
		}
	});

	onDestroy(() => {
		if (!editing) cardConsole.clearPrefix(draftId);
	});
	/** Why an edit cannot open: the card is gone, or it could not be read. */
	const openProblem = $derived.by(() => {
		if (!editing || stage !== 'opening') return null;
		if (library.isError || detail.isError) return 'failed';
		if (library.isSuccess && !summary) return 'missing';
		return null;
	});
	const blockedLine = $derived.by(() => {
		if (stage !== 'live') return '';
		if (!draft.title.trim()) return NEEDS_TITLE;
		if (house && usesPersonalSources(draft.definition)) return PERSONAL_ON_HOUSE;
		return definitionProblem(draft.definition) ?? '';
	});
	const placedSize = $derived(
		editing && saved
			? `Places at ${PROOF_WIDTH_SHORT[saved.width]} · ${saved.rows} ${saved.rows === 1 ? 'row' : 'rows'}`
			: `Adds at ${PROOF_WIDTH_SHORT[sizeOf().width]} · ${view.rows} ${view.rows === 1 ? 'row' : 'rows'}`
	);

	/** The size a new card is placed at: the proof's, kept off full width for paper stock. */
	function sizeOf() {
		const width = view.width === 'full' && !allowsFull(draft.stock) ? 'three_quarter' : view.width;
		return { width, rows: view.rows };
	}

	function start(chosen: StudioStart, label: string) {
		draft.open(chosen, false);
		view = { ...view, width: chosen.width, rows: chosen.rows };
		stage = 'live';
		tab = 'edit';
		expandedId = null;
		draft.status = wide.current
			? `Started from ${label}. Pick a block to inspect it, or drag to move.`
			: `Started from ${label}. Tap a block below to edit it.`;
	}

	// An edit opens on the card as saved; a reload after a refused save
	// takes the newer copy over what was changed.
	$effect(() => {
		const loaded = detail.data;
		if (!loaded || loaded.definition.kind !== 'visual') return;
		const definition = fromWire(loaded.definition);
		untrack(() => {
			if (loaded.content_hash === seededHash) return;
			if (seededHash && draft.dirty && !reseed) return;
			const first = seededHash === '';
			seededHash = loaded.content_hash;
			reseed = false;
			stale = false;
			draft.open({ title: loaded.title, stock: loaded.stock, definition });
			revision = loaded.revision;
			saved = {
				width: loaded.default_width,
				rows: loaded.default_rows,
				description: loaded.description
			};
			stage = 'live';
			if (first) {
				view = { ...view, width: loaded.default_width, rows: loaded.default_rows };
				tab = 'edit';
				draft.status = spots > 1 ? `Changes show in ${spots} spots.` : `Editing ${loaded.title}.`;
			} else {
				draft.status = RELOADED_LINE;
			}
		});
	});

	function retryOpen() {
		void library.refetch();
		if (summary) void detail.refetch();
	}

	function fieldsForSave() {
		const fields = draft.fields();
		const size = editing && saved ? saved : sizeOf();
		return {
			title: fields.title,
			description: saved?.description ?? '',
			stock: fields.stock,
			default_width:
				size.width === 'full' && !allowsFull(fields.stock) ? 'three_quarter' : size.width,
			default_rows: size.rows,
			definition: { kind: 'visual' as const, ...fields.definition }
		};
	}

	/** Saves the card as it stands: new into the library, or an edit over its revision. */
	async function persist(): Promise<{ card: CustomCardDetail; made: boolean }> {
		const fields = fieldsForSave();
		if (!editing) {
			const body: CreateCustomCardRequest = { ...fields, kind: 'visual', source_kind: 'authored' };
			const card =
				scope === 'house' ? await createHouse.mutateAsync(body) : await create.mutateAsync(body);
			// from here on this view edits the card it made, so nothing makes it twice
			editing = card.id;
			madeHere = true;
			kept(card);
			return { card, made: true };
		}
		// an edit names no kind or source: the server refuses fields it does not take
		const changes: UpdateCustomCardRequest = { ...fields, expected_revision: revision };
		const card =
			cardScope === 'house'
				? await updateHouse.mutateAsync({ cardId: editing, body: changes })
				: await update.mutateAsync({ cardId: editing, body: changes });
		kept(card);
		return { card, made: false };
	}

	function kept(card: CustomCardDetail) {
		lastSaved = card;
		seededHash = card.content_hash;
		revision = card.revision;
		saved = {
			width: card.default_width,
			rows: card.default_rows,
			description: card.description
		};
		draft.markSaved();
	}

	function refused(error: unknown, fallback: string): boolean {
		if (error instanceof ApiError && error.status === 409) {
			stale = true;
			return true;
		}
		draft.status = error instanceof ApiError && error.status < 500 ? error.message : fallback;
		return false;
	}

	async function save() {
		if (blockedLine) return;
		try {
			const { card, made } = await persist();
			if (!made) draft.status = spots > 1 ? `Saved. Changes show in ${spots} spots.` : 'Saved.';
			onsaved(card, made);
		} catch (error) {
			refused(error, "Couldn't save the card. Try again.");
		}
	}

	async function openCode() {
		if (ejecting || blockedLine) return;
		ejecting = true;
		try {
			const current = lastSaved ?? detail.data ?? null;
			const studio =
				!editing || draft.dirty || !current ? await persist() : { card: current, made: false };
			const fields = fieldsForSave();
			const html = openAsCode({
				title: fields.title,
				stock: fields.stock,
				width: fields.default_width,
				rows: fields.default_rows,
				definition: draft.fields().definition
			});
			const stock = fields.stock === 'torn' ? 'paper' : fields.stock;
			const body: CreateCustomCardRequest = {
				kind: 'code',
				source_kind: 'ejected',
				title: fields.title,
				description: ejectedDescription(fields.title),
				stock,
				default_width:
					fields.default_width === 'full' && !allowsFull(stock)
						? 'three_quarter'
						: fields.default_width,
				default_rows: fields.default_rows,
				definition: { kind: 'code', html }
			};
			const code =
				studio.card.scope === 'house'
					? await createHouse.mutateAsync(body)
					: await create.mutateAsync(body);
			onejected(code, studio.card, studio.made || madeHere);
		} catch (error) {
			refused(error, madeHere ? EJECT_FAILED_SAVED : EJECT_FAILED);
		} finally {
			ejecting = false;
		}
	}

	async function reloadCard() {
		reseed = true;
		await applyEffects(house ? houseCardsChanged() : cardsChanged(authStore.user?.id));
	}

	$effect(() => {
		bar.label = editing
			? SAVE_CARD
			: effectivePlaceBlocked
				? scope === 'house'
					? 'Save to House cards'
					: 'Save to My cards'
				: scope === 'house'
					? 'Add to house layout'
					: 'Add to Home';
		bar.status = stale
			? STALE_LINE
			: blockedLine
				? blockedLine
				: !editing && effectivePlaceBlocked && stage === 'live'
					? `${effectivePlaceBlocked} It stays in ${scope === 'house' ? 'House cards' : 'My cards'}.`
					: openProblem === 'missing'
						? GONE_LINE
						: openProblem === 'failed'
							? OPEN_FAILED_LINE
							: stage === 'start'
								? START_LINE
								: draft.status;
		bar.disabled =
			stage !== 'live' ||
			Boolean(blockedLine) ||
			saving ||
			ejecting ||
			stale ||
			Boolean(editing && !draft.dirty);
		bar.busy = saving && !ejecting;
		bar.quiet = stage !== 'live';
		bar.reload = stale ? reloadCard : null;
		bar.dirty = stage === 'live' && draft.dirty;
		bar.run = save;
	});

	const stripLine = $derived(
		`${view.phone ? 'Phone' : PROOF_WIDTH_SHORT[view.width]} · ${view.rows} ${view.rows === 1 ? 'row' : 'rows'} · ${view.theme.charAt(0).toUpperCase()}${view.theme.slice(1)}`
	);
	const openCodeAction = $derived(
		codeOn ? { busy: ejecting, blocked: Boolean(blockedLine), run: openCode } : null
	);
</script>

{#snippet plate(strip: boolean, fill: boolean)}
	<StudioPlate
		{draft}
		{data}
		bind:view
		bind:hidden
		bind:hiddenIds
		sizes={caps.sizes ?? []}
		{strip}
		{fill}
		tools={wide.current}
		cardId={activeCardId}
		consoleCardId={activeCardId}
		{cspEnforced}
		isDraft={!editing}
		{runEpoch}
		onpick={() => {
			if (wide.current) {
				tab = 'edit';
				expandedId = draft.selected;
			}
		}}
		oneditcode={(id) => (editingCodeBlockId = id)}
	/>
{/snippet}

{#snippet pane(which: 'add' | StudioTab)}
	{#if which === 'add'}
		<BlockPicker {draft} {codeOn} onadded={() => (pushed = null)} />
	{:else if which === 'edit'}
		{#if wide.current}
			<InspectorTree
				{draft}
				{choices}
				{house}
				{at}
				{hiddenIds}
				canRaiseRows={view.rows < 3}
				{codeOn}
				oneditcode={(id) => (editingCodeBlockId = id)}
				bind:expandedId
			/>
		{:else}
			<EditTab {draft} {choices} {house} oneditcode={(id) => (editingCodeBlockId = id)} />
		{/if}
	{:else}
		<CardTab
			{draft}
			{choices}
			{house}
			full={fullProof}
			sizeLine={placedSize}
			openCode={openCodeAction}
		/>
	{/if}
{/snippet}

{#if stage === 'opening' && openProblem}
	<Card variant="bordered" padding="md">
		{#if openProblem === 'missing'}
			<p class="text-sm font-semibold">This card is gone</p>
			<p class="mt-1 text-sm text-muted">It may have been deleted elsewhere.</p>
		{:else}
			<p class="text-sm font-semibold">Couldn't open this card</p>
			<p class="mt-1 text-sm text-muted">The server didn't answer with it.</p>
			<div class="mt-3">
				<Button variant="outline" size="sm" icon={RotateCw} onclick={retryOpen}>Retry</Button>
			</div>
		{/if}
	</Card>
{:else if stage === 'opening'}
	<div class="dn-studio-opening" aria-busy="true" aria-label="Opening the card"></div>
{:else if stage === 'start'}
	<section class="dn-studio-start" aria-labelledby="studio-start">
		<h3 class="dn-studio-group" id="studio-start">Start from</h3>
		<div class="dn-studio-start__grid">
			{#each templates as { template, start: chosen } (template.id)}
				<TemplateTile
					start={chosen}
					label={template.label}
					line={template.line}
					onpick={() => start(template.build(context), template.label)}
				/>
			{/each}
		</div>
	</section>
{:else if editingCodeBlock}
	<BlockCodeEditor
		{draft}
		block={editingCodeBlock}
		bind:view
		cardId={activeCardId}
		consoleCardId={activeCardId}
		isDraft={!editing}
		{house}
		{cspEnforced}
		{pluginRoutes}
		{namedFeeds}
		onback={() => {
			editingCodeBlockId = null;
			runEpoch += 1;
		}}
	/>
{:else if wide.current}
	<div class="dn-studio-live">
		<div class="dn-studio-live__proof">{@render plate(true, true)}</div>
		<div class="dn-studio-live__pane">
			<Tabs
				tabs={STUDIO_TABS}
				selected={tab}
				onselect={(next) => (tab = next)}
				label="Studio"
				idPrefix="studio"
				look="caps"
				class="dn-studio-tabs"
				panelClass="dn-studio-live__panel"
			>
				<div class="dn-studio-live__body">{@render pane(tab)}</div>
			</Tabs>
		</div>
	</div>
{:else if pushed}
	<div class="dn-studio-pushed">
		<Button variant="caps" size="sm" onclick={() => (pushed = null)}>Back to card</Button>
		{@render pane(pushed)}
	</div>
{:else}
	<div class="dn-studio-phone">
		<div class="dn-studio-phone__proof" class:is-sticky={view.rows === 1}>
			<Button
				variant="caps-link"
				size="xs"
				icon={ChevronDown}
				iconPosition="end"
				aria-expanded={stripOpen}
				onclick={() => (stripOpen = !stripOpen)}
			>
				{stripLine}
			</Button>
			{@render plate(stripOpen, false)}
		</div>
		<StudioSlips {draft} {at} onedit={() => (pushed = 'edit')} />
		<div class="dn-studio-phone__acts">
			<Button variant="primary" size="sm" icon={Plus} onclick={() => (pushed = 'add')}>
				Add block
			</Button>
			<Button variant="outline" size="sm" icon={Settings2} onclick={() => (pushed = 'settings')}>
				Card settings
			</Button>
		</div>
	</div>
{/if}
