<!--
	Tab 4 of /sound: Your Listening Clock.
	Strictly private 24h dial + honest 3-state circadian mixes (collecting / steady / ready),
	prominent "Play for Right Now" Circadian Radio CTA (from 20 analysed plays including Steady),
	compact Private Taste-Drift Eras with "View trail on Atlas" jump, full tracklist Show all +
	Save as playlist + standard track context menus, and one-time automatic IANA timezone sync.
-->
<script lang="ts">
	import {
		ChevronDown,
		ChevronUp,
		Clock,
		Compass,
		ListPlus,
		Play,
		Radio
	} from 'lucide-svelte';
	import { untrack } from 'svelte';
	import { goto } from '$app/navigation';
	import { readonlySet } from '$lib/utils/collections';
	import { withBasePath } from '$lib/utils/basePath';
	import { playerStore } from '$lib/features/player/state/player.svelte';
	import {
		browserIanaTimeZone,
		createUpdateScrobblePreferencesMutation,
		getScrobblePreferencesQuery,
		syncBrowserTimezoneOnce
	} from '$lib/features/profile/queries/scrobble-preferences.svelte';
	import { profileHref } from '$lib/features/settings/state/settingsPages';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ContextMenu from '$lib/ui/ContextMenu.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import Tape from '$lib/ui/Tape.svelte';
	import { toastStore } from '$lib/stores/toast';
	import { formatDurationSec } from '$lib/utils/formatting';
	import {
		createClockRightNowMutation,
		createSaveSoundPlaylistMutation,
		getSoundClockQuery,
		getSoundTasteDriftQuery,
		soundTrackToQueueItem,
		type ClockTimeMixView,
		type SoundClockResponse,
		type SoundClockSlotView,
		type TimeSlot
	} from '../queries/soundQueries.svelte';
	import { soundHubTrackContextItems } from '../state/soundMenu';
	import SoundClockWheel from './SoundClockWheel.svelte';

	interface Props {
		enabled: boolean;
		onviewdrift?: () => void;
	}

	let { enabled, onviewdrift }: Props = $props();

	const SLOT_ORDER: readonly TimeSlot[] = ['morning', 'afternoon', 'evening', 'late_night'];
	const SLOT_INFO: Record<TimeSlot, { label: string; hours: string }> = {
		morning: { label: 'Morning', hours: '05:00 - 10:59' },
		afternoon: { label: 'Afternoon', hours: '11:00 - 16:59' },
		evening: { label: 'Evening', hours: '17:00 - 21:59' },
		late_night: { label: 'Late night', hours: '22:00 - 04:59' }
	};

	const COMMON_TIMEZONES = [
		'UTC',
		'Europe/London',
		'Europe/Paris',
		'Europe/Berlin',
		'America/New_York',
		'America/Chicago',
		'America/Denver',
		'America/Los_Angeles',
		'America/Toronto',
		'America/Sao_Paulo',
		'Asia/Tokyo',
		'Asia/Seoul',
		'Asia/Singapore',
		'Australia/Sydney',
		'Pacific/Auckland'
	];

	const prefsQuery = getScrobblePreferencesQuery();
	const updatePrefs = createUpdateScrobblePreferencesMutation();
	const clockQuery = getSoundClockQuery(
		() => null,
		() => enabled
	);
	const driftQuery = getSoundTasteDriftQuery(
		() => null,
		() => enabled
	);
	const rightNowMutation = createClockRightNowMutation();
	const savePlaylistMutation = createSaveSoundPlaylistMutation();

	// Automatically store the browser's IANA timezone once when the user has none set yet.
	$effect(() => {
		const prefs = prefsQuery.data;
		if (!enabled || !prefs || prefs.timezone !== null) return;
		untrack(() => {
			void syncBrowserTimezoneOnce(prefs);
		});
	});

	let expandedSlot = $state<TimeSlot | null>(null);
	let showAllSlots = $state<Partial<Record<TimeSlot, boolean>>>({});
	let hoveredWheelSlot = $state<TimeSlot | null>(null);
	let hoveredCardSlot = $state<TimeSlot | null>(null);

	function trackSlotHover(node: HTMLElement, slot: TimeSlot) {
		const enter = () => {
			hoveredCardSlot = slot;
		};
		const leave = () => {
			if (hoveredCardSlot === slot) hoveredCardSlot = null;
		};
		const focusOut = (event: FocusEvent) => {
			if (!(event.relatedTarget instanceof Node && node.contains(event.relatedTarget))) {
				leave();
			}
		};
		node.addEventListener('pointerenter', enter);
		node.addEventListener('pointerleave', leave);
		node.addEventListener('focusin', enter);
		node.addEventListener('focusout', focusOut);
		return {
			destroy() {
				leave();
				node.removeEventListener('pointerenter', enter);
				node.removeEventListener('pointerleave', leave);
				node.removeEventListener('focusin', enter);
				node.removeEventListener('focusout', focusOut);
			}
		};
	}

	const browserTz = browserIanaTimeZone();

	const timezoneOptions = $derived.by(() => {
		const seen = readonlySet<string>();
		const defaultLabel = clockQuery.data?.timezone
			? `Server default (${clockQuery.data.timezone})`
			: 'Server default';
		const list: { value: string; label: string }[] = [{ value: '', label: defaultLabel }];
		const candidates = [
			...(prefsQuery.data?.timezone ? [prefsQuery.data.timezone] : []),
			...(clockQuery.data?.timezone ? [clockQuery.data.timezone] : []),
			...(browserTz ? [browserTz] : []),
			...COMMON_TIMEZONES
		];
		for (const zone of candidates) {
			if (!zone || seen.has(zone)) continue;
			seen.add(zone);
			list.push({ value: zone, label: zone });
		}
		return list;
	});

	const storedTimezone = $derived(prefsQuery.data?.timezone ?? '');

	async function handleTimezoneChange(next: string) {
		try {
			await updatePrefs.mutateAsync({ timezone: next });
			toastStore.show({
				message: next ? `Listening clock set to ${next}` : 'Listening clock set to server default',
				type: 'success'
			});
		} catch (error) {
			toastStore.fromError(error, "Couldn't save your timezone");
		}
	}

	async function playRightNow(timezone: string) {
		if (rightNowMutation.isPending) return;
		try {
			const res = await rightNowMutation.mutateAsync({ tz: timezone || null, limit: 25 });
			const playable = res.tracks.filter((track) => track.playable);
			if (playable.length === 0) {
				toastStore.show({
					message: 'Need at least 20 analysed plays before Right Now radio can run',
					type: 'info'
				});
				return;
			}
			playerStore.playQueue(playable.map(soundTrackToQueueItem), 0, false);
			toastStore.show({
				message: `Playing ${SLOT_INFO[res.current_slot].label} radio (${playable.length} tracks)`,
				type: 'success'
			});
		} catch (error) {
			toastStore.fromError(error, "Couldn't start Right Now circadian radio");
		}
	}

	function playMix(mix: ClockTimeMixView, startTrackId?: string) {
		const playable = mix.tracks.filter((track) => track.playable);
		if (playable.length === 0) return;
		const items = playable.map(soundTrackToQueueItem);
		const matched = startTrackId
			? playable.findIndex((track) => track.track_id === startTrackId)
			: 0;
		const safeIndex = matched >= 0 ? matched : 0;
		playerStore.playQueue(items, safeIndex, false);
	}

	async function saveMixPlaylist(mix: ClockTimeMixView) {
		if (savePlaylistMutation.isPending) return;
		const playable = mix.tracks.filter((track) => track.playable);
		if (playable.length === 0) {
			toastStore.show({ message: 'No playable tracks to save', type: 'info' });
			return;
		}
		try {
			const created = await savePlaylistMutation.mutateAsync({ name: mix.name, tracks: playable });
			toastStore.show({ message: `Saved "${created.name}"`, type: 'success' });
			void goto(withBasePath(`/playlists/${created.id}`));
		} catch (error) {
			toastStore.fromError(error, "Couldn't save this mix as a playlist");
		}
	}

	function slotSummaryFor(slots: SoundClockSlotView[], slot: TimeSlot): SoundClockSlotView {
		return (
			slots.find((s) => s.slot === slot) ?? {
				slot,
				active: false,
				distinct_tracks: 0,
				play_count: 0,
				top_tags: []
			}
		);
	}

	function canPlayRightNow(clock: SoundClockResponse): boolean {
		if (clock.status.state === 'ready') return true;
		return clock.status.analysed_plays >= 20;
	}
