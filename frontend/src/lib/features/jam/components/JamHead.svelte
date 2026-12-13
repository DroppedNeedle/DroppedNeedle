<!--
	The top of the panel: the Jam's name, one line on what it does, who is in
	it, and what the person can do with it. Pressing the names opens the
	people. The host invites, sets it up and ends it here; a member leaves.
	`bring` offers the host to play it on this page.
-->
<script lang="ts">
	import type { Component } from 'svelte';
	import { LogOut, QrCode, Settings, UserPlus, X } from 'lucide-svelte';
	import { getMySharesQuery } from '$lib/features/profile/queries/shares.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { createJamMutation, hosts, leaveJam } from '../queries/jam.svelte';
	import type { Jam, JamPerson } from '../state/copy';
	import { jamHost } from '../state/jamHost.svelte';
	import { nameOf } from '../state/jamItems';
	import JamPeople from './JamPeople.svelte';
	import JamSettings from './JamSettings.svelte';

	interface Props {
		jam: Jam;
		status: string;
		bring: boolean;
		appNote?: boolean;
		onclose?: () => void;
	}

	let { jam, status, bring, appNote = false, onclose }: Props = $props();

	const hosting = $derived(hosts(jam));
	const shares = getMySharesQuery(() => hosting && authStore.isTrusted);
	const canShare = $derived(shares.data?.can_share === true);
	const hasGuests = $derived(jam.people.some((person) => !person.user_id));
	const showGuestLink = $derived(canShare || hasGuests);
	let people = $state(false);
	let settings = $state(false);
	let guestSheet = $state(false);
	let GuestLink = $state<Component<{ open: boolean; jam: Jam; canShare: boolean }> | null>(null);
	let ending = $state(false);

	async function openGuests(): Promise<void> {
		guestSheet = true;
		GuestLink ??= (await import('./GuestLink.svelte')).default;
	}

	// Two lines of names at most, then how many more: fewer fit on a phone.
	const ALL = 7;
	const WIDE = 8;
	const NARROW = 6;
	const some = $derived(jam.people.length > ALL);
	const shown = $derived(some ? jam.people.slice(0, WIDE) : jam.people);

	const leave = createJamMutation(leaveJam, "Couldn't leave the Jam");

	// The dialog stays open on a failure, and says this.
	const end = () =>
		leaveJam().catch(() => {
			throw new Error("Couldn't end the Jam");
		});

	const roleOf = ({ host, state, user_id }: JamPerson): string => {
		if (host) return ' · host';
		if (state === 'invited') return ' · invited';
		if (state === 'waiting') return ' · at the door';
		if (!user_id) return ' (guest)';
		return '';
	};
</script>

{#snippet names()}
	<button
		type="button"
		class="people"
		aria-label="People in the Jam"
		onclick={() => (people = true)}
	>
		{#each shown as person, at (person.id)}
			<StatusChip size="xs" class="max-w-full {some && at >= NARROW ? 'max-md:hidden' : ''}">
				<span class="flex min-w-0 whitespace-pre">
					<span class="truncate">{nameOf(person)}</span><span class="shrink-0">
						{roleOf(person)}
					</span>
				</span>
			</StatusChip>
		{/each}
		{#if some}
			<StatusChip size="xs" class="md:hidden">+{jam.people.length - NARROW}</StatusChip>
			{#if jam.people.length > WIDE}
				<StatusChip size="xs" class="max-md:hidden">+{jam.people.length - WIDE}</StatusChip>
			{/if}
		{/if}
	</button>
{/snippet}

<header class="px-4 pt-2.5 pb-1.5">
	<div class="flex items-center gap-2">
		<h2 class="min-w-0 flex-1 truncate text-lg leading-7 font-semibold">{jam.name}</h2>
		{#if onclose}
			<IconButton
				size="sm"
				icon={X}
				label="Close {jam.name}"
				class="-mr-2 max-md:size-11"
				onclick={onclose}
			/>
		{/if}
	</div>
	<!-- Its longest line just fits a phone with the room the close button takes. -->
	<div class={['flex min-h-5 items-center gap-2', bring ? 'my-0.5' : '-mr-2']}>
		<p class="min-w-0 flex-1 truncate text-sm text-muted" role="status" title={status}>{status}</p>
		{#if bring}
			<Button
				size="sm"
				class="shrink-0 max-md:relative max-md:after:absolute max-md:after:-inset-1.5"
				loading={jamHost.taking}
				onclick={() => void jamHost.take()}
			>
				Play here
			</Button>
		{/if}
	</div>
	{#if appNote}
		<p class="mt-0.5 text-xs text-muted">Open the playlist there again to hear new songs.</p>
	{/if}
	{#if hosting}
		{@render names()}
		<div class="-mx-2 flex items-center gap-1">
			<IconButton icon={UserPlus} label="Invite people" onclick={() => (people = true)} />
			{#if showGuestLink}
				<IconButton icon={QrCode} label="Guest link" onclick={() => void openGuests()} />
			{/if}
			<IconButton icon={Settings} label="Jam settings" onclick={() => (settings = true)} />
			<span class="flex-1"></span>
			<Button variant="danger-ghost" size="sm" class="max-md:h-11" onclick={() => (ending = true)}>
				End
			</Button>
		</div>
	{:else}
		<div class="flex items-center gap-2">
			<div class="min-w-0 flex-1">{@render names()}</div>
			<Button
				variant="ghost"
				size="sm"
				icon={LogOut}
				class="-mr-2 shrink-0 max-md:h-11"
				loading={leave.isPending}
				onclick={() => leave.mutate()}
			>
				Leave
			</Button>
		</div>
	{/if}
</header>

<JamPeople bind:open={people} {jam} />
{#if hosting}
	<JamSettings bind:open={settings} {jam} />
	{#if GuestLink}
		<GuestLink bind:open={guestSheet} {jam} {canShare} />
	{/if}
	<ConfirmDialog
		bind:open={ending}
		tone="danger"
		title="End the Jam?"
		message="Everyone leaves. The Jam's songs become your queue and keep playing."
		confirmLabel="End Jam"
		onconfirm={end}
	/>
{/if}

<style>
	.people {
		display: flex;
		flex-wrap: wrap;
		align-items: center;
		align-content: center;
		gap: 0.25rem;
		max-width: 100%;
		min-height: 2.25rem;
		padding-block: 0.375rem;
		border-radius: 0.25rem;
		cursor: pointer;
	}
	@media (max-width: 767px) {
		.people {
			min-height: 2.75rem;
		}
	}
</style>
