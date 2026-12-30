/**
 * Keeps this page on the Jam while someone is signed in: it takes what the
 * server tells of it, says when they are invited and when a Jam is over for
 * them, and puts "Add to Jam" in the library's menus while they are in
 * somebody else's. Their own player and queue are never touched from here,
 * but for a host, whose pages `jamHost` then runs.
 */
import { QueryObserver } from '@tanstack/svelte-query';
import { UsersRound } from 'lucide-svelte';
import { get } from 'svelte/store';
import { queueMenuExtra } from '$lib/features/player/state/queueMenuExtra.svelte';
import { restoreOwnQueue } from '$lib/features/player/state/restoreSession';
import { serverEvents, type ServerEventData } from '$lib/queries/events/dispatcher';
import { muxEventStream } from '$lib/queries/events/MuxEventStream';
import { queryClient } from '$lib/queries/QueryClient';
import { toastStore, type ToastAction } from '$lib/stores/toast';
import { serverNow } from '$lib/utils/serverClock';
import {
	askInvites,
	askJam,
	currentInvites,
	currentJam,
	endJam,
	forgetJam,
	hosts,
	jamQueryOptions,
	letGuestIn,
	sayJamFailed,
	tellJam,
	type MyJam
} from '../queries/jam.svelte';
import { addToJam } from './addToJam';
import type { Jam } from './copy';
import { enterJam, jamDrawer } from './jamDrawer.svelte';
import type { jamHost } from './jamHost.svelte';
import { forgetItems, hostName } from './jamItems';
import { loadHost } from './loadHost';

const ADD = {
	label: 'Add to Jam',
	allLabel: 'Add All to Jam',
	icon: UsersRound,
	take: addToJam
};

/** The server ends a quiet Jam at its time. Asked a little after, it says so. */
const END_SLACK_MS = 1000;
/** How long a read that failed waits before it goes again. */
const AGAIN_MS = 10_000;

/** `kept`: its songs are this page's own queue now, and play on. */
function sayOver(jam: Jam, parted: MyJam['parted'], kept: boolean): void {
	if (hosts(jam)) {
		if (parted !== 'left') return toastStore.notify('Your Jam ended', 'info');
		const songs = kept ? '. The songs are still in your queue.' : '';
		return toastStore.notify(`Jam ended${songs}`, 'success');
	}
	if (parted === 'left') return toastStore.notify(`You left ${jam.name}`, 'info');
	if (parted === 'out') return toastStore.notify(`You're no longer in ${jam.name}`, 'info');
	toastStore.notify(`${jam.name} ended`, 'info');
}

/** The invite whose message is up, or was. */
let offer: { id: string; jamId: string; action: ToastAction } | null = null;

/** Answered some other way, an invite takes its message with it. */
function closeOffer({ invites }: MyJam): void {
	if (!offer || invites.some((invite) => invite.jam_id === offer?.jamId)) return;
	if (get(toastStore)?.action === offer.action) toastStore.hide();
	offer = null;
}

async function hearNotice(notice: ServerEventData<'jam_notice'>, repeated: boolean): Promise<void> {
	const { event_id: eventId, kind, jam_id: jamId, name, host_name: host } = notice;
	if (kind === 'out') return endJam(jamId, repeated, 'out');
	if (kind === 'ended') return endJam(jamId, repeated);
	await askInvites(repeated);
	// The stream repeats a notice for minutes, and they may have answered it already.
	if (!currentInvites().some((invite) => invite.jam_id === jamId)) return;
	const id = `jam-invited:${eventId}`;
	if (offer?.id !== id) {
		offer = { id, jamId, action: { label: 'Join', run: () => enterJam(jamId) } };
	}
	serverEvents.toastOnce({
		id,
		message: `${hostName(host, true)} invited you to ${name}`,
		type: 'info',
		action: offer.action
	});
}

/** Starts it for this person. Returns the stop, which leaves nothing for the next one. */
export function startJamFeed(userId: string): () => void {
	let jam: Jam | null = null;
	let host: typeof jamHost | null = null;
	let stopped = false;
	let ends = 0;
	let timer: ReturnType<typeof setTimeout> | undefined;
	let doorHadSomeone = false;
	let doorToast: ToastAction | null = null;

	function follow(copy: MyJam): void {
		closeOffer(copy);
		const last = jam;
		jam = copy.jam;
		if (jam === last) return;
		const hosting = !!jam && hosts(jam);
		queueMenuExtra.item = jam && !hosting ? ADD : null;
		if (hosting) void followAsHost();
		const left = hosting ? null : host?.off();
		if (left === 'left') void restoreOwnQueue(false);
		if (last && last.id !== jam?.id) forgetItems();
		if (last && !jam) {
			jamDrawer.open = false;
			sayOver(last, copy.parted, left === 'kept');
		}
		// One toast when the guest door goes from empty to somebody; never one per person.
		const atDoor =
			hosting && jam
				? jam.people.filter((person) => !person.user_id && person.state === 'waiting')
				: [];
		const hadDoor = last?.id === jam?.id && doorHadSomeone;
		doorHadSomeone = atDoor.length > 0;
		if (atDoor.length > 0 && !hadDoor) {
			const first = atDoor[0];
			const action: ToastAction = {
				label: 'Let in',
				run: () =>
					void letGuestIn(first.id).catch((err) => sayJamFailed(err, "Couldn't let them in"))
			};
			doorToast = action;
			toastStore.show({ message: `${first.name} is at the door`, type: 'info', action });
		} else if (atDoor.length === 0 && doorToast) {
			if (get(toastStore)?.action === doorToast) toastStore.hide();
			doorToast = null;
		}
		// Every change puts the end off. One that was asked about is not asked about again.
		if (ends === (jam?.expires_at ?? 0)) return;
		ends = jam?.expires_at ?? 0;
		clearTimeout(timer);
		if (jam) timer = setTimeout(askJam, Math.max(0, ends - serverNow()) + END_SLACK_MS);
	}

	async function followAsHost(): Promise<void> {
		try {
			host ??= await loadHost();
		} catch (error) {
			return toastStore.fromError(error, 'Could not load the Jam. Try again.');
		}
		// It reads the copy, which may have moved on since, or be another person's.
		if (!stopped) host.apply();
	}

	const observer = new QueryObserver(queryClient, {
		...jamQueryOptions(userId),
		// The page must not go on with no Jam, or an old one, over one bad moment.
		refetchInterval: ({ state }) => state.status === 'error' && AGAIN_MS
	});
	let failed = false;
	const take = ({ data, isError }: { data?: MyJam; isError: boolean }) => {
		if (failed && !isError) muxEventStream.serverBack();
		failed = isError;
		if (data) follow(data);
	};
	const stops = [
		observer.subscribe(take),
		// A change went past this page: another may have taken the Jam over while this one plays it.
		muxEventStream.onMissed(() => currentJam() && void askJam()),
		serverEvents.on('jam_changed', tellJam),
		serverEvents.on('jam_notice', (...told) => void hearNotice(...told))
	];
	// The page may hold a copy already, and then nothing tells of it.
	take(observer.getCurrentResult());
	return () => {
		stopped = true;
		host?.stop();
		for (const stop of stops) stop();
		clearTimeout(timer);
		queueMenuExtra.item = null;
		jamDrawer.open = false;
		forgetItems();
		forgetJam();
	};
}
