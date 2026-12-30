<!--
	Controlled Chaos speaker output picker (desktop Popover body & mobile
	bottom-sheet Modal body). Carries `data-speakers-remote` so `home-budget.mjs`
	verifies this chunk stays completely off Home's static import closure.
-->
<script lang="ts">
	import { onMount } from 'svelte';
	import { Laptop, RefreshCw, Speaker, TriangleAlert, Volume2, VolumeX } from 'lucide-svelte';
	import { profileHref, settingsHref } from '$lib/features/settings/state/settingsPages';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { speakersStore } from '../state/speakers.svelte';

	interface Props {
		onclose?: () => void;
	}

	let { onclose }: Props = $props();

	const session = $derived(speakersStore.session);
	const rooms = $derived(speakersStore.rooms);
	const activeRoom = $derived(
		session ? (rooms.find((r) => r.id === session.room_id) ?? null) : null
	);
	const allVisibleMembers = $derived.by(() => {
		const out: { id: string; name: string; generation: string }[] = [];
		for (const room of rooms) {
			if (!room.can_group) continue;
			for (const member of room.members) {
				if (out.some((existing) => existing.id === member.id)) continue;
				out.push({ id: member.id, name: member.name, generation: member.generation });
			}
		}
		return out;
	});
	const canGroupNow = $derived(
		Boolean(
			session &&
			session.transport === 'sonos_lan' &&
			(activeRoom?.can_group ?? true) &&
			allVisibleMembers.length > 1
		)
	);
	const volume = $derived(session?.muted ? 0 : (session?.volume ?? 0));

	onMount(() => {
		void speakersStore.refreshStatus();
		void speakersStore.refreshRooms();
	});

	async function pickRoom(roomId: string): Promise<void> {
		if (session?.room_id === roomId) {
			if (!speakersStore.controlling) speakersStore.attachActiveSession();
			onclose?.();
			return;
		}
		const ok = await speakersStore.playCurrentQueueOnRoom(roomId);
		if (ok) onclose?.();
	}

	async function pickBrowser(): Promise<void> {
		if (session) {
			await speakersStore.switchToBrowser();
		}
		onclose?.();
	}

	async function toggleMember(
		memberId: string,
		nextChecked: boolean,
		box: HTMLInputElement,
		previousChecked: boolean
	): Promise<void> {
		if (!session) {
			box.checked = previousChecked;
			return;
		}
		if (memberId === session.coordinator_id && !nextChecked) {
			box.checked = previousChecked;
			return;
		}
		const next = nextChecked
			? [...new Set([...session.member_ids, memberId])]
			: session.member_ids.filter((id) => id !== memberId);
		const ok = await speakersStore.updateGroupMembers(next);
		if (!ok) box.checked = previousChecked;
	}
</script>

