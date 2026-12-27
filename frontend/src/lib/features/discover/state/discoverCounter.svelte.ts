// Weekly set deck state, audition sampler wiring, Keep/Later/No/quota handlers,
// keyboard shortcuts, and once-per-week arrival banner timers for Discover.
import { onDestroy, untrack } from 'svelte';
import { prefersReducedMotion } from 'svelte/motion';
import { getConnectionsQuery } from '$lib/features/profile/queries/ConnectionsQuery.svelte';
import { audioFocus } from '$lib/features/player/state/audioFocus.svelte';
import { playerStore } from '$lib/features/player/state/player.svelte';
import { authStore } from '$lib/stores/authStore.svelte';
import { createUserChoice } from '$lib/stores/userChoice.svelte';
import type { StateLook } from '$lib/ui/StatusChip.svelte';
import { readonlyMap } from '$lib/utils/collections';
import {
	hasOpenModal,
	hasShortcutModifier,
	isTypingOrScopedTarget,
	resolveEventTarget
} from '$lib/utils/keyboard';
import { createPickEventMutation } from '../queries/DiscoverV3Mutations.svelte';
import { createMarkLaterMutation, createRemoveLaterMutation } from '../queries/later.svelte';
import { getStatedArtistsQuery } from '../queries/statedArtists.svelte';
import {
	createKeepPickMutation,
	getWeekMoreQuery,
	getWeekQuery,
	quotaRefusal
} from '../queries/week.svelte';
import { deckSampler, type SampleEntry } from './deckSampler.svelte';
import { passOn, pickSlip } from './passLine.svelte';
import { pickAnswers } from './pickAnswers.svelte';
import { createWeekDeck, lookOf, type DeckEntry, type PickState } from './weekDeck.svelte';

/** Named artists a first set needs. */
const FIRST_SET = 3;
/** The station "Play the week" starts, by its tag. */
const WEEK = 'week';
const STICKER_MS = 300;
const ARRIVAL_MS = 1600;
const EXITS: Record<'kept' | 'later' | 'passed', { x?: number; y?: number }> = {
	kept: { x: -160 },
	later: { y: 90 },
	passed: { x: 160 }
};
// "Play the week": the week's picks in set order, three clips each, past
// the ones answered No or known already.
const PASSED_OVER: PickState[] = ['no', 'not_now', 'not_artist', 'known'];

export const albumOf = (entry: DeckEntry) =>
	entry.kind === 'pick' ? entry.pick.album : entry.extra.album;

export const reasonOf = (entry: DeckEntry) =>
	entry.kind === 'pick' ? entry.pick.reason : entry.extra.reason;

const titleOf = (entry: DeckEntry) => albumOf(entry).title;

