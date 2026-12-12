/**
 * The Jam the person is in and the ones that invite them. The query cache
 * holds this page's one copy. Changes keep it, the server's messages and the
 * answers to this page's own calls alike; the whole Jam is read when the page
 * opens, when the event stream opens again, and when a change does not
 * follow the copy held.
 */
import { createQuery, queryOptions } from '@tanstack/svelte-query';
import { createSubscriber } from 'svelte/reactivity';
import { api } from '$lib/api/client';
import { ApiError } from '$lib/api/errors';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';
import { createAppMutation } from '$lib/queries/effects';
import { JamQueryKeyFactory } from '$lib/queries/featureKeys';
import { queryClient, setQueryDataWithPersister } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { heardServerTime } from '$lib/utils/serverClock';
import { received, type Jam, type JamChanged } from '../state/copy';

export type JamInvite = components['schemas']['JamInvite'];

/** The caller's Jam, or null, and their invites, the newest first. */
export interface MyJam {
	jam: Jam | null;
	invites: JamInvite[];
	/** How they came out of the Jam held last, when this page knows. */
	parted?: 'left' | 'out';
}

// For every call on the Jam. One that hangs is given up, so it holds up neither the
// next one nor a button. What it asked for may still happen: the Jam says so then.
const LIMIT = { timeoutMs: 5000 };
type Call<T> = (limit: typeof LIMIT) => Promise<T>;

// The newest revision any change has named, with no id for no Jam. A new object
// for each newer one, so a read can tell whether it heard of one while it was out.
let heard: { id?: string; revision: number; repeated?: boolean } = { revision: 0 };
// Invites told of. A read that was out by then may have been asked before one.
let told = 0;
// Calls out that change which Jam the person is in.
let moves = 0;

const whole = (jam: JamChanged): Jam => ({
	...jam,
	people: jam.people ?? [],
	queue: jam.queue ?? [],
	waiting: jam.waiting ?? []
});

function hear({ id, revision }: JamChanged, repeated = false): void {
	if (id !== heard.id || revision > heard.revision) heard = { id, revision, repeated };
}

/** Whether `jam` is older than what was heard of, or another one. One that was repeated may be past. */
const isBehind = (jam: Jam | null) =>
	jam ? jam.id !== heard.id || jam.revision < heard.revision : !!heard.id && !heard.repeated;

/**
 * Reads the whole Jam, again while something newer was heard, or an invite
 * told of, after the question went out. Then the answer is taken as it is.
 */
async function readJam(signal: AbortSignal): Promise<MyJam> {
	for (;;) {
		const asked = heard;
		const knew = told;
		const sentAt = Date.now();
		const answer = await api.v3.GET(v3('/api/v3/jam'), { ...LIMIT, signal });
		const jam = answer.jam ? whole(answer.jam) : null;
		if (jam) heardServerTime(jam.now_ms, sentAt);
		if (told !== knew) continue;
		if (heard === asked || !isBehind(jam)) return { jam, invites: answer.invites };
	}
}

export const jamQueryOptions = (userId: string | undefined) =>
	queryOptions({
		queryKey: JamQueryKeyFactory.mine(userId),
		enabled: Boolean(userId),
		// Never old by itself: changes keep it, and the stream's reopening reads it again.
		staleTime: Infinity,
		// The copy keeps the objects of the songs it held, which sharing would rebuild.
		structuralSharing: false,
		queryFn: ({ signal }) => readJam(signal)
	});

export const getJamQuery = () => createQuery(() => jamQueryOptions(authStore.user?.id));

const mine = () => JamQueryKeyFactory.mine(authStore.user?.id);
const held = () => queryClient.getQueryData<MyJam>(mine());
const hold = (next: MyJam) => void setQueryDataWithPersister<MyJam>(mine(), next);

// The copy changed: for code outside a component that reads it.
const followJam = createSubscriber((update) =>
	queryClient.getQueryCache().subscribe((event) => {
		if (event.query.queryKey[1] !== JamQueryKeyFactory.feature) return;
		if (event.type === 'updated' ? event.action.type === 'success' : event.type === 'removed') {
			update();
		}
	})
);

/** The Jam this page holds, or null. Read inside a derived or an effect, it follows the copy. */
export function currentJam(): Jam | null {
	followJam();
	return held()?.jam ?? null;
}

/** The invites this page holds, the newest first; followed like the Jam. */
export function currentInvites(): JamInvite[] {
	followJam();
	return held()?.invites ?? [];
}

/** Reads the whole Jam now, joining a read that is out. A read that fails leaves the copy. */
export function askJam(): Promise<unknown> {
	return queryClient
		.fetchQuery({ ...jamQueryOptions(authStore.user?.id), staleTime: 0 })
		.catch(() => undefined);
}

/** Reads the invites, with the one just told of. One that is `repeated` was there to be read before. */
export async function askInvites(repeated: boolean): Promise<void> {
	if (repeated && held()) return;
	if (!repeated) told += 1;
	await askJam();
}