<div class="flex flex-col gap-3" data-speakers-remote>
	<div class="flex items-center justify-between gap-2">
		<span class="font-mono text-xs font-semibold tracking-[0.14em] text-muted uppercase">
			Play on
		</span>
		{#if speakersStore.canControlLocal || speakersStore.cloudEnabled}
			<IconButton
				size="xs"
				icon={RefreshCw}
				label="Refresh rooms"
				class={`min-h-11 min-w-11 ${speakersStore.loadingRooms ? 'motion-safe:[&_svg]:animate-spin' : ''}`}
				onclick={() => void speakersStore.refreshRooms()}
			/>
		{/if}
	</div>

	{#if !speakersStore.canControlLocal && !speakersStore.cloudEnabled}
		<p class="rounded-field border border-line bg-base-100 px-3 py-2.5 text-xs text-muted">
			Local Sonos speakers are limited to admins and curators.
		</p>
	{:else}
		{#if speakersStore.addressWarning}
			<Card variant="note" tone="warning" padding="sm">
				<p class="flex items-start gap-2 text-xs">
					<TriangleAlert class="mt-0.5 size-3.5 shrink-0 text-warning" aria-hidden="true" />
					<span>
						{speakersStore.addressWarning}
						{#if authStore.isAdmin}
							<a href={settingsHref('sonos')} class="ml-1 underline" onclick={onclose}>
								Hardware settings
							</a>
						{/if}
					</span>
				</p>
			</Card>
		{/if}

		<div class="flex max-h-72 flex-col gap-1.5 overflow-y-auto pr-0.5">
			<button
				type="button"
				class={[
					'flex min-h-11 w-full cursor-pointer items-center justify-between gap-2 rounded-field border px-3 py-2 text-left transition-colors disabled:cursor-not-allowed disabled:opacity-60',
					!session
						? 'border-primary bg-selected text-title'
						: 'border-line bg-base-100 hover:border-edge hover:bg-base-200'
				]}
				aria-pressed={!session}
				aria-current={!session ? 'true' : undefined}
				disabled={speakersStore.busy}
				onclick={pickBrowser}
			>
				<span class="flex min-w-0 items-center gap-2.5">
					<Laptop class="size-4 shrink-0" aria-hidden="true" />
					<span class="truncate text-sm font-medium">This browser</span>
				</span>
				{#if !session}
					<StatusChip size="xs" tone="success">Active</StatusChip>
				{/if}
			</button>

			{#if speakersStore.roomsError}
				<p class="rounded-field border border-line bg-base-100 px-3 py-2 text-xs text-muted">
					{speakersStore.roomsError}
				</p>
			{:else if speakersStore.loadingRooms && rooms.length === 0}
				<p
					class="rounded-field border border-line bg-base-100 px-3 py-2.5 font-mono text-xs text-muted"
				>
					Loading rooms...
				</p>
			{:else if rooms.length === 0 && speakersStore.cloudEnabled && !speakersStore.cloudLinked}
				<div class="flex flex-col gap-2 rounded-field border border-line bg-base-100 px-3 py-2.5">
					<p class="text-xs text-muted">Connect your Sonos account to play in your rooms.</p>
					<Button
						variant="primary"
						size="sm"
						class="min-h-11 self-start"
						href={profileHref('my-sonos')}
						onclick={onclose}
					>
						Connect Sonos
					</Button>
				</div>
			{:else if rooms.length === 0}
				<p class="rounded-field border border-line bg-base-100 px-3 py-2.5 text-xs text-muted">
					No Sonos rooms found.
					{#if authStore.isAdmin}
						<a href={settingsHref('sonos')} class="ml-1 underline" onclick={onclose}>
							Check Hardware settings
						</a>
					{/if}
				</p>
			{:else}
				{#each rooms as room (room.id)}
					{@const isSelected = session?.room_id === room.id}
					{@const isPlaying = isSelected ? Boolean(session?.playing) : room.playing}
					<button
						type="button"
						class={[
							'flex min-h-11 w-full cursor-pointer items-center justify-between gap-2 rounded-field border px-3 py-2 text-left transition-colors disabled:cursor-not-allowed disabled:opacity-60',
							isSelected
								? 'border-primary bg-selected text-title'
								: 'border-line bg-base-100 hover:border-edge hover:bg-base-200'
						]}
						aria-pressed={isSelected}
						aria-current={isSelected ? 'true' : undefined}
						disabled={speakersStore.busy}
						onclick={() => void pickRoom(room.id)}
					>
						<span class="flex min-w-0 items-center gap-2.5">
							<Speaker class="size-4 shrink-0" aria-hidden="true" />
							<span class="min-w-0">
								<span class="block truncate text-sm font-medium">{room.name}</span>
								<span class="block font-mono text-[0.6875rem] text-muted tabular-nums">
									{room.max_bit_depth}-bit max
								</span>
							</span>
						</span>
						<span class="flex shrink-0 items-center gap-1">
							{#if isSelected}
								<StatusChip size="xs" tone="success">
									{isPlaying ? 'Playing' : 'Active'}
								</StatusChip>
							{:else if isPlaying}
								<StatusChip size="xs" tone="info">Playing</StatusChip>
							{/if}
							<StatusChip size="xs" tone="neutral">
								{room.transport === 'sonos_lan' ? 'LAN' : 'Cloud'}
							</StatusChip>
							{#if room.generation}
								<StatusChip size="xs" tone="neutral">
									{room.generation}
								</StatusChip>
							{/if}
						</span>
					</button>
				{/each}
			{/if}
		</div>

		{#if session}
			<div class="flex flex-col gap-2.5 border-t border-line pt-2.5">
				<div class="flex items-center gap-2">
					<IconButton
						size="xs"
						icon={session.muted || volume === 0 ? VolumeX : Volume2}
						label={session.muted ? 'Unmute speaker' : 'Mute speaker'}
						class="min-h-11 min-w-11 shrink-0"
						onclick={() => speakersStore.toggleMute()}
					/>
					<input
						type="range"
						class="dn-range min-w-0 flex-1"
						style:--fill="{volume}%"
						min="0"
						max="100"
						value={volume}
						aria-label="Sonos room volume"
						oninput={(event) => speakersStore.setVolume(Number(event.currentTarget.value))}
					/>
					<span class="w-9 text-right font-mono text-xs text-muted tabular-nums">{volume}%</span>
				</div>

				{#if canGroupNow}
					<div class="flex flex-col gap-1 border-t border-line pt-2">
						<span
							class="font-mono text-[0.6875rem] font-semibold tracking-[0.12em] text-muted uppercase"
						>
							Group rooms
						</span>
						<div class="flex flex-col">
							{#each allVisibleMembers as member (member.id)}
								{@const checked = session.member_ids.includes(member.id)}
								{@const isCoord = member.id === session.coordinator_id}
								<label
									class="flex min-h-11 cursor-pointer items-center justify-between gap-2 rounded-field px-2 text-sm hover:bg-base-100"
								>
									<span class="flex min-w-0 items-center gap-2.5">
										<input
											type="checkbox"
											class="checkbox checkbox-sm"
											{checked}
											disabled={isCoord || speakersStore.busy}
											onchange={(event) => {
												const box = event.currentTarget;
												void toggleMember(member.id, box.checked, box, checked);
											}}
										/>
										<span class="truncate">{member.name}</span>
									</span>
									{#if isCoord}
										<span class="font-mono text-[0.6875rem] text-muted uppercase">Lead</span>
									{/if}
								</label>
							{/each}
						</div>
					</div>
				{/if}

				<div
					class="flex min-w-0 flex-col gap-2 border-t border-line pt-2 sm:flex-row sm:flex-wrap sm:items-center sm:justify-between"
				>
					<span class="font-mono text-[0.6875rem] text-muted tabular-nums">
						48 kHz / {session.max_bit_depth}-bit max
					</span>
					<Button
						variant="ghost"
						size="xs"
						class="min-h-11 min-w-11 max-w-full justify-start sm:justify-center"
						disabled={speakersStore.busy}
						onclick={async () => {
							await speakersStore.releaseControl();
							onclose?.();
						}}
					>
						<span class="truncate">Let {session.room_name} play on by itself</span>
					</Button>
				</div>
			</div>
		{/if}
	{/if}
</div>
