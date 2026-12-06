<!--
	Import a card, pushed into the Add widgets sheet: a `.dncard.html` or
	`.dncard.json` file dropped or chosen, or a paste (Ctrl+V anywhere here,
	or Paste). A Code card goes to Review this card first, where it runs
	sandboxed beside its receipt; where code cards are admin-only or off it
	is refused before review. A Studio card is drawn with this library's
	music, its artist sources bound again by the names they had. Keep in My
	cards saves it to the library, unplaced.
-->
<script lang="ts">
	import { ClipboardPaste } from 'lucide-svelte';
	import { onDestroy } from 'svelte';
	import { ApiError } from '$lib/api/errors';
	import Button from '$lib/ui/Button.svelte';
	import { cardConsole } from '../console/log.svelte';
	import PasteZone from '../make/PasteZone.svelte';
	import { readClipboard } from '../make/clipboard';
	import { extractCardHtml } from '../make/paste';
	import type { SheetBar } from '../state/sheetBar.svelte';
	import {
		createImportCardMutation,
		type CodeCardsPolicy,
		type CustomCardDetail
	} from '../queries/cards.svelte';
	import { parseCodeCardManifest } from '../runtime/manifest';
	import { executeCardRead } from '../bridge/reads';
	import { createStudioChoices } from '../studio/choices.svelte';
	import { createVisualData } from '../visual/data.svelte';
	import {
		hasCustomCode,
		needsBinding,
		parsePortableCard,
		sourceById,
		type PortableVisualCard
	} from '../visual/document';
	import ReviewCard from './ReviewCard.svelte';
	import ReviewStudioCard, { type Binding } from './ReviewStudioCard.svelte';
	import {
		CARD_FILES,
		IMPORT_CUSTOM_ADMIN_ONLY,
		IMPORT_CUSTOM_OFF,
		IMPORT_HINT,
		PASTED_NAME
	} from './copy';
	import type { SkillNamedFeed } from '../make/agentSkill';
	import type { CardRouteState } from '../state/sources';

	interface Props {
		bar: SheetBar;
		isAdmin: boolean;
		codeCards: { policy: CodeCardsPolicy; canAuthor: boolean };
		/** The page's content-security policy is on; without it the review does not run the card. */
		cspEnforced: boolean;
		/** Plugin routes offered to cards, as this viewer sees them. */
		pluginRoutes: readonly CardRouteState[];
		/** Named feeds this viewer may read. */
		namedFeeds: readonly SkillNamedFeed[];
		onkept: (card: CustomCardDetail) => void;
	}

	let { bar, isAdmin, codeCards, cspEnforced, pluginRoutes, namedFeeds, onkept }: Props = $props();

	const reviewId = `review-${Date.now().toString(36)}`;
	const importing = createImportCardMutation();
	let review = $state<{ html: string; filename: string } | null>(null);
	let studio = $state<{ card: PortableVisualCard; filename: string; bindings: Binding[] } | null>(
		null
	);
	let status = $state(IMPORT_HINT);
	const parsed = $derived(review ? parseCodeCardManifest(review.html) : null);
	const studioData = createVisualData(
		() => studio?.card.definition.sources ?? [],
		() => studio !== null
	);
	const choices = createStudioChoices(() => studio !== null);

	/** The library's artist or smart playlist with exactly this name, if one. */
	async function byName(need: Binding['need'], name: string | null) {
		if (!name) return null;
		const wanted = name.trim().toLowerCase();
		try {
			if (need === 'artist') {
				const page = (await executeCardRead('library.artists', { q: name, limit: 24 })) as {
					items?: { id: string; name: string }[];
				};
				return page.items?.find((artist) => artist.name.trim().toLowerCase() === wanted) ?? null;
			}
			if (need === 'smart_playlist') {
				const lists = (await executeCardRead('smart_playlists.list', {})) as
					{ id: string; name: string }[] | undefined;
				return (
					(Array.isArray(lists) ? lists : []).find(
						(list) => list.name.trim().toLowerCase() === wanted
					) ?? null
				);
			}
		} catch {
			return null;
		}
		return null;
	}

	function bind(sourceId: string, id: string, name: string) {
		if (!studio) return;
		const source = sourceById(studio.card.definition, sourceId);
		const binding = studio.bindings.find((each) => each.sourceId === sourceId);
		if (!source || !binding) return;
		const key = binding.need === 'artist' ? 'artist_id' : 'playlist_id';
		const params = { ...(source.params ?? {}) };
		if (id) params[key] = id;
		else delete params[key];
		source.params = params;
		if (id && name) source.label = name;
		binding.id = id;
		binding.name = name;
	}

	async function takeStudio(text: string, filename: string) {
		const found = parsePortableCard(text);
		if (!found.ok) {
			status = found.message;
			return;
		}
		if (hasCustomCode(found.card.definition) && !codeCards.canAuthor) {
			status = codeCards.policy === 'off' ? IMPORT_CUSTOM_OFF : IMPORT_CUSTOM_ADMIN_ONLY;
			return;
		}
		const bindings: Binding[] = found.card.definition.sources.flatMap((source) => {
			// a plain playlist source draws nothing on a Studio card, so it asks for no pick
			const need = needsBinding(source);
			return need === 'artist' || need === 'smart_playlist'
				? [{ sourceId: source.id, need, was: source.label ?? null, id: '', name: '' }]
				: [];
		});
		studio = { card: found.card, filename, bindings };
		status = '';
		const matched = await Promise.all(
			bindings.map(async (binding) => ({ binding, match: await byName(binding.need, binding.was) }))
		);
		for (const { binding, match } of matched) {
			if (match) bind(binding.sourceId, match.id, match.name);
		}
		const open = matched.filter(({ match }) => !match).length;
		status =
			bindings.length === 0
				? ''
				: open === 0
					? 'Matched its sources to your library.'
					: `Pick ${open === 1 ? 'an artist or list' : 'artists or lists'} for it, or keep it and pick later.`;
	}

	function take(text: string, filename: string) {
		if (text.trim().startsWith('{')) {
			void takeStudio(text, filename);
			return;
		}
		if (!codeCards.canAuthor) {
			status =
				codeCards.policy === 'off' ? 'Code cards are off.' : 'Code cards are admin-only here.';
			return;
		}
		const found = extractCardHtml(text);
		if (!found.ok) {
			status = found.message;
			return;
		}
		status = '';
		review = { html: found.html, filename };
	}

	async function paste() {
		const text = await readClipboard();
		if (text === null) {
			status = 'Press Ctrl+V or Cmd+V to paste here.';
			return;
		}
		take(text, PASTED_NAME);
	}

	async function keep() {
		const content = studio ? JSON.stringify(studio.card) : review?.html;
		if (!content) return;
		try {
			onkept(await importing.mutateAsync({ content }));
		} catch (error) {
			status =
				error instanceof ApiError && error.status < 500
					? error.message
					: "Couldn't keep the card. Try again.";
		}
	}

	$effect(() => {
		bar.label = 'Keep in My cards';
		bar.quiet = review === null && studio === null;
		bar.disabled = studio
			? importing.isPending
			: review === null || !parsed?.ok || importing.isPending;
		bar.busy = importing.isPending;
		// a refused keep says why on the bar, whatever stage the import is at
		bar.status = review && parsed && !parsed.ok ? parsed.message : status;
		bar.reload = null;
		bar.run = keep;
	});

	onDestroy(() => cardConsole.clearPrefix(reviewId));