// The line last asked about.
let askedOf = 0;

/**
 * The line's song is over for a while and nothing came after it: the host went quiet, or the
 * stream died without a sign. Reads the Jam, once for each line.
 */
export function askPast({ at_ms: line }: JamChanged['playing']): void {
	if (askedOf === line) return;
	askedOf = line;
	void askJam();
}

/**
 * Takes one change, from the event stream or as the answer to a call of this page's own. `repeated`:
 * the stream said it again as it opened, and a page that has read of no Jam by then asks nothing.
 */
export function tellJam(change: JamChanged, repeated = false): void {
	const copy = held();
	if (repeated && copy && !copy.jam) return;
	hear(change, repeated);
	const next = copy ? received(copy.jam, change) : 'ask';
	if (next === 'ask') {
		// A start or a join that is out answers with the whole Jam itself.
		if (moves === 0) void askJam();
	} else if (copy && next !== copy.jam) {
		hold({ ...copy, jam: next });
	}
}

function part(parted?: MyJam['parted']): void {
	// A read that is out may still answer with that Jam.
	heard = { revision: 0 };
	const copy = held();
	if (copy?.jam) hold({ jam: null, invites: copy.invites, parted });
}

/** The server says the person is out of this Jam, or that it ended: nothing is asked about it. */
export function endJam(jamId: string, parted?: 'out'): void {
	// A call of this page's own that is out takes care of it, and knows why.
	if (moves === 0 && held()?.jam?.id === jamId) part(parted);
}

/** Nothing of one person's Jam is left for the next. */
export function forgetJam(): void {
	heard = { revision: 0 };
	moves = 0;
}

/**
 * Runs a call that changes which Jam the person is in, or is asked to. A read
 * that is out would answer for before it, so that is cancelled; when the call
 * fails, the Jam is read once.
 */
async function move<T>(call: Call<T>): Promise<T> {
	moves += 1;
	try {
		await queryClient.cancelQueries({ queryKey: mine(), exact: true });
		return await call(LIMIT);
	} catch (error) {
		void askJam();
		throw error;
	} finally {
		moves -= 1;
	}
}

const withoutInvite = (jamId: string) =>
	(held()?.invites ?? []).filter((invite) => invite.jam_id !== jamId);

export const joinJam = (jamId: string): Promise<Jam> =>
	move(async (limit) => {
		const sentAt = Date.now();
		const url = v3('/api/v3/jam/invites/{jam_id}', { path: { jam_id: jamId } });
		const jam = whole(await api.v3.POST(url, undefined, limit));
		heardServerTime(jam.now_ms, sentAt);
		hold({ jam, invites: withoutInvite(jamId) });
		// A change after the join can be heard before its answer.
		if (jam.id === heard.id && isBehind(jam)) void askJam();
		else hear(jam);
		return jam;
	});

export const declineJam = (jamId: string): Promise<void> =>
	move(async (limit) => {
		const url = v3('/api/v3/jam/invites/{jam_id}', { path: { jam_id: jamId } });
		await api.v3.DELETE(url, undefined, limit);
		hold({ jam: held()?.jam ?? null, invites: withoutInvite(jamId) });
	});

export const leaveJam = (): Promise<void> =>
	move(async (limit) => {
		await api.v3.DELETE(v3('/api/v3/jam'), undefined, limit);
		part('left');
	});

/** Sends a change of the Jam held. The answer is a change like any other. */
async function change(call: Call<JamChanged>): Promise<JamChanged> {
	const sentAt = Date.now();
	try {
		const answer = await call(LIMIT);
		heardServerTime(answer.now_ms, sentAt);
		tellJam(answer);
		return answer;
	} catch (error) {
		// Refused for something this page did not know of.
		if (error instanceof ApiError && (error.status === 404 || error.status === 409)) {
			void askJam();
		}
		throw error;
	}
}

export const addJamSongs = (trackIds: string[], next: boolean) =>
	change((limit) => api.v3.POST(v3('/api/v3/jam/songs'), { track_ids: trackIds, next }, limit));

export const removeJamSongs = (songIds: number[]) =>
	change((limit) => api.v3.DELETE(v3('/api/v3/jam/songs'), { song_ids: songIds }, limit));

/** Says why a call on the Jam failed: the server's own sentence for a refusal, else `failed`. */
export function sayJamFailed(error: unknown, failed: string): void {
	const refused = error instanceof ApiError && (error.status === 400 || error.status === 409);
	if (refused) toastStore.notify(error.message, 'info');
	else toastStore.notify(failed, 'error');
}

/** A button's call on the Jam, which says when it failed. Its answer is the copy's to take. */
export const createJamMutation = <Variables = void, Data = unknown>(
	call: (variables: Variables) => Promise<Data>,
	failed: string
) =>
	createAppMutation<Data, Error, Variables>(() => ({
		mutationFn: call,
		onError: (error) => sayJamFailed(error, failed),
		effects: () => []
	}));