</script>

<QueryBoundary query={clockQuery} what="your listening clock">
	{#snippet children(clock)}
		{@const mixBySlot = new Map(clock.mixes.map((m) => [m.slot, m]))}
		{@const rightNowReady = canPlayRightNow(clock)}
		<div class="space-y-6">
			<!-- Prominent Circadian Radio CTA (available from 20 analysed plays including Steady) -->
			<Card variant="bordered" padding="sm" as="section" aria-label="Play for right now">
				<div class="flex flex-wrap items-center justify-between gap-3">
					<div class="min-w-0 space-y-0.5">
						<p class="font-mono text-xs font-semibold uppercase tracking-[0.1em] text-secondary">
							Circadian radio · {SLOT_INFO[clock.current_slot].label}
						</p>
						<p class="text-sm text-base-content">
							Continuous mix tuned to what you usually reach for at this exact hour.
						</p>
					</div>
					<Button
						variant="primary"
						size="sm"
						icon={Radio}
						disabled={!rightNowReady}
						loading={rightNowMutation.isPending}
						onclick={() => void playRightNow(clock.timezone)}
					>
						Play for Right Now
					</Button>
				</div>
			</Card>

			<div class="dn-clock-layout">
				<Card variant="bordered" padding="md" class="dn-clock-layout__wheel">
					<div class="mb-2 flex items-center justify-between gap-2">
						<span class="font-mono text-xs font-semibold uppercase tracking-[0.12em] text-muted">
							24-hour pattern
						</span>
						<span class="font-mono text-xs uppercase tracking-[0.08em] text-secondary">
							{SLOT_INFO[hoveredCardSlot ?? hoveredWheelSlot ?? clock.current_slot].label}
						</span>
					</div>
					<SoundClockWheel
						hourlyPlays={clock.hourly_plays}
						currentSlot={clock.current_slot}
						timezone={clock.timezone}
						highlightedSlot={hoveredCardSlot}
						onhoverslot={(slot) => (hoveredWheelSlot = slot)}
						onselectslot={(slot) => {
							if (mixBySlot.has(slot)) expandedSlot = slot;
						}}
					/>
				</Card>

				<div class="min-w-0 flex-1 space-y-4">
					{#if clock.status.state === 'collecting'}
						{@const playsPct =
							clock.status.needed_plays > 0
								? Math.min(
										100,
										Math.round((clock.status.analysed_plays / clock.status.needed_plays) * 100)
									)
								: 0}
						{@const slotsPct =
							clock.status.needed_slots > 0
								? Math.min(
										100,
										Math.round((clock.status.active_slots / clock.status.needed_slots) * 100)
									)
								: 0}
						<Card
							variant="note"
							padding="md"
							as="section"
							aria-label="Collecting listening pattern"
						>
							<h2 class="text-lg text-base-content">Still learning your day</h2>
							<p class="mt-1 text-sm text-muted">
								Your private time-of-day mixes unlock once we have enough analysed plays across
								different parts of the day.
							</p>

							<div class="mt-4 grid grid-cols-1 gap-3 sm:grid-cols-2">
								<div class="space-y-1.5">
									<div
										class="flex items-baseline justify-between gap-2 font-mono text-xs tabular-nums"
									>
										<span class="uppercase tracking-[0.08em] text-muted">Analysed plays</span>
										<span class="font-semibold text-base-content">
											{clock.status.analysed_plays.toLocaleString()} /
											{clock.status.needed_plays.toLocaleString()}
										</span>
									</div>
									<div
										class="dn-clock-progress"
										role="progressbar"
										aria-label="Analysed plays toward listening clock unlock"
										aria-valuemin={0}
										aria-valuemax={clock.status.needed_plays}
										aria-valuenow={Math.min(clock.status.analysed_plays, clock.status.needed_plays)}
									>
										<span class="dn-clock-progress__fill" style:width="{playsPct}%"></span>
									</div>
								</div>

								<div class="space-y-1.5">
									<div
										class="flex items-baseline justify-between gap-2 font-mono text-xs tabular-nums"
									>
										<span class="uppercase tracking-[0.08em] text-muted">Active windows</span>
										<span class="font-semibold text-base-content">
											{clock.status.active_slots} / {clock.status.needed_slots}
										</span>
									</div>
									<div
										class="dn-clock-progress"
										role="progressbar"
										aria-label="Active times of day toward listening clock unlock"
										aria-valuemin={0}
										aria-valuemax={clock.status.needed_slots}
										aria-valuenow={Math.min(clock.status.active_slots, clock.status.needed_slots)}
									>
										<span class="dn-clock-progress__fill" style:width="{slotsPct}%"></span>
									</div>
								</div>
							</div>
						</Card>

						{@render slotSummaryGrid(clock)}
					{:else if clock.status.state === 'steady'}
						<Card variant="note" padding="md" as="section" aria-label="Steady listening pattern">
							<h2 class="text-lg text-base-content">Steady taste all day</h2>
							<p class="mt-1 text-sm text-muted">
								Your listening sounds consistent from morning through late night across
								{clock.status.analysed_plays.toLocaleString()} analysed plays, so we leave time-of-day
								splits off instead of forcing artificial mixes. You can still use Play for Right Now
								above anytime.
							</p>
						</Card>

						{@render slotSummaryGrid(clock)}
					{:else}
						{#if clock.status.shift_summary}
							<p class="text-sm font-medium text-base-content">{clock.status.shift_summary}</p>
						{/if}

						<div class="grid grid-cols-1 gap-4 sm:grid-cols-2 lg:grid-cols-1 xl:grid-cols-2">
							{#each SLOT_ORDER as slot (slot)}
								{@const summary = slotSummaryFor(clock.slots, slot)}
								{@const mix = mixBySlot.get(slot) ?? null}
								{@const isCurrent = clock.current_slot === slot}
								{@const isExpanded = expandedSlot === slot}
								{@const isLinked = hoveredWheelSlot === slot}
								<div
									class="dn-clock-slot"
									class:dn-clock-slot--linked={isLinked}
									use:trackSlotHover={slot}
								>
									{#if mix && isCurrent}
										<Card
											variant="paper"
											padding="md"
											as="article"
											class="dn-clock-card relative"
											aria-label="{mix.name} (active now)"
										>
											<Tape look="embossed" size="sm" class="dn-clock-active-tape">Active now</Tape>
											<div class="space-y-3 pt-1">
												<div>
													<p class="font-mono text-xs uppercase tracking-[0.1em]">
														{SLOT_INFO[slot].hours}
													</p>
													<h3 class="mt-0.5 text-lg font-bold">{mix.name}</h3>
												</div>
												{#if mix.top_tags.length > 0}
													<div class="flex flex-wrap gap-1.5">
														{#each mix.top_tags.slice(0, 4) as tag (tag)}
															<StatusChip tone="sound" size="xs">{tag}</StatusChip>
														{/each}
													</div>
												{/if}
												<p class="font-mono text-xs tabular-nums">
													{mix.tracks.length}
													{mix.tracks.length === 1 ? 'track' : 'tracks'}
													<span aria-hidden="true">&nbsp;·&nbsp;</span>
													{summary.play_count.toLocaleString()}
													{summary.play_count === 1 ? 'play' : 'plays'}
													<span aria-hidden="true">&nbsp;·&nbsp;</span>
													Synced to your apps
												</p>
												<div class="flex flex-wrap items-center gap-2">
													<Button
														variant="paper"
														size="sm"
														icon={Play}
														onclick={() => playMix(mix)}
													>
														Play mix
													</Button>
													<Button
														variant="paper"
														size="sm"
														icon={ListPlus}
														loading={savePlaylistMutation.isPending}
														onclick={() => void saveMixPlaylist(mix)}
													>
														Save as playlist
													</Button>
													<Button
														variant="paper"
														size="sm"
														icon={isExpanded ? ChevronUp : ChevronDown}
														aria-expanded={isExpanded}
														onclick={() => (expandedSlot = isExpanded ? null : slot)}
													>
														{isExpanded ? 'Hide tracks' : 'Tracks'}
													</Button>
												</div>
												{#if isExpanded}
													{@render mixTrackList(mix)}
												{/if}
											</div>
										</Card>
									{:else if mix}
										<Card
											variant="bordered"
											padding="md"
											as="article"
											class="dn-clock-card"
											aria-label={mix.name}
										>
											<div class="space-y-3">
												<div>
													<p class="font-mono text-xs uppercase tracking-[0.1em] text-muted">
														{SLOT_INFO[slot].hours}
													</p>
													<h3 class="mt-0.5 text-base font-bold text-base-content">{mix.name}</h3>
												</div>
												{#if mix.top_tags.length > 0}
													<div class="flex flex-wrap gap-1.5">
														{#each mix.top_tags.slice(0, 4) as tag (tag)}
															<StatusChip tone="sound" size="xs">{tag}</StatusChip>
														{/each}
													</div>
												{/if}
												<p class="font-mono text-xs tabular-nums text-muted">
													{mix.tracks.length}
													{mix.tracks.length === 1 ? 'track' : 'tracks'}
													<span aria-hidden="true">&nbsp;·&nbsp;</span>
													{summary.play_count.toLocaleString()}
													{summary.play_count === 1 ? 'play' : 'plays'}
												</p>
												<div class="flex flex-wrap items-center gap-2">
													<Button
														variant="outline"
														size="sm"
														icon={Play}
														onclick={() => playMix(mix)}
													>
														Play mix
													</Button>
													<Button
														variant="ghost"
														size="sm"
														icon={ListPlus}
														loading={savePlaylistMutation.isPending}
														onclick={() => void saveMixPlaylist(mix)}
													>
														Save
													</Button>
													<Button
														variant="ghost"
														size="sm"
														icon={isExpanded ? ChevronUp : ChevronDown}
														aria-expanded={isExpanded}
														onclick={() => (expandedSlot = isExpanded ? null : slot)}
													>
														{isExpanded ? 'Hide tracks' : 'Tracks'}
													</Button>
												</div>
												{#if isExpanded}
													{@render mixTrackList(mix)}
												{/if}
											</div>
										</Card>
									{:else}
										<Card
											variant="flat"
											padding="sm"
											as="article"
											class="dn-clock-card"
											aria-label={SLOT_INFO[slot].label}
										>
											<div class="flex items-center justify-between gap-2">
												<div>
													<div class="flex items-center gap-2">
														<p class="text-sm font-semibold text-base-content">
															{SLOT_INFO[slot].label}
														</p>
														{#if isCurrent}
															<StatusChip tone="sound" size="xs">Now</StatusChip>
														{/if}
													</div>
													<p class="font-mono text-xs text-muted">{SLOT_INFO[slot].hours}</p>
												</div>
												<span class="font-mono text-xs tabular-nums text-muted">
													Quiet hours
													<span aria-hidden="true">&nbsp;·&nbsp;</span>
													{summary.play_count.toLocaleString()}
													{summary.play_count === 1 ? 'play' : 'plays'}
												</span>
											</div>
										</Card>
									{/if}
								</div>
							{/each}
						</div>
					{/if}
				</div>
			</div>

			<!-- Private Taste-Drift Eras (strictly caller-private S2-5) -->
			{#if driftQuery.data && driftQuery.data.eras.length > 0}
				<Card variant="bordered" padding="md" as="section" aria-label="Private taste-drift eras">
					<div class="flex flex-wrap items-center justify-between gap-2">
						<div>
							<p class="font-mono text-xs font-semibold uppercase tracking-[0.1em] text-secondary">
								Private taste-drift eras
							</p>
							<p class="mt-0.5 text-xs text-muted">
								How your private listening center of gravity has moved across recent quarters.
							</p>
						</div>
						{#if onviewdrift}
							<Button variant="outline" size="xs" icon={Compass} onclick={onviewdrift}>
								View trail on Atlas
							</Button>
						{/if}
					</div>
					<div class="mt-3 grid grid-cols-1 gap-2.5 sm:grid-cols-2 lg:grid-cols-4">
						{#each driftQuery.data.eras as era (era.label)}
							<div class="dn-drift-era">
								<div class="flex items-baseline justify-between gap-2">
									<span class="font-mono text-xs font-bold uppercase text-base-content">
										{era.label}
									</span>
									<span class="font-mono text-xs tabular-nums text-muted">
										{era.play_count.toLocaleString()} {era.play_count === 1 ? 'play' : 'plays'}
									</span>
								</div>
								{#if era.top_tags.length > 0}
									<div class="mt-1.5 flex flex-wrap gap-1">
										{#each era.top_tags.slice(0, 3) as tag (tag)}
											<StatusChip tone="sound" size="xs">{tag}</StatusChip>
										{/each}
									</div>
								{/if}
							</div>
						{/each}
					</div>
				</Card>
			{/if}

			<div class="dn-clock-footer">
				<div class="flex flex-wrap items-center gap-3">
					<span class="inline-flex items-center gap-1.5 font-mono text-xs text-muted">
						<Clock class="size-3.5" aria-hidden="true" />
						Local time
					</span>
					<div class="w-full sm:w-52">
						<SelectField
							label="Listening clock timezone"
							bare
							size="sm"
							class="w-full"
							options={timezoneOptions}
							disabled={updatePrefs.isPending}
							bind:value={() => storedTimezone, (next) => void handleTimezoneChange(next)}
						/>
					</div>
					<Button variant="caps-link" size="sm" href={profileHref('scrobbling')}>
						Scrobbling settings
					</Button>
				</div>
				{#if clock.rested_track_count > 0}
					<p class="text-xs text-muted">
						Skip learning is resting {clock.rested_track_count.toLocaleString()} recently skipped
						{clock.rested_track_count === 1 ? 'track' : 'tracks'} across radio, mixes and Queue DJ - playing
						a track through clears it.
					</p>
				{/if}
			</div>
		</div>
	{/snippet}
</QueryBoundary>

{#snippet slotSummaryGrid(clock: SoundClockResponse)}
	<div class="grid grid-cols-1 gap-3 sm:grid-cols-2 lg:grid-cols-1 xl:grid-cols-2">
		{#each SLOT_ORDER as slot (slot)}
			{@const summary = slotSummaryFor(clock.slots, slot)}
			{@const isCurrent = clock.current_slot === slot}
			{@const isLinked = hoveredWheelSlot === slot}
			<div
				class="dn-clock-slot"
				class:dn-clock-slot--linked={isLinked}
				use:trackSlotHover={slot}
			>
				<Card
					variant="bordered"
					padding="sm"
					as="article"
					class="dn-clock-card"
					aria-label={SLOT_INFO[slot].label}
				>
					<div class="space-y-2">
						<div class="flex items-baseline justify-between gap-2">
							<div class="flex items-center gap-2">
								<h3 class="text-sm font-bold text-base-content">
									{SLOT_INFO[slot].label}
								</h3>
								{#if isCurrent}
									<StatusChip tone="sound" size="xs">Now</StatusChip>
								{/if}
							</div>
							<span class="font-mono text-xs tabular-nums text-muted">
								{SLOT_INFO[slot].hours}
							</span>
						</div>

						<p class="font-mono text-xs tabular-nums text-muted">
							{summary.play_count.toLocaleString()}
							{summary.play_count === 1 ? 'play' : 'plays'}
							<span aria-hidden="true">&nbsp;·&nbsp;</span>
							{summary.distinct_tracks.toLocaleString()}
							{summary.distinct_tracks === 1 ? 'track' : 'tracks'}
						</p>

						{#if summary.top_tags.length > 0}
							<div class="flex flex-wrap gap-1.5">
								{#each summary.top_tags.slice(0, 3) as tag (tag)}
									<StatusChip tone="sound" size="xs">{tag}</StatusChip>
								{/each}
							</div>
						{/if}
					</div>
				</Card>
			</div>
		{/each}
	</div>
{/snippet}

{#snippet mixTrackList(mix: ClockTimeMixView)}
	{@const showingAll = Boolean(showAllSlots[mix.slot])}
	{@const visibleTracks = showingAll ? mix.tracks : mix.tracks.slice(0, 12)}
	<ol class="dn-clock-tracks">
		{#each visibleTracks as track (track.track_id)}
			<li class="flex items-center gap-1">
				<button
					type="button"
					class="dn-clock-track-btn min-w-0 flex-1"
					disabled={!track.playable}
					onclick={() => playMix(mix, track.track_id)}
				>
					<div class="dn-clock-track-cover size-8 shrink-0 overflow-hidden">
						<AlbumImage
							albumId={track.album_id}
							artMissing={track.art_missing}
							alt={track.album_title ?? track.title}
							size="xs"
							rounded="none"
							className="h-full w-full"
						/>
					</div>
					<span class="min-w-0 flex-1 text-left">
						<span class="block truncate text-xs font-semibold">{track.title}</span>
						<span class="block truncate text-xs text-muted">{track.artist_name}</span>
					</span>
					{#if track.duration_seconds}
						<span class="font-mono text-xs tabular-nums text-muted">
							{formatDurationSec(track.duration_seconds)}
						</span>
					{/if}
				</button>
				<ContextMenu
					items={soundHubTrackContextItems(track)}
					size="xs"
					label="Actions for {track.title}"
				/>
			</li>
		{/each}
	</ol>
	{#if mix.tracks.length > 12}
		<div class="mt-2 flex items-center justify-between gap-2">
			<Button
				variant="caps-link"
				size="xs"
				onclick={() => (showAllSlots = { ...showAllSlots, [mix.slot]: !showingAll })}
			>
				{showingAll ? 'Show fewer' : `Show all (${mix.tracks.length})`}
			</Button>
		</div>
	{/if}
{/snippet}

<style>
	.dn-clock-layout {
		display: flex;
		flex-direction: column;
		gap: 1.5rem;
	}
	@media (min-width: 1024px) {
		.dn-clock-layout {
			flex-direction: row;
			align-items: flex-start;
		}
		:global(.dn-clock-layout__wheel) {
			width: 21rem;
			flex: none;
		}
	}
	.dn-clock-slot--linked :global(.dn-clock-card) {
		border-color: var(--color-secondary);
	}
	.dn-clock-progress {
		height: 0.5rem;
		width: 100%;
		overflow: hidden;
		border: 1px solid var(--dn-edge);
		background-color: var(--color-base-100);
	}
	.dn-clock-progress__fill {
		display: block;
		height: 100%;
		background-color: var(--color-secondary);
	}
	:global(.dn-clock-active-tape) {
		position: absolute;
		top: -0.75rem;
		right: 1rem;
	}
	.dn-clock-tracks {
		margin: 0.5rem 0 0;
		padding: 0.5rem 0 0;
		list-style: none;
		border-top: 1px solid color-mix(in oklab, currentColor 18%, transparent);
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
	}
	.dn-clock-track-cover {
		border: 1px solid color-mix(in oklab, currentColor 18%, transparent);
	}
	.dn-clock-track-btn {
		display: flex;
		width: 100%;
		align-items: center;
		gap: 0.625rem;
		padding: 0.25rem 0.375rem;
		border-radius: 0.25rem;
		color: inherit;
		cursor: pointer;
	}
	.dn-clock-track-btn:hover:not(:disabled) {
		background-color: color-mix(in oklab, currentColor 8%, transparent);
	}
	.dn-clock-track-btn:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: -2px;
	}
	@media (pointer: coarse) {
		.dn-clock-track-btn {
			min-height: 2.75rem;
		}
	}
	.dn-drift-era {
		padding: 0.625rem 0.75rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field);
		background-color: var(--color-base-200);
	}
	.dn-clock-footer {
		display: flex;
		flex-direction: column;
		gap: 0.5rem;
		border-top: 1px solid var(--dn-line);
		padding-top: 1rem;
	}
</style>
