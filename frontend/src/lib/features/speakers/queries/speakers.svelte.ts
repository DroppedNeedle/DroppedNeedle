import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import type { components } from '$lib/api/v3/openapi';

type Schemas = components['schemas'];
export type SpeakerRoom = Schemas['SpeakerRoom'];
export type SpeakerTrack = Schemas['SpeakerTrack'];
export type SonosSessionView = Schemas['SonosSessionView'];
export type SonosStatusResponse = Schemas['SonosStatusResponse'];
export type SonosRoomsResponse = Schemas['SonosRoomsResponse'];
export type SonosPlayRequest = Schemas['SonosPlayRequest'];
export type SonosQueueUpdateRequest = Schemas['SonosQueueUpdateRequest'];
export type SonosGroupRequest = Schemas['SonosGroupRequest'];
export type TransportCommand = Schemas['TransportCommand'];

export function fetchSonosStatus(signal?: AbortSignal): Promise<SonosStatusResponse> {
	return api.v3.GET(v3('/api/v3/sonos/status'), { signal });
}

export function fetchSonosRooms(signal?: AbortSignal): Promise<SonosRoomsResponse> {
	return api.v3.GET(v3('/api/v3/sonos/rooms'), { signal });
}

export function playSonos(body: SonosPlayRequest): Promise<SonosSessionView> {
	return api.v3.POST(v3('/api/v3/sonos/play'), body);
}

export function sendSonosCommand(
	sessionId: string,
	body: TransportCommand
): Promise<SonosSessionView> {
	return api.v3.POST(
		v3('/api/v3/sonos/sessions/{session_id}/command', { path: { session_id: sessionId } }),
		body
	);
}

export function updateSonosQueue(
	sessionId: string,
	body: SonosQueueUpdateRequest
): Promise<SonosSessionView> {
	return api.v3.PUT(
		v3('/api/v3/sonos/sessions/{session_id}/queue', { path: { session_id: sessionId } }),
		body
	);
}

export function setSonosGroup(
	sessionId: string,
	body: SonosGroupRequest
): Promise<SonosSessionView> {
	return api.v3.PUT(
		v3('/api/v3/sonos/sessions/{session_id}/group', { path: { session_id: sessionId } }),
		body
	);
}

export function stopSonos(sessionId: string, releaseOnly = false): Promise<void> {
	return api.v3.POST(
		v3('/api/v3/sonos/sessions/{session_id}/stop', { path: { session_id: sessionId } }),
		{ release_only: releaseOnly }
	);
}
