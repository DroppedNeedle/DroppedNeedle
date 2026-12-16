<!--
	The host's Guest link sheet: make the link, show its QR code and 6-digit code,
	let guests in from the door, remove guests, pick a new code, or turn it off.
	Guests come from the Jam's own copy; the link and code are fetched only while
	this sheet is open and never stored in the browser's persisted cache.
-->
<script lang="ts">
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import { Copy, Share2, TriangleAlert, X } from 'lucide-svelte';
	import { ApiError } from '$lib/api/errors';
	import {
		copyLink,
		hasShareSheet,
		sendLink,
		shareUrl
	} from '$lib/features/profile/queries/shares.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import {
		closeGuestLink,
		createCloseGuestLinkMutation,
		createJamMutation,
		createOpenGuestLinkMutation,
		getJamGuestLinkQuery,
		guestStamp,
		letGuestIn,
		removeFromJam
	} from '../queries/jam.svelte';
	import type { Jam } from '../state/copy';
	import GuestQr from './GuestQr.svelte';

	interface Props {
		open: boolean;
		jam: Jam;
		canShare: boolean;
	}

	let { open = $bindable(), jam, canShare }: Props = $props();

	const stamp = $derived(guestStamp(jam));
	const query = getJamGuestLinkQuery(
		() => open && canShare,
		() => stamp
	);

	const atDoor = $derived(
		jam.people.filter((person) => !person.user_id && person.state === 'waiting')
	);
	const joinedGuests = $derived(
		jam.people.filter((person) => !person.user_id && person.state === 'joined')
	);
	const totalGuests = $derived(atDoor.length + joinedGuests.length);

	const denied = $derived(query.error instanceof ApiError && query.error.status === 403);
	const allowed = $derived(canShare && !denied);
	const link = $derived(allowed ? (query.data?.link ?? null) : null);
	const showActive = $derived(Boolean(link) || !allowed);
	const fullUrl = $derived(link ? shareUrl(link) : '');
	const qrText = $derived(link ? `${fullUrl}#code=${link.code}` : '');
	const codeDigits = $derived(link ? `${link.code.slice(0, 3)} ${link.code.slice(3)}` : '');
	const networkOnly = $derived(Boolean(link && !link.url && window.location.protocol !== 'https:'));
	const canCopy = $derived(
		typeof navigator !== 'undefined' &&
			typeof navigator.clipboard?.writeText === 'function' &&
			window.isSecureContext
	);
	const shareSheet = $derived(hasShareSheet());

	let confirmOff = $state(false);

	const openLink = createOpenGuestLinkMutation(() => stamp);
	const turnOff = createCloseGuestLinkMutation(() => {
		if (!allowed) open = false;
	});
	const letIn = createJamMutation(letGuestIn, "Couldn't let them in");
	const remove = createJamMutation(removeFromJam, "Couldn't remove them");

	const confirmTurnOff = () =>
		closeGuestLink().then(
			() => {
				if (!allowed) open = false;
			},
			() => {
				throw new Error("Couldn't turn off the guest link");
			}
		);
</script>

<svelte:window
	onfocus={() => {
		if (open && allowed && !query.isFetching) void query.refetch();
	}}
/>

