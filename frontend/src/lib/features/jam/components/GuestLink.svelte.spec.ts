import { page, userEvent } from 'vitest/browser';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { get } from 'svelte/store';
import { encode } from 'uqr';

import { playerStore } from '$lib/features/player/state/player.svelte';
import { startQueueSync } from '$lib/features/player/state/queueSync.svelte';
import { serverEvents } from '$lib/queries/events/dispatcher';
import { muxEventStream } from '$lib/queries/events/MuxEventStream';
import { queryClient } from '$lib/queries/QueryClient';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { apiError, fakeApi } from '$lib/test/api';
import { renderWithQuery } from '$lib/test/render';
import { currentJam, meIn, type JamGuestDoorResponse } from '../queries/jam.svelte';
import type { JamChanged, JamPerson, JamSong } from '../state/copy';
import { jamDrawer } from '../state/jamDrawer.svelte';
import { startJamFeed } from '../state/jamFeed.svelte';
import JamDrawer from './JamDrawer.svelte';

const { stream } = vi.hoisted(() => ({ stream: new EventTarget() }));
vi.mock('$lib/api/channels', async (original) => ({
	...(await original<typeof import('$lib/api/channels')>()),
	openEventStream: () => Object.assign(stream, { readyState: 1, CLOSED: 2, close: () => {} })
}));
const say = (event: string, data: unknown) =>
	stream.dispatchEvent(new MessageEvent(event, { data: JSON.stringify(data) }));

const LONG_GUEST_NAME = 'Alexandria Bartholomew-Montgomery Fourth';

const song = (id: number, title: string, added_by?: number): JamSong => ({
	id,
	added_by,
	track: {
		id: `track-${id}`,
		title,
		artist_name: 'The Very Long Orchestra Collective Name',
		album_id: 'album',
		album_title: 'Album',
		disc_number: 1,
		track_number: id,
		duration_seconds: 200,
		format: 'flac'
	}
});

const host: JamPerson = { id: 1, user_id: 'harvey', name: 'Harvey', host: true, state: 'joined' };
const guestKim: JamPerson = { id: 101, name: LONG_GUEST_NAME, host: false, state: 'joined' };
const guestRavi: JamPerson = { id: 102, name: 'Ravi', host: false, state: 'joined' };
const doorJo: JamPerson = { id: 103, name: 'Jo', host: false, state: 'waiting' };
const doorMo: JamPerson = { id: 104, name: 'Mo', host: false, state: 'waiting' };

const makeJam = (
	revision: number,
	people: JamPerson[],
	extra: Partial<JamChanged> = {}
): JamChanged => {
	const now = Date.now();
	return {
		id: 'jam-1',
		revision,
		now_ms: now,
		expires_at: now + 8 * 3_600_000,
		name: "Harvey's Jam",
		songs_wait: true,
		members_steer: false,
		playing: { player: 'page', song_id: 1, position_ms: 0, at_ms: now, is_playing: true },
		people,
		queue: [1, 2],
		waiting: [3],
		songs: [song(1, 'Playing'), song(2, 'Up Next Song', 101), song(3, 'Waiting Song', 101)],
		...extra
	};
};

const qrPathFor = (text: string): string =>
	encode(text, { ecc: 'L', border: 4 })
		.data.flatMap((row, y) => row.map((on, x) => (on ? `M${x} ${y}h1v1h-1z` : '')))
		.join('');