</script>

<svelte:window
	onpaste={(event) => {
		if (review || studio) return;
		const text = event.clipboardData?.getData('text/plain');
		if (!text) return;
		event.preventDefault();
		take(text, PASTED_NAME);
	}}
/>

{#if studio}
	<ReviewStudioCard
		card={studio.card}
		filename={studio.filename}
		bindings={studio.bindings}
		data={studioData}
		smartLists={choices.smartLists}
		consoleCardId={reviewId}
		{cspEnforced}
		{isAdmin}
		{pluginRoutes}
		{namedFeeds}
		onbind={bind}
	/>
{:else if review && parsed}
	<ReviewCard
		html={review.html}
		filename={review.filename}
		{parsed}
		{isAdmin}
		{reviewId}
		{cspEnforced}
		{pluginRoutes}
		{namedFeeds}
	/>
{:else}
	<div class="dn-import">
		<h3 class="text-base font-semibold">Import a card</h3>
		<p class="dn-import__line">A card someone shared, or one you exported.</p>
		<p class="dn-import__line">{CARD_FILES}</p>
		<PasteZone
			accept=".html,.htm,.json,text/html,application/json"
			label="Drop a card file here, or choose one"
			ontext={take}
			onrefuse={(message) => (status = message)}
		/>
		<div>
			<Button variant="outline" icon={ClipboardPaste} onclick={() => void paste()}>Paste</Button>
		</div>
	</div>
{/if}

<style>
	.dn-import {
		display: grid;
		gap: 0.75rem;
		max-width: 36rem;
	}
	.dn-import__line {
		margin: 0;
		font-size: 0.875rem;
		color: var(--dn-muted);
	}
</style>
