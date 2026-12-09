<!--
	The Jam's guest link, for its host: a QR code that joins at once, the link
	and its 6-digit code to pass on, the guests who joined, each with Remove,
	and New link and Turn off. Guests suggest songs from a page of their own
	and never listen.
-->
<script lang="ts">
	import { Copy, QrCode, RefreshCw, Share2, X } from 'lucide-svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { withBasePath } from '$lib/utils/basePath';
	import { copyLink, hasShareSheet, sendLink } from '$lib/features/profile/queries/shares.svelte';
	import { jamSession } from '$lib/features/player/state/jamSession.svelte';
	import GuestQr from '$lib/features/jam/components/GuestQr.svelte';
	import {
		createEndGuestLinkMutation,
		createMakeGuestLinkMutation,
		createRemoveGuestMutation,
		getJamGuestLinkQuery,
		type GuestLink
	} from '$lib/features/jam/queries/jam.svelte';

	interface Props {
		open: boolean;
	}

	let { open = $bindable() }: Props = $props();

	const jamId = $derived(jamSession.view?.id ?? null);
	const link = getJamGuestLinkQuery(
		() => jamId,
		() => open
	);
	const make = createMakeGuestLinkMutation();
	const end = createEndGuestLinkMutation();
	const remove = createRemoveGuestMutation();

	let confirming = $state(false);
	let replacing = $state(false);

	/** The whole link: the server's stated address, else this page's. */
	function urlOf(guestLink: GuestLink): string {
		return guestLink.url ?? `${window.location.origin}${withBasePath(guestLink.path)}`;
	}

	function until(ms: number): string {
		return new Date(ms).toLocaleString([], {
			weekday: 'short',
			hour: 'numeric',
			minute: '2-digit'
		});
	}

	function ask(newLink: boolean) {
		replacing = newLink;
		confirming = true;
	}

	async function confirmed() {
		if (!jamId) return;
		try {
			if (replacing) await make.mutateAsync(jamId);
			else await end.mutateAsync(jamId);
		} catch {
			toastStore.notify(
				replacing ? "Couldn't make a new link" : "Couldn't turn the link off",
				'error'
			);
		}
		confirming = false;
	}
</script>

<Modal bind:open title="Guest link" icon={QrCode} size="md" closeButton>
	<QueryBoundary query={link} what="the guest link">
		{#snippet children(state)}
			{#if !state.link}
				<p class="text-sm text-muted">
					People without an account can suggest songs to this Jam through a guest link and a 6-digit
					code. They never listen, and see nothing else on the server. A link lasts a day at most.
				</p>
				{#if !state.can_share}
					<p class="mt-3 text-sm text-warning">
						Share links are off, or only admins and trusted users who may download can make one.
					</p>
				{/if}
			{:else}
				{@const url = urlOf(state.link)}
				<div class="flex flex-col items-center gap-3 text-center">
					{#if state.link.locked}
						<p role="alert" class="text-sm text-warning">
							Ten wrong codes locked this link to new guests. Make a new one.
						</p>
					{/if}
					<GuestQr text="{url}#code={state.link.code}" label="QR code that joins this Jam" />
					<p class="text-sm text-muted">
						Code <span class="ml-2 font-mono text-3xl tracking-[0.3em] text-title">
							{state.link.code}
						</span>
					</p>
					<p class="text-xs text-muted">
						Scanning joins at once; the link alone asks for the code. Lasts until {until(
							state.link.expires_at
						)}.
					</p>
					<div class="flex flex-wrap justify-center gap-2">
						<Button size="sm" icon={Copy} onclick={() => void copyLink(url)}>Copy link</Button>
						{#if hasShareSheet()}
							<Button
								size="sm"
								icon={Share2}
								onclick={() => void sendLink(url, jamSession.view?.name ?? 'Jam')}
							>
								Share
							</Button>
						{/if}
					</div>
				</div>
				<fieldset class="mt-4 flex flex-col gap-2">
					<legend
						class="mb-2 font-mono text-xs font-semibold tracking-[0.16em] text-muted uppercase"
					>
						Guests
					</legend>
					{#each state.link.guests as guest (guest.id)}
						<div class="flex items-center gap-3 text-sm font-medium">
							<span class="min-w-0 flex-1 truncate">{guest.name}</span>
							<IconButton
								size="xs"
								icon={X}
								label="Remove {guest.name}"
								disabled={remove.isPending}
								onclick={() => jamId && remove.mutate({ jamId, guestId: guest.id })}
							/>
						</div>
					{:else}
						<p class="text-sm text-muted">No one has joined yet.</p>
					{/each}
				</fieldset>
			{/if}
		{/snippet}
	</QueryBoundary>

	{#snippet actions()}
		{#if link.data?.link}
			<Button variant="danger-ghost" size="sm" onclick={() => ask(false)}>Turn off</Button>
			<Button size="sm" icon={RefreshCw} onclick={() => ask(true)}>New link</Button>
		{:else}
			<Button
				variant="primary"
				size="sm"
				loading={make.isPending}
				disabled={!link.data?.can_share}
				onclick={() => jamId && make.mutate(jamId)}
			>
				Make a guest link
			</Button>
		{/if}
	{/snippet}
</Modal>

<ConfirmDialog
	bind:open={confirming}
	title={replacing ? 'Make a new guest link?' : 'Turn the guest link off?'}
	message="Everyone who joined through it is cut off. Their songs you let in stay; the ones still awaiting your OK go."
	confirmLabel={replacing ? 'New link' : 'Turn off'}
	tone="warning"
	pending={make.isPending || end.isPending}
	onconfirm={confirmed}
/>