export function createDiscoverCounter(enabled: () => boolean) {
	const weekQuery = getWeekQuery(enabled);
	const week = $derived(weekQuery.data ?? null);
	const status = $derived(week?.status ?? null);
	// The set on the counter: this week's, or last week's while it is kept.
	const set = $derived(
		status === 'ready' || status === 'kept_last_week' ? (week?.set ?? null) : null
	);

	const deck = createWeekDeck();
	const allAnswered = $derived(!!set && deck.answered === set.picks.length);
	const moreQuery = getWeekMoreQuery(() => allAnswered);
	const offered = $derived(moreQuery.data?.pages.flatMap((page) => page.items) ?? []);
	const moreSettled = $derived(moreQuery.isSuccess || moreQuery.isError);

	$effect(() => {
		const picks = set?.picks ?? [];
		const extras = offered;
		untrack(() => deck.sync(picks, extras));
	});

	// Prefetch the next page of dig-further picks once the user nears the end of
	// the loaded extras so "Next" keeps dealing seamlessly across cursor pages.
	$effect(() => {
		if (
			allAnswered &&
			moreQuery.hasNextPage &&
			!moreQuery.isFetchingNextPage &&
			!moreQuery.isFetchNextPageError &&
			deck.undealtCount <= 3
		) {
			void untrack(() => moreQuery.fetchNextPage());
		}
	});

	const current = $derived(deck.current);
	const done = $derived(
		deck.done && moreSettled && (!moreQuery.hasNextPage || moreQuery.isFetchNextPageError)
	);
	const connectionsQuery = getConnectionsQuery();
	const lbConnected = $derived(
		connectionsQuery.data?.connections.some((c) => c.service === 'listenbrainz') ?? false
	);

	const looks = $derived(
		readonlyMap<string, StateLook | undefined>(
			deck.entries.map((entry) => [entry.key, lookOf(deck.stateOf(entry))])
		)
	);
	const spines = $derived(
		deck.entries
			.filter((entry) => entry.kind === 'pick')
			.map((entry) => ({ key: entry.key, title: titleOf(entry), look: looks.get(entry.key) }))
	);

	// ---------- naming artists on the empty counter ----------

	// Once the empty card has shown the picker it stays until three are
	// named, though the first name already has the week being set out.
	let naming = $state(false);
	$effect(() => {
		if (status === 'nothing_yet') naming = true;
	});
	const statedQuery = getStatedArtistsQuery(
		() => !set && (status === 'nothing_yet' || (status === 'being_set_out' && naming))
	);
	const statedCount = $derived(statedQuery.data?.items.length ?? 0);
	const holdPicker = $derived(
		!set &&
			(status === 'nothing_yet' ||
				(status === 'being_set_out' && naming && statedCount < FIRST_SET))
	);

	const position = $derived(
		current
			? current.kind === 'extra'
				? `Extra ${current.n}`
				: `${current.pick.pick_no} of ${set?.picks.length ?? 0}`
			: set && done
				? `${set.picks.length} of ${set.picks.length}`
				: null
	);

	// ---------- the pick record ----------

	const pickEvent = createPickEventMutation();
	function report(entry: DeckEntry, event: 'shown' | 'sampled' | 'opened') {
		const mbid = albumOf(entry).musicbrainz_id;
		if (mbid) pickEvent.mutate({ release_group_mbid: mbid, event });
	}

	// the pick on the counter is shown, once each time it comes on
	let lastShown = '';
	$effect(() => {
		const entry = current;
		if (!entry || entry.key === lastShown) return;
		lastShown = entry.key;
		untrack(() => report(entry, 'shown'));
	});

	// ---------- sound ----------

	const sounding = $derived(deckSampler.status !== 'idle' && deckSampler.status !== 'error');
	const sampling = $derived(!!current && deckSampler.activeKey === current.key && sounding);
	const weekPlaying = $derived(sounding && deckSampler.stationTag === WEEK);
	// paused (from the floating player, say): the play controls resume it
	const paused = $derived(deckSampler.status === 'paused');
	const samplePaused = $derived(sampling && paused);
	const samplingActive = $derived(sampling && !paused);
	const playingKey = $derived(sounding ? deckSampler.activeKey : null);

	// one-sound rule: the player starting stops the sampler
	$effect(() => {
		if (playerStore.isPlaying) audioFocus.interrupt();
	});

	/** The entry `key` as the week now reads it. */
	const entryAt = (key: string) => deck.entries.find((entry) => entry.key === key) ?? null;

	/** A pick as the sampler plays it: its audition, reported once its first clip starts. */
	function sampleOf(entry: DeckEntry): SampleEntry {
		const album = albumOf(entry);
		return {
			key: entry.key,
			kind: 'album',
			artist: album.artist_name ?? '',
			title: album.title,
			albumMbid: album.musicbrainz_id ?? null,
			artistMbid: album.artist_id ?? null,
			mode: 'audition',
			onFirstClip: () => report(entry, 'sampled'),
			pick: entry.kind === 'pick' ? 'weekly_set' : 'dig_further'
		};
	}

	// While this page is here: the week passes over picks answered on this
	// counter, and the floating sample player stays hidden (the post shows it)
	$effect(() =>
		pickAnswers.register({
			open: (key) => {
				const entry = entryAt(key);
				return !!entry && deck.stateOf(entry) === 'open';
			}
		})
	);

	function toggleSample() {
		const entry = current;
		if (!entry) return;
		if (samplePaused) {
			deckSampler.resume();
			return;
		}
		if (sampling) {
			deckSampler.stop();
			return;
		}
		const { key, artist, title, ...ctx } = sampleOf(entry);
		deckSampler.start(key, artist, title, ctx);
	}

	const weekToPlay = $derived(
		deck.entries.filter(
			(entry) => entry.kind === 'pick' && !PASSED_OVER.includes(deck.stateOf(entry))
		)
	);

	function playTheWeek() {
		if (weekPlaying && paused) {
			deckSampler.resume();
			return;
		}
		if (weekPlaying) {
			deckSampler.stop();
			return;
		}
		if (weekToPlay.length === 0) return;
		deckSampler.startStation(`Week ${set?.week_number ?? ''}`, weekToPlay.map(sampleOf), WEEK);
	}

	const weekPosition = $derived.by(() => {
		if (!weekPlaying || !set) return null;
		const playing = entryAt(deckSampler.activeKey);
		return playing?.kind === 'pick' ? `${playing.pick.pick_no} of ${set.picks.length}` : null;
	});

	// the counter follows the week as it plays
	$effect(() => {
		const key = deckSampler.activeKey;
		if (!key || deckSampler.stationTag !== WEEK) return;
		untrack(() => {
			if (current?.key !== key) go(() => deck.jumpTo(key));
		});
	});

	// ---------- answers ----------

	const keep = createKeepPickMutation();
	const markLater = createMarkLaterMutation();
	const removeLater = createRemoveLaterMutation();
	let keeping = $state(false);

	/** The sticker landing on the pick, and which way the card then leaves. */
	let landing = $state<{ key: string; look: StateLook } | null>(null);
	let exit = $state<{ x?: number; y?: number; duration: number }>({ duration: 0 });

	function moveOut(key: string, state: PickState, look: 'kept' | 'later' | 'passed') {
		// an answer acts on what is playing: the week moves on, a lone sample stops
		if (deckSampler.activeKey === key) {
			if (weekPlaying && deckSampler.hasNext) deckSampler.next();
			else deckSampler.stop();
		}
		exit = { ...EXITS[look], duration: 240 };
		deck.answer(key, state);
	}

	let destroyed = false;
	let landTimer: ReturnType<typeof setTimeout> | undefined;

	/** Lands the sticker, then sends the card on its way; at once under reduced motion. */
	function land(key: string, state: PickState, look: 'kept' | 'later') {
		if (destroyed) return;
		clearTimeout(landTimer);
		landTimer = undefined;
		if (prefersReducedMotion.current) {
			moveOut(key, state, look);
			return;
		}
		landing = { key, look };
		landTimer = setTimeout(() => {
			landTimer = undefined;
			if (destroyed) return;
			if (landing?.key === key) landing = null;
			moveOut(key, state, look);
		}, STICKER_MS);
	}

	/** Keep, Later and No wait while one is on its way or its sticker is landing. */
	const busy = $derived(keeping || !!landing);
	/** The answers are off for a pick already answered, or while one is busy. */
	const answersOff = $derived(busy || (!!current && deck.stateOf(current) !== 'open'));

	function laterInput(entry: DeckEntry) {
		const album = albumOf(entry);
		return {
			mbid: album.musicbrainz_id ?? '',
			title: album.title,
			artist_name: album.artist_name ?? '',
			artist_mbid: album.artist_id ?? null
		};
	}

	/** Whether `entry` can take an answer now. */
	function answerable(entry: DeckEntry): boolean {
		return !busy && deck.stateOf(entry) === 'open';
	}

	async function handleKeep(entry: DeckEntry | null = current) {
		if (!entry || !answerable(entry)) return;
		const album = albumOf(entry);
		if (!album.musicbrainz_id) return;
		keeping = true;
		try {
			await keep.mutateAsync({
				release_group_mbid: album.musicbrainz_id,
				artist_name: album.artist_name ?? null,
				album_title: album.title,
				artist_mbid: album.artist_id ?? null,
				made_from: entry.kind === 'pick' ? 'weekly_set' : 'dig_further'
			});
			land(entry.key, 'asked', 'kept');
		} catch (error) {
			const refusal = quotaRefusal(error);
			if (refusal) await laterForQuota(entry, refusal);
		} finally {
			keeping = false;
		}
	}

	/** Keep over the request limit puts the pick on Later instead, with Undo. */
	async function laterForQuota(
		entry: DeckEntry,
		refusal: { limit: number | null; window_days: number | null }
	) {
		const input = laterInput(entry);
		try {
			await markLater.mutateAsync({ ...input, quiet: true });
		} catch {
			pickSlip.show({ title: 'Request limit reached.', message: '' });
			return;
		}
		land(entry.key, 'later', 'later');
		pickSlip.show({
			title: 'On your Later pile.',
			message:
				refusal.limit !== null && refusal.window_days !== null
					? `Your limit is ${refusal.limit} albums every ${refusal.window_days} days, all used.`
					: '',
			action: {
				label: 'Undo',
				run: async () => {
					pickSlip.dismiss();
					try {
						await removeLater.mutateAsync(input.mbid);
					} catch {
						return;
					}
					deck.back(entry.key);
				}
			}
		});
	}

	async function handleLater(entry: DeckEntry | null = current) {
		if (!entry || !answerable(entry)) return;
		try {
			await markLater.mutateAsync(laterInput(entry));
		} catch {
			return;
		}
		land(entry.key, 'later', 'later');
	}

	function handleNo() {
		const entry = current;
		if (!entry || answersOff) return;
		const album = albumOf(entry);
		if (!album.musicbrainz_id) return;
		moveOut(entry.key, 'no', 'passed');
		void passOn(
			{
				releaseGroupMbid: album.musicbrainz_id,
				artistMbid: album.artist_id ?? '',
				releaseName: album.title,
				artistName: album.artist_name ?? '',
				madeFrom: entry.kind === 'pick' ? 'weekly_set' : 'dig_further'
			},
			() => deck.back(entry.key)
		);
	}

	function go(move: () => void) {
		exit = { duration: 0 };
		move();
	}

	// ---------- keys ----------

	function onkeydown(event: KeyboardEvent) {
		if (event.defaultPrevented || hasShortcutModifier(event)) return;
		if (hasOpenModal()) return;
		if (isTypingOrScopedTarget(resolveEventTarget(event))) return;
		if (!current) return;
		const desktop = window.matchMedia('(min-width: 640px)').matches;
		const keys: Record<string, () => void> = {
			ArrowLeft: () => go(() => deck.previous()),
			ArrowRight: () => go(() => deck.next())
		};
		if (desktop && !event.repeat) {
			keys.k = () => void handleKeep();
			keys.l = () => void handleLater();
			keys.x = handleNo;
			keys.s = toggleSample;
		}
		const run = keys[event.key.length === 1 ? event.key.toLowerCase() : event.key];
		if (!run) return;
		event.preventDefault();
		event.stopPropagation();
		run();
	}

	// ---------- the arrival, once a week in this browser ----------

	let arriving = $state(false);
	let arrivalTimer: ReturnType<typeof setTimeout> | undefined;
	const lastArrivalWeek = createUserChoice<string | null>({
		keyPrefix: 'dn:discover-arrival',
		fallback: null,
		parse: (raw) => raw || null,
		serialize: (value) => value ?? ''
	});
	$effect(() => {
		const weekAt = set?.week_start_at;
		if (!authStore.user?.id || prefersReducedMotion.current) {
			if (arrivalTimer !== undefined) {
				clearTimeout(arrivalTimer);
				arrivalTimer = undefined;
				arriving = false;
			}
			return;
		}
		if (status !== 'ready' || !weekAt) return;
		const stamp = String(weekAt);
		untrack(() => {
			if (lastArrivalWeek.value === stamp) return;
			lastArrivalWeek.set(stamp);
			arriving = true;
			clearTimeout(arrivalTimer);
			arrivalTimer = setTimeout(() => {
				arrivalTimer = undefined;
				arriving = false;
			}, ARRIVAL_MS);
		});
	});

	onDestroy(() => {
		destroyed = true;
		clearTimeout(landTimer);
		landTimer = undefined;
		clearTimeout(arrivalTimer);
		arrivalTimer = undefined;
		arriving = false;
	});

	let binEl = $state<HTMLElement | null>(null);
	function jumpToBin() {
		binEl?.scrollIntoView({ behavior: prefersReducedMotion.current ? 'auto' : 'smooth' });
		binEl?.querySelector<HTMLElement>('button')?.focus({ preventScroll: true });
	}

	return {
		deck,
		weekQuery,
		get week() {
			return week;
		},
		get status() {
			return status;
		},
		get set() {
			return set;
		},
		get current() {
			return current;
		},
		get done() {
			return done;
		},
		get lbConnected() {
			return lbConnected;
		},
		get looks() {
			return looks;
		},
		get spines() {
			return spines;
		},
		get holdPicker() {
			return holdPicker;
		},
		get position() {
			return position;
		},
		get samplingActive() {
			return samplingActive;
		},
		get playingKey() {
			return playingKey;
		},
		get weekPlaying() {
			return weekPlaying;
		},
		get weekPosition() {
			return weekPosition;
		},
		get weekOff() {
			return weekToPlay.length === 0;
		},
		get keeping() {
			return keeping;
		},
		get landing() {
			return landing;
		},
		get exit() {
			return exit;
		},
		get answersOff() {
			return answersOff;
		},
		get arriving() {
			return arriving;
		},
		get binEl() {
			return binEl;
		},
		set binEl(el: HTMLElement | null) {
			binEl = el;
		},
		report,
		toggleSample,
		playTheWeek,
		handleKeep,
		handleLater,
		handleNo,
		go,
		onkeydown,
		jumpToBin
	};
}

export type DiscoverCounter = ReturnType<typeof createDiscoverCounter>;
