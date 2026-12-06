<!--
	Import a card, pushed into the Add widgets sheet: a `.dncard.html` file
	dropped or chosen, or a paste (Ctrl+V anywhere here, or Paste). A Code
	card goes to Review this card first, where it runs sandboxed beside its
	receipt; Keep in My cards saves it to the library, unplaced. Where code
	cards are admin-only or off, a Code card is refused before review.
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
	import ReviewCard from './ReviewCard.svelte';
	import { ONLY_CODE_FILES, PASTED_NAME } from './copy';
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
	let status = $state('Drop or choose a .dncard.html file, or paste one.');
	const parsed = $derived(review ? parseCodeCardManifest(review.html) : null);

	function take(text: string, filename: string) {
		if (text.trim().startsWith('{')) {
			status = ONLY_CODE_FILES;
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
		if (!review) return;
		try {
			onkept(await importing.mutateAsync({ content: review.html }));
		} catch (error) {
			status =
				error instanceof ApiError && error.status < 500
					? error.message
					: "Couldn't keep the card. Try again.";
		}
	}

	$effect(() => {
		bar.label = 'Keep in My cards';
		bar.quiet = review === null;
		bar.disabled = review === null || !parsed?.ok || importing.isPending;
		bar.busy = importing.isPending;
		// a refused keep says why on the bar, whatever stage the import is at
		bar.status = review && parsed && !parsed.ok ? parsed.message : status;
		bar.reload = null;
		bar.run = keep;
	});

	onDestroy(() => cardConsole.clear(reviewId));
</script>

<svelte:window
	onpaste={(event) => {
		if (review) return;
		const text = event.clipboardData?.getData('text/plain');
		if (!text) return;
		event.preventDefault();
		take(text, PASTED_NAME);
	}}
/>

{#if review && parsed}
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
		<p class="dn-import__line">A Code card someone shared, or one you exported.</p>
		<PasteZone ontext={take} onrefuse={(message) => (status = message)} />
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