{#snippet beforeActions()}
	<Button variant="ghost" onclick={() => (open = false)}>Cancel</Button>
	<Button variant="primary" loading={openLink.isPending} onclick={() => openLink.mutate()}>
		Make link
	</Button>
{/snippet}

{#snippet activeActions()}
	<div class="flex w-full items-center gap-2">
		{#if allowed}
			<Button
				variant="ghost"
				class="-ml-3"
				loading={openLink.isPending}
				onclick={() => openLink.mutate()}
			>
				New code
			</Button>
			<span class="min-w-0 flex-1 text-sm leading-tight text-muted">Current guests stay in</span>
		{:else}
			<span class="flex-1"></span>
		{/if}
		<Button
			variant="danger-ghost"
			class="-mr-3"
			loading={turnOff.isPending}
			onclick={() => (totalGuests > 0 ? (confirmOff = true) : turnOff.mutate())}
		>
			Turn off
		</Button>
	</div>
{/snippet}

{#snippet doorRows()}
	{#each atDoor as person, idx (person.id)}
		<div
			class="mb-3 flex min-h-12 items-center gap-2 rounded-box border border-edge bg-base-300 py-1 pr-1 pl-3"
		>
			<span class="flex min-w-0 flex-1 items-baseline text-sm font-semibold">
				<span class="truncate">{person.name}</span><span class="shrink-0">
					&nbsp;is at the door
				</span>
			</span>
			<Button
				variant={idx === 0 ? 'primary' : 'neutral'}
				size="sm"
				class="max-md:min-h-11"
				disabled={letIn.isPending || remove.isPending}
				onclick={() => letIn.mutate(person.id)}
			>
				Let in
			</Button>
			<IconButton
				size="sm"
				icon={X}
				label="Turn {person.name} away"
				class="max-md:size-11"
				disabled={letIn.isPending || remove.isPending}
				onclick={() => remove.mutate(person.id)}
			/>
		</div>
	{/each}
{/snippet}

{#snippet guestList()}
	<div class={allowed || atDoor.length > 0 ? 'mt-4 border-t border-line pt-3' : ''}>
		<h3
			class="flex items-center gap-2 font-mono text-[0.6875rem] font-bold tracking-[0.2em] uppercase text-muted"
		>
			Guests<span class="tracking-normal tabular-nums text-base-content">
				{joinedGuests.length}
			</span>
		</h3>
		{#if joinedGuests.length > 0}
			<ul class="mt-1">
				{#each joinedGuests as guest (guest.id)}
					<li class="flex min-h-9 items-center gap-2 text-sm font-medium max-md:min-h-11">
						<span class="min-w-0 flex-1 truncate">{guest.name}</span>
						<IconButton
							size="xs"
							icon={X}
							label="Remove {guest.name}"
							class="max-md:size-11"
							disabled={remove.isPending}
							onclick={() => remove.mutate(guest.id)}
						/>
					</li>
				{/each}
			</ul>
			<p class="text-sm text-muted">Removing someone makes a new code.</p>
		{:else}
			<p class="mt-1 text-sm text-muted">No guests yet.</p>
		{/if}
	</div>
{/snippet}

<Modal
	bind:open
	title="Guest link"
	closeButton={showActive || query.isError}
	actions={showActive ? activeActions : allowed && query.isSuccess ? beforeActions : undefined}
>
	{#if !allowed}
		{@render doorRows()}
		{@render guestList()}
	{:else}
		<QueryBoundary {query} what="the guest link">
			{#snippet loading()}
				<div class="flex flex-col gap-3 py-2" role="status" aria-label="Loading guest link">
					<span class="skeleton h-4 w-3/4"></span>
					<span class="skeleton h-4 w-1/2"></span>
				</div>
			{/snippet}
			{#snippet children(door)}
				{#if !door.link}
					<p class="text-muted">
						People without an account can suggest songs. They can see the queue and search every
						title and artist.
					</p>
				{:else}
					{@render doorRows()}
					<div class="flex items-center gap-5 max-md:flex-col max-md:gap-3">
						<GuestQr text={qrText} />
						<div class="flex min-w-0 flex-1 flex-col gap-3 max-md:w-full max-md:items-center">
							<p class="code-digits">{codeDigits}</p>
							{#if canCopy}
								<div class="flex gap-2">
									<Button
										variant="outline"
										size="sm"
										icon={Copy}
										class="max-md:min-h-11"
										onclick={() => void copyLink(fullUrl)}
									>
										Copy link
									</Button>
									{#if shareSheet}
										<Button
											variant="outline"
											size="sm"
											icon={Share2}
											class="max-md:min-h-11"
											onclick={() => void sendLink(fullUrl, jam.name)}
										>
											Share
										</Button>
									{/if}
								</div>
							{:else}
								<code
									class="w-full break-all select-all rounded-field border border-line bg-base-100 px-2.5 py-1.5 font-mono text-xs"
								>
									{fullUrl}
								</code>
							{/if}
							<p class="text-sm text-muted">Works until the Jam ends.</p>
						</div>
					</div>
					{#if door.link.guests_wait}
						<p class="mt-3 text-sm text-muted">
							After many wrong codes, guests wait for your OK. New code ends that.
						</p>
					{/if}
					{#if networkOnly}
						<div
							class="mt-4 flex items-start gap-2 rounded-box border border-warning/55 px-3 py-2 text-sm"
						>
							<TriangleAlert class="mt-0.5 size-4 shrink-0 text-warning" aria-hidden="true" />
							<p>
								This link only works on your network.
								{#if authStore.isAdmin}Set a public address in
									<a
										href={settingsHref('public-address')}
										class="underline underline-offset-2"
										onclick={() => (open = false)}
									>
										Settings
									</a>.{/if}
							</p>
						</div>
					{/if}
					{@render guestList()}
				{/if}
			{/snippet}
		</QueryBoundary>
	{/if}
</Modal>

<ConfirmDialog
	bind:open={confirmOff}
	tone="danger"
	title="Turn off the guest link?"
	message="{totalGuests} {totalGuests === 1
		? 'guest leaves, and their waiting songs go.'
		: 'guests leave, and their waiting songs go.'}"
	confirmLabel="Turn off"
	onconfirm={confirmTurnOff}
/>

<style>
	.code-digits {
		font-family: var(--font-mono);
		font-size: 2rem;
		font-weight: 600;
		line-height: 1;
		letter-spacing: 0.04em;
		font-variant-numeric: tabular-nums;
		white-space: nowrap;
	}
</style>
