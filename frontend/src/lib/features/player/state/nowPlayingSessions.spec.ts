import { describe, expect, it } from 'vitest';
import type {
	EventDispatcher,
	ServerEventData,
	ServerEventName
} from '$lib/queries/events/dispatcher';
import { createNowPlayingStore } from './nowPlayingSessions.svelte';

function fakeDispatcher() {
	const listeners = new Map<ServerEventName, Set<(data: unknown, repeated: boolean) => void>>();
	const dispatcher = {
		start: () => undefined,
		stop: () => undefined,
		toastOnce: () => undefined,
		on<N extends ServerEventName>(
			name: N,
			listener: (data: ServerEventData<N>, repeated: boolean) => void
		) {
			let set = listeners.get(name);
			if (!set) listeners.set(name, (set = new Set()));
			const wrapped = listener as (data: unknown, repeated: boolean) => void;
			set.add(wrapped);
			return () => {
				set.delete(wrapped);
			};
		}
	} as unknown as EventDispatcher;

	return {
		dispatcher,
		emit<N extends ServerEventName>(name: N, data: ServerEventData<N>) {
			for (const listener of listeners.get(name) ?? []) listener(data, false);
		}
	};
}

describe('createNowPlayingStore onDisplayNameChanged', () => {
	it('patches matching live sessions in place and unsubscribes on stop', () => {
		const { dispatcher, emit } = fakeDispatcher();
		const store = createNowPlayingStore(dispatcher, async () => ({ sessions: [] }));

		store.start();
		emit('snapshot', {
			sessions: [
				{
					id: 'user-1:web',
					user_name: 'Old Name',
					track_name: 'Roads',
					artist_name: 'Portishead',
					album_name: 'Dummy',
					cover_url: '',
					device_name: 'Web',
					is_paused: true,
					source: 'local',
					progress_ms: 10_000,
					duration_ms: 240_000,
					redacted: false
				},
				{
					id: 'user-1:phone',
					user_name: 'Old Name',
					track_name: 'Sour Times',
					artist_name: 'Portishead',
					album_name: 'Dummy',
					cover_url: '',
					device_name: 'phone',
					is_paused: true,
					source: 'local',
					progress_ms: 5_000,
					duration_ms: 200_000,
					redacted: false
				},
				{
					id: 'user-2:web',
					user_name: 'Other Listener',
					track_name: 'Glory Box',
					artist_name: 'Portishead',
					album_name: 'Dummy',
					cover_url: '',
					device_name: 'Web',
					is_paused: true,
					source: 'local',
					progress_ms: 0,
					duration_ms: 300_000,
					redacted: false
				}
			]
		});

		emit('profile.display_name_changed', { user_id: 'user-1', display_name: 'New Name' });
		expect(store.sessions.map((s) => [s.id, s.user_name])).toEqual([
			['user-1:web', 'New Name'],
			['user-1:phone', 'New Name'],
			['user-2:web', 'Other Listener']
		]);

		store.stop();
		expect(store.sessions).toEqual([]);
		emit('profile.display_name_changed', { user_id: 'user-1', display_name: 'After Stop' });
		expect(store.sessions).toEqual([]);
	});
});
