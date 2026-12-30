<!--
	Player output picker trigger & perched remote-speaker tab.
	Gated strictly on `integrationStatus.speakers === true` and lazily imports
	`SpeakerPicker.svelte` only when opened so neither `Player.svelte` nor Home
	ever statically imports speaker code.
-->
<script lang="ts">
	import type { Component } from 'svelte';
	import { Speaker } from 'lucide-svelte';
	import { useIntegrationStatus } from '$lib/features/home/queries/home.svelte';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import Popover from '$lib/ui/Popover.svelte';

	interface Props {
		/** `'bar'` renders the desktop Popover icon button; `'tab'` renders the perched active room tab; `'sheet'` renders the mobile Now Playing row + bottom-sheet Modal. */
		variant: 'bar' | 'tab' | 'sheet';
	}

	let { variant }: Props = $props();

	const integrations = useIntegrationStatus();
	const enabled = $derived(integrations.current.speakers === true);
	const remote = $derived(playerStore.shared?.remoteOutput ?? null);

	type PickerComponent = Component<{ onclose?: () => void }>;
	let Picker = $state.raw<PickerComponent | null>(null);
	let loading = $state(false);
	let loadError = $state(false);
	let sheetOpen = $state(false);

	function loadPicker(): void {
		if (Picker || loading) return;
		loading = true;
		loadError = false;
		void import('$lib/features/speakers/components/SpeakerPicker.svelte')
			.then((mod) => {
				Picker = mod.default;
			})
			.catch((error: unknown) => {
				console.warn('Could not load SpeakerPicker', error);
				loadError = true;
			})
			.finally(() => {
				loading = false;
			});
	}

	function openSheet(): void {
		loadPicker();
		sheetOpen = true;
	}
</script>

{#snippet pickerFallback()}
	{#if loadError}
		<div class="flex items-center justify-between gap-2 py-2">
			<p class="font-mono text-xs text-muted">Could not load speaker controls.</p>
			<Button variant="ghost" size="xs" onclick={loadPicker}>Retry</Button>
		</div>
	{:else}
		<p class="py-2 font-mono text-xs text-muted">Loading speakers...</p>
	{/if}
{/snippet}

{#if enabled}
	{#if variant === 'tab'}
		{#if remote}
			<Button variant="primary" size="xs" icon={Speaker} class="dn-player__tab" onclick={openSheet}>
				Sonos · {remote.roomName}
			</Button>
			{#if sheetOpen}
				<Modal bind:open={sheetOpen} size="sm" title="Play on speaker" closeButton>
					{#if Picker}
						<Picker onclose={() => (sheetOpen = false)} />
					{:else}
						{@render pickerFallback()}
					{/if}
				</Modal>
			{/if}
		{/if}
	{:else if variant === 'bar'}
		<Popover
			look="icon"
			variant={remote ? 'primary' : 'neutral'}
			icon={Speaker}
			label={remote
				? `${remote.playing ? 'Playing' : 'Paused'} on ${remote.roomName}`
				: 'Play on speaker'}
			title="Play on speaker"
			side="above"
			align="end"
			panelWidth={320}
			buttonClass="btn-square rounded-field"
			onopen={loadPicker}
		>
			{#snippet children(close)}
				{#if Picker}
					<Picker onclose={close} />
				{:else}
					{@render pickerFallback()}
				{/if}
			{/snippet}
		</Popover>
	{:else}
		<div class="border-t border-line pt-3">
			<Button
				variant={remote ? 'primary' : 'neutral'}
				size="sm"
				icon={Speaker}
				class="min-h-11 w-full justify-between"
				onclick={openSheet}
			>
				<span class="truncate">
					{remote ? `Sonos · ${remote.roomName}` : 'Play on speaker'}
				</span>
			</Button>
		</div>
		{#if sheetOpen}
			<Modal bind:open={sheetOpen} bottomSheet size="sm" title="Play on speaker" closeButton>
				{#if Picker}
					<Picker onclose={() => (sheetOpen = false)} />
				{:else}
					{@render pickerFallback()}
				{/if}
			</Modal>
		{/if}
	{/if}
{/if}
