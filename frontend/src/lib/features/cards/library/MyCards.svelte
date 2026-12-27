<!--
	The card library in the Add widgets sheet. On a person's own Home: My
	cards (their own, up to 20) with Place, Edit, Export and Delete, and
	From the house (the admins' house cards, to place). While an admin
	arranges the house layout: House cards (the copies everyone sees) and
	Your cards (placing one makes a house copy). Taking a card off Home
	keeps it here; Delete removes it and every spot of it, after saying how
	many. A Code card the policy leaves out says so on its row and cannot
	be placed; neither can a fifth Code card on one board. Studio cards run
	no code: anyone may make, place and edit their own.
-->
<script lang="ts">
	import { ApiError, SessionExpiredError, splitErrorRef, withErrorRef } from '$lib/api/errors';
	import { safeErrorMessage, toastStore } from '$lib/stores/toast';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import {
		createDeleteCardMutation,
		createDeleteHouseCardMutation,
		getMyCardsQuery,
		type CodeCardsPolicy,
		type CustomCardSummary
	} from '../queries/cards.svelte';
	import MyCardRow from './MyCardRow.svelte';
	import { deleteTitle, libraryLede } from './copy';
	import { copyCardFile, downloadCardFile } from './exportCard';

	interface Props {
		/** Arranging the house layout. */
		house: boolean;
		isAdmin: boolean;
		codeCards: { policy: CodeCardsPolicy; canAuthor: boolean };
		/** Spots this board gives the card. */
		spotsOf: (cardId: string) => number;
		/** Code card spots on this board. */
		codeSpots: number;
		/** Why the board takes no more widgets at all, or nothing. */
		boardFull: string;
		/** House cards already on the house layout a member may place on their own Home. */
		houseCardIds: ReadonlySet<string>;
		/** A house copy is being made: no Place until it lands. */
		placing?: boolean;
		onplace: (card: CustomCardSummary) => void;
		onedit: (card: CustomCardSummary) => void;
		/** A card was deleted; its spots on this board go with it. */
		ondeleted: (card: CustomCardSummary) => void;
	}

	let {
		house,
		isAdmin,
		codeCards,
		spotsOf,
		codeSpots,
		boardFull,
		houseCardIds,
		placing = false,
		onplace,
		onedit,
		ondeleted
	}: Props = $props();

	const library = getMyCardsQuery(() => 'all');
	const removePersonal = createDeleteCardMutation();
	const removeHouse = createDeleteHouseCardMutation();
	let deleting = $state<CustomCardSummary | null>(null);

	const placedWord = $derived(house ? 'On the house layout' : 'On Home');
	const houseFull = $derived.by(() => {
		const answer = library.data;
		if (!answer) return false;
		return answer.items.filter((card) => card.scope === 'house').length >= answer.limits.max_house;
	});

	const runsCode = (card: CustomCardSummary) =>
		card.kind === 'code' || card.capabilities.has_custom_code === true;

	/** Why a Code card (or Studio card with custom code) does not run for this viewer here. */
	function offLine(card: CustomCardSummary): string {
		if (!runsCode(card)) return '';
		if (codeCards.policy === 'off') return 'Code cards are off';
		if (codeCards.policy === 'admins_only' && !isAdmin && card.scope === 'personal') {
			return 'Admin-only here';
		}
		return '';
	}

	function placeBlocked(card: CustomCardSummary): string {
		const off = offLine(card);
		if (off) return `${off}.`;
		if (boardFull) return boardFull;
		if (house && card.capabilities.uses_personal_sources) {
			return 'Personal smart lists stay on your own Home.';
		}
		if (runsCode(card) && codeSpots >= 4) {
			return `4 of 4 code cards on ${house ? 'the house layout' : 'this Home'}. Take one off first.`;
		}
		if (house && card.scope === 'personal' && houseFull) {
			return 'The house holds all the cards it can. Delete one to place another.';
		}
		// a house card that runs code needs code permission or presence on the house layout
		if (runsCode(card) && card.scope === 'house' && !house && !isAdmin) {
			const allowed = codeCards.policy === 'all_users' || houseCardIds.has(card.id);
			if (!allowed) return 'Only an admin can place this one.';
		}
		return '';
	}

	/** A pure Studio card runs no code; one with custom code follows the code card policy. */
	function canEdit(card: CustomCardSummary): boolean {
		const code = runsCode(card);
		if (code && codeCards.policy === 'off') return false;
		if (card.scope === 'house') return house && isAdmin;
		return !code || codeCards.canAuthor;
	}

	async function exportFile(card: CustomCardSummary) {
		try {
			const name = await downloadCardFile(card.id);
			toastStore.show({
				message: `Saved ${name}`,
				type: 'success',
				duration: 6000,
				action: { label: 'Copy to clipboard', run: () => copyFile(card) }
			});
		} catch (error) {
			toastStore.fromError(error, "Couldn't export the card. Try again.");
		}
	}

	async function copyFile(card: CustomCardSummary) {
		const copied = await copyCardFile(card.id).catch(() => false);
		toastStore.show(
			copied
				? { message: `${card.title} copied`, type: 'success' }
				: { message: "Couldn't reach the clipboard. Open the saved file instead.", type: 'error' }
		);
	}

	const deleteLine = $derived.by(() => {
		const card = deleting;
		if (!card) return '';
		if (card.scope === 'house') {
			const homes = card.placed_member_homes ?? 0;
			return `It comes off the house layout and ${homes} ${homes === 1 ? "person's Home" : "people's Homes"}. Export it first to keep a copy.`;
		}
		const spots = spotsOf(card.id);
		const where = spots
			? `It comes off Home in ${spots} ${spots === 1 ? 'spot' : 'spots'}, and its saved notes go with it.`
			: 'Its saved notes go with it.';
		return `${where} Export it first to keep a copy.`;
	});

	async function confirmDelete() {
		const card = deleting;
		if (!card) return;
		try {
			if (card.scope === 'house') await removeHouse.mutateAsync(card.id);
			else await removePersonal.mutateAsync(card.id);
			ondeleted(card);
			toastStore.show({ message: `${card.title} deleted`, type: 'success' });
		} catch (error) {
			if (error instanceof SessionExpiredError) {
				deleting = null;
				return;
			}
			const fallback = `Couldn't delete ${card.title}. Try again.`;
			const base = safeErrorMessage(error, fallback);
			const message =
				error instanceof ApiError && error.errorRef && !splitErrorRef(base).ref
					? withErrorRef(base, error.errorRef)
					: base;
			toastStore.fromError(error, fallback);
			throw new Error(message, { cause: error });
		}
	}
</script>

{#snippet rows(cards: CustomCardSummary[], placeOnly: boolean)}
	{#each cards as card (card.id)}
		<MyCardRow
			{card}
			spots={spotsOf(card.id)}
			{placedWord}
			placeBlocked={placing ? 'Making the house copy.' : placeBlocked(card)}
			off={offLine(card)}
			canEdit={!placeOnly && canEdit(card)}
			canDelete={!placeOnly && (card.scope === 'personal' || (house && isAdmin))}
			canExport={!placeOnly}
			onplace={() => onplace(card)}
			onedit={() => onedit(card)}
			onexport={() => void exportFile(card)}
			ondelete={() => (deleting = card)}
		/>
	{/each}
{/snippet}

<QueryBoundary query={library} what="your cards">
	{#snippet children(answer)}
		{@const mine = answer.items.filter((card) => card.scope === 'personal')}
		{@const shared = answer.items.filter((card) => card.scope === 'house')}
		{@const limits = answer.limits}
		{#if house}
			<section class="dn-my-cards" aria-labelledby="dn-house-cards">
				<h3 class="dn-my-cards__head text-sm font-semibold" id="dn-house-cards">
					House cards
					<span class="dn-my-cards__count">{shared.length} of {limits.max_house}</span>
				</h3>
				<p class="dn-my-cards__lede">
					Everyone sees these. Taking one off the house layout keeps it here.
				</p>
				{#if shared.length >= limits.max_house}
					<p class="dn-my-cards__lede" role="status">
						{limits.max_house} of {limits.max_house} house cards. Delete one to place another.
					</p>
				{/if}
				{#if shared.length}
					{@render rows(shared, false)}
				{:else}
					<p class="dn-my-cards__lede">No house cards yet. Place one of yours below.</p>
				{/if}
			</section>
		{/if}
		<section class="dn-my-cards" aria-labelledby="dn-my-cards">
			<h3 class="dn-my-cards__head text-sm font-semibold" id="dn-my-cards">
				{house ? 'Your cards' : 'My cards'}
				<span class="dn-my-cards__count">{mine.length} of {limits.max_personal}</span>
			</h3>
			<p class="dn-my-cards__lede">
				{libraryLede(house)}
			</p>
			{#if mine.length >= limits.max_personal}
				<p class="dn-my-cards__lede" role="status">
					{limits.max_personal} of {limits.max_personal} cards. Delete one to make another.
				</p>
			{/if}
			{#if mine.length}
				{@render rows(mine, false)}
			{:else}
				<p class="dn-my-cards__lede">No cards yet. Make one above.</p>
			{/if}
		</section>
		{#if !house && shared.length}
			<section class="dn-my-cards" aria-labelledby="dn-from-house">
				<h3 class="dn-my-cards__head text-sm font-semibold" id="dn-from-house">From the house</h3>
				{@render rows(shared, true)}
			</section>
		{/if}
	{/snippet}
</QueryBoundary>

<ConfirmDialog
	bind:open={
		() => deleting !== null,
		(shown: boolean) => {
			if (!shown) deleting = null;
		}
	}
	title={deleteTitle(deleting?.title)}
	message={deleteLine}
	confirmLabel="Delete card"
	tone="danger"
	pending={removePersonal.isPending || removeHouse.isPending}
	onconfirm={confirmDelete}
/>

<style>
	.dn-my-cards {
		display: grid;
		gap: 0.25rem;
	}
	.dn-my-cards__head {
		display: flex;
		align-items: baseline;
		gap: 0.5rem;
	}
	.dn-my-cards__count {
		font-family: var(--font-mono);
		font-size: 0.75rem;
		font-weight: 600;
		font-variant-numeric: tabular-nums;
		letter-spacing: 0.1em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
	.dn-my-cards__lede {
		margin: 0 0 0.25rem;
		font-size: 0.8125rem;
		color: var(--dn-muted);
	}
</style>
