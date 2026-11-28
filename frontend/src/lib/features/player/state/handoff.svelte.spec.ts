import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { connectHandoff, handoff } from './handoff.svelte';
import { fakeApi, type FakeApi } from '$lib/test/api';
import { playerStore } from './player.svelte';
import type { components } from '$lib/api/v3/openapi';

const transport = vi.hoisted(() => ({ version: 0 }));

vi.mock('./player.svelte', () => ({
	playerStore: {
		playbackState: 'playing',
		isPlaying: true,
		playId: 1,
		capturePlaybackGuard: () => {
			const version = transport.version;
			return () => transport.version === version;
		},
		progress: 2.5,
		currentIndex: 1,
		queue: ['file1', 'file1'].map((trackSourceId) => ({
			trackSourceId,
			trackName: 'Title',
			artistName: 'Artist',
			albumName: 'Album',
			albumId: '',
			sourceType: 'local'
		})),
		shuffleEnabled: false,
		shuffleOrder: [],
		pause: vi.fn(),
		receiveQueue: vi.fn()
	}
}));

const peer = { id: 'other-player', name: 'Kitchen', can_send: true };
const sync = 'POST /api/v3/playback/handoff/sync';
const start = 'POST /api/v3/playback/handoff';
let api: FakeApi;
let commands: components['schemas']['HandoffCommand'][];
const transfer_id = 'transfer';
let close: () => void;
beforeEach(() => {
	vi.resetAllMocks();
	localStorage.clear();
	commands = [];
	api = fakeApi({
		[sync]: () => ({ players: [peer], command: commands.shift() }),
		[start]: () => undefined
	});
	close = connectHandoff('listener');
});
afterEach(() => {
	close();
});

describe('web player handoff', () => {
	it('opts in per account, sends a duplicate track occurrence, and pauses only on confirmed release', async () => {
		expect(api.calls(sync)).toHaveLength(0);
		handoff.setEnabled(true);
		await expect.poll(() => handoff.players).toEqual([peer]);
		await handoff.move(peer.id, 'send');
		expect(api.calls(start)[0]?.body).toMatchObject({
			source_id: expect.any(String),
			destination_id: peer.id
		});
		commands.push({ kind: 'offer', transfer_id });
		await expect
			.poll(() => api.calls(sync).at(-1)?.body, { timeout: 4000 })
			.toMatchObject({
				receipt: {
					kind: 'offered',
					queue: {
						index: 1,
						position_ms: 2500,
						playing: true,
						tracks: [{ id: 'file1' }, { id: 'file1' }]
					}
				}
			});
		expect(playerStore.pause).not.toHaveBeenCalled();
		commands.push({ kind: 'release', transfer_id, destination_id: peer.id });
		await expect.poll(() => playerStore.pause, { timeout: 4000 }).toHaveBeenCalledOnce();
		expect(handoff.notice).toContain('Kitchen');
		close();
		await expect.poll(() => api.calls(sync).at(-1)?.body).toMatchObject({ disconnect: true });
		close = connectHandoff('someone-else');
		expect(handoff.enabled).toBe(false);
		expect(handoff.players).toEqual([]);
	});
	it('keeps the new playback intent when a release arrives after the offer changed', async () => {
		commands.push({ kind: 'offer', transfer_id });
		handoff.setEnabled(true);
		await expect
			.poll(() => api.calls(sync).at(-1)?.body, { timeout: 4000 })
			.toMatchObject({ receipt: { kind: 'offered' } });
		transport.version++;
		commands.push({ kind: 'release', transfer_id, destination_id: peer.id });
		await expect
			.poll(() => api.calls(sync).at(-1)?.body, { timeout: 4000 })
			.toMatchObject({ receipt: { kind: 'released' } });
		expect(playerStore.pause).not.toHaveBeenCalled();
	});
	it('withdraws playback when the tab opts out before its acceptance reaches the server', async () => {
		commands.push({
			kind: 'receive',
			transfer_id,
			queue: {
				index: 0,
				position_ms: 0,
				playing: true,
				tracks: [{ id: 'f', title: 'Title', artist: 'Artist', album: 'Album' }]
			}
		});
		vi.mocked(playerStore.receiveQueue).mockResolvedValue(true);
		handoff.setEnabled(true);
		await expect.poll(() => handoff.notice).toContain('Queue moved');
		handoff.setEnabled(false);
		expect(playerStore.pause).toHaveBeenCalledOnce();
		await expect.poll(() => api.calls(sync).at(-1)?.body).toMatchObject({ disconnect: true });
	});

	it.each([true, false])(
		'keeps playing only when the server confirms this transfer (%s)',
		async (confirmed) => {
			commands.push({
				kind: 'receive',
				transfer_id,
				queue: {
					index: 0,
					position_ms: 0,
					playing: true,
					tracks: [{ id: 'f', title: 'Title', artist: 'Artist', album: 'Album' }]
				}
			});
			api.use({
				[sync]: () => ({
					players: [peer],
					command: commands.shift(),
					accepted_transfer_id: confirmed ? transfer_id : undefined
				})
			});
			vi.mocked(playerStore.receiveQueue).mockResolvedValue(true);
			handoff.setEnabled(true);
			// The following heartbeat runs after the acceptance response has been processed.
			await expect.poll(() => api.calls(sync).length, { timeout: 4000 }).toBeGreaterThanOrEqual(3);
			handoff.setEnabled(false);
			expect(playerStore.pause).toHaveBeenCalledTimes(confirmed ? 0 : 1);
		}
	);

	it.each([true, false])(
		'receives once and reports the actual restore result (%s) after a repeated command',
		async (accepted) => {
			const command = {
				kind: 'receive' as const,
				transfer_id,
				queue: {
					index: 0,
					position_ms: 7800,
					playing: false,
					tracks: [{ id: 'file1', title: 'Title', artist: 'Artist', album: 'Album' }]
				}
			};
			commands.push(command, command);
			vi.mocked(playerStore.receiveQueue).mockResolvedValue(accepted);
			handoff.setEnabled(true);
			await expect.poll(() => api.calls(sync)).toHaveLength(3);
			expect(playerStore.receiveQueue).toHaveBeenCalledTimes(1);
			expect(playerStore.receiveQueue).toHaveBeenCalledWith(
				[expect.objectContaining({ trackSourceId: 'file1', sourceType: 'local' })],
				0,
				7.8,
				false,
				expect.any(AbortSignal)
			);
			expect(api.calls(sync).at(-1)?.body).toMatchObject(
				expect.objectContaining({
					receipt: { transfer_id, kind: accepted ? 'accepted' : 'declined' }
				})
			);
		}
	);
});