describe('the Jam guest link and host controls', () => {
	const stops: (() => void)[] = [];

	beforeEach(() => {
		localStorage.clear();
		sessionStorage.clear();
		queryClient.clear();
	});

	afterEach(() => {
		for (const stop of stops.splice(0)) stop();
		serverEvents.stop();
		muxEventStream.disconnect();
		toastStore.hide();
		authStore.clear();
		vi.restoreAllMocks();
	});

	it('keeps QR, copy, guest counts, code refreshes, labels and one door toast straight', async () => {
		// 19 accounts + 2 guests = 1 account spot still open (guests never count toward the 20 accounts).
		const accounts: JamPerson[] = [
			host,
			...Array.from({ length: 18 }, (_, i) => ({
				id: i + 2,
				user_id: `acct-${i + 2}`,
				name: `Member ${i + 2}`,
				host: false,
				state: 'joined' as const
			}))
		];
		const peopleInitial = [host, guestKim, guestRavi, ...accounts.slice(1)];
		let current = makeJam(1, peopleInitial);
		let doorState: JamGuestDoorResponse = { link: null };
		let guestGets = 0;
		let sharesGets = 0;
		let canShareFlag = true;
		let guestGetDenied = false;
		let failTurnOffOnce = true;

		const copied: string[] = [];
		const writeText = vi.fn(async (value: string) => {
			copied.push(value);
		});
		vi.spyOn(navigator.clipboard, 'writeText').mockImplementation(writeText);

		const toastMessages: string[] = [];
		const unsubToast = toastStore.subscribe((t) => {
			if (t) toastMessages.push(t.message);
		});
		stops.push(unsubToast);

		const linkPath = '/share/jam/jam-1?sig=0123456789abcdef0123456789abcdef';
		const fullUrl = `${window.location.origin}${linkPath}`;

		fakeApi({
			'GET /api/v3/jam': () => ({ jam: current, invites: [] }),
			'GET /api/v3/library/tracks/{id}/loudness': {},
			'GET /api/v3/me/shares': () => {
				sharesGets += 1;
				return { can_share: canShareFlag, max_days: 365, shares: [] };
			},
			'GET /api/v3/users/directory': () => ({
				users: [{ id: 'fresh-user', display_name: 'Nadia' }]
			}),
			'GET /api/v3/jam/guests': () => {
				guestGets += 1;
				if (guestGetDenied) {
					return apiError(
						403,
						'FORBIDDEN',
						'Share links are off, or only admins and trusted users who may download can share'
					);
				}
				return doorState;
			},
			'POST /api/v3/jam/guests': () => {
				doorState = {
					link: {
						url: null,
						path: linkPath,
						code: doorState.link ? '654321' : '482913',
						guests_wait: false
					}
				};
				return doorState;
			},
			'DELETE /api/v3/jam/people/{person_id}': ({ params }) => {
				const id = Number(params.person_id);
				current = makeJam(
					current.revision + 1,
					current.people!.filter((p) => p.id !== id),
					{ songs: [] }
				);
				doorState = {
					link: doorState.link ? { ...doorState.link, code: '777888' } : null
				};
				return current;
			},
			'POST /api/v3/jam/people/{person_id}': ({ params }) => {
				const id = Number(params.person_id);
				current = makeJam(
					current.revision + 1,
					current.people!.map((p) => (p.id === id ? { ...p, state: 'joined' } : p)),
					{ songs: [] }
				);
				return current;
			},
			'DELETE /api/v3/jam/guests': () => {
				if (failTurnOffOnce) {
					failTurnOffOnce = false;
					return apiError(500, 'INTERNAL_ERROR', 'boom');
				}
				current = makeJam(
					current.revision + 1,
					current.people!.filter((p) => Boolean(p.user_id)),
					{ songs: [] }
				);
				doorState = { link: null };
				return current;
			}
		});

		// Signed out: `meIn` never matches a guest whose `user_id` is undefined.
		expect(meIn({ ...current, people: [guestKim], queue: [1], waiting: [] })).toBeUndefined();

		authStore.setUser({
			id: 'harvey',
			display_name: 'Harvey',
			role: 'admin',
			email: null,
			avatar_url: null,
			username: 'harvey',
			username_display: 'Harvey',
			providers: ['local']
		});
		serverEvents.start({ userId: 'harvey', isAdmin: true });
		stops.push(startQueueSync(playerStore), startJamFeed('harvey'));
		muxEventStream.connect('harvey');

		const view = await renderWithQuery(JamDrawer, {}, { client: queryClient });
		stops.push(() => view.unmount());
		jamDrawer.open = true;
		await expect.poll(() => currentJam()).toBeTruthy();

		const panel = page.getByRole('dialog', { name: "Harvey's Jam" });

		// Host header actions follow the signed-off order: Invite, Guest link (QR), Settings, End.
		const panelButtonLabels = (await panel.getByRole('button').all()).map(
			(loc) => loc.element().getAttribute('aria-label') || loc.element().textContent?.trim()
		);
		const inviteIdx = panelButtonLabels.indexOf('Invite people');
		expect(panelButtonLabels.slice(inviteIdx, inviteIdx + 4)).toEqual([
			'Invite people',
			'Guest link',
			'Jam settings',
			'End'
		]);

		// "(guest)" sits beside the truncated name with preserved space in JamHead chips,
		// waiting rows, and queue rows.
		const peopleBtn = panel.getByRole('button', { name: 'People in the Jam' });
		const chipName = peopleBtn.getByText(LONG_GUEST_NAME, { exact: true });
		await expect.element(chipName).toBeVisible();
		expect(chipName.element().classList.contains('truncate')).toBe(true);
		expect(chipName.element().nextElementSibling?.textContent?.trim()).toBe('(guest)');
		expect(chipName.element().nextElementSibling?.classList.contains('shrink-0')).toBe(true);

		for (const area of [
			panel.getByRole('region', { name: '1 song waiting' }),
			panel.getByRole('group', { name: "Harvey's Jam" })
		]) {
			const guestSuffix = area.getByText('(guest)');
			await expect.element(guestSuffix).toBeVisible();
			const suffixEl = guestSuffix.element();
			expect(suffixEl.classList.contains('shrink-0')).toBe(true);
			expect(suffixEl.classList.contains('whitespace-pre')).toBe(true);
			expect(suffixEl.classList.contains('truncate')).toBe(false);
			expect(suffixEl.textContent).toBe(' (guest)');
			expect(suffixEl.previousElementSibling?.textContent).toBe(LONG_GUEST_NAME);
			expect(suffixEl.previousElementSibling?.classList.contains('truncate')).toBe(true);
		}

		// Guests do not count toward the 20-account invite limit: 19 accounts + 2 guests leaves 1 slot.
		await userEvent.click(panel.getByRole('button', { name: 'Invite people' }));
		const peopleDialog = page.getByRole('dialog', { name: 'People' });
		await expect.element(peopleDialog).toBeVisible();
		await userEvent.fill(peopleDialog.getByPlaceholder('Find people'), 'Nadia');
		const addNadia = peopleDialog.getByRole('button', { name: /Nadia/ });
		await expect.element(addNadia).toBeEnabled();
		await userEvent.keyboard('{Escape}');
		await expect.element(peopleDialog).not.toBeInTheDocument();

		// Open Guest link sheet (before state) and make the link.
		await userEvent.click(panel.getByRole('button', { name: 'Guest link' }));
		const sheet = page.getByRole('dialog', { name: 'Guest link' });
		await expect
			.element(
				sheet.getByText(
					'People without an account can suggest songs. They can see the queue and search every title and artist.'
				)
			)
			.toBeVisible();
		await userEvent.click(sheet.getByRole('button', { name: 'Make link' }));
		await expect.element(sheet.getByText('482 913')).toBeVisible();

		// QR SVG encodes `{url}#code=482913` (not the bare URL), and Copy copies WITHOUT the code.
		const qrImg = sheet.getByRole('img', { name: 'QR code for the guest link' });
		await expect.element(qrImg).toBeVisible();
		const svgPath = qrImg.element().firstElementChild?.getAttribute('d');
		expect(svgPath).toBe(qrPathFor(`${fullUrl}#code=482913`));
		expect(svgPath).not.toBe(qrPathFor(fullUrl));

		await userEvent.click(sheet.getByRole('button', { name: 'Copy link' }));
		expect(copied).toEqual([fullUrl]);
		expect(copied[0]).not.toContain('482913');

		// Removing a guest reloads the link query and replaces the old code with the new code.
		await userEvent.click(sheet.getByRole('button', { name: 'Remove Ravi' }));
		await expect.element(sheet.getByText('777 888')).toBeVisible();
		expect(sheet.getByText('482 913').query()).toBeNull();

		// Focusing a side-by-side window reads the code again (even without visibilitychange).
		const getsBeforeFocus = guestGets;
		doorState = {
			link: { url: null, path: linkPath, code: '991122', guests_wait: true }
		};
		window.dispatchEvent(new Event('focus'));
		await expect.poll(() => guestGets).toBeGreaterThan(getsBeforeFocus);
		await expect.element(sheet.getByText('991 122')).toBeVisible();
		await expect
			.element(
				sheet.getByText('After many wrong codes, guests wait for your OK. New code ends that.')
			)
			.toBeVisible();

		// Door goes from empty to 1, then 2: only ONE door toast fires; only first Let in is acid.
		const toastsBefore = toastMessages.length;
		current = makeJam(current.revision + 1, [...current.people!, doorJo], { songs: [] });
		say('jam_changed', current);
		await expect.element(sheet.getByText('is at the door')).toBeVisible();
		expect(toastMessages.slice(toastsBefore)).toEqual(['Jo is at the door']);
		expect(get(toastStore)?.action?.label).toBe('Let in');

		current = makeJam(current.revision + 1, [...current.people!, doorMo], { songs: [] });
		say('jam_changed', current);
		await expect.element(sheet.getByText('Mo', { exact: true })).toBeVisible();
		expect(toastMessages.slice(toastsBefore)).toEqual(['Jo is at the door']);
		const letInBtns = await sheet.getByRole('button', { name: 'Let in' }).all();
		expect(letInBtns).toHaveLength(2);
		expect(letInBtns[0].element().classList.contains('dn-btn-action')).toBe(true);
		expect(letInBtns[1].element().classList.contains('dn-btn-neutral')).toBe(true);

		// No code ever reached a toast.
		for (const msg of toastMessages) {
			for (const secret of ['482913', '777888', '991122']) {
				expect(msg).not.toContain(secret);
			}
		}

		// Failed Turn off inside ConfirmDialog shows inline error once, with zero extra toast.
		const toastsBeforeFail = toastMessages.length;
		await userEvent.click(sheet.getByRole('button', { name: 'Turn off' }));
		const confirm = page.getByRole('dialog', { name: 'Turn off the guest link?' });
		await expect
			.element(confirm.getByText('3 guests leave, and their waiting songs go.'))
			.toBeVisible();
		await userEvent.click(confirm.getByRole('button', { name: 'Turn off' }));
		await expect
			.element(confirm.getByRole('alert'))
			.toHaveTextContent("Couldn't turn off the guest link");
		expect(toastMessages.length).toBe(toastsBeforeFail);

		// Retrying Turn off succeeds, closes confirm, and shows Make link.
		await userEvent.click(confirm.getByRole('button', { name: 'Turn off' }));
		await expect.element(confirm).not.toBeInTheDocument();
		await expect.element(sheet.getByRole('button', { name: 'Make link' })).toBeVisible();

		// Dead-end recovery: 403 on read refreshes can_share, shows guests + Turn off + Close,
		// and removing the last guest while !canShare still keeps Turn off and Close reachable.
		const sharesBefore = sharesGets;
		guestGetDenied = true;
		canShareFlag = false;
		current = makeJam(current.revision + 1, [...current.people!, guestRavi], { songs: [] });
		say('jam_changed', current);
		await expect.poll(() => sharesGets).toBeGreaterThan(sharesBefore);
		await expect.element(sheet.getByRole('button', { name: 'Turn off' })).toBeVisible();
		await expect.element(sheet.getByLabelText('Close')).toBeVisible();
		await userEvent.click(sheet.getByRole('button', { name: 'Remove Ravi' }));
		await expect.element(sheet.getByText('No guests yet.')).toBeVisible();
		await expect.element(sheet.getByRole('button', { name: 'Turn off' })).toBeVisible();
		await expect.element(sheet.getByLabelText('Close')).toBeVisible();
	});
});
