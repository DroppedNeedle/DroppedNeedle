import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';

// How long the player waits to hear why a stream failed. The server waits up
// to 5 s for a free slot before it answers that it is busy, so this is longer.
const ASK_TIMEOUT_MS = 8_000;
// How long it waits to hear whether the server answers anything at all.
const PROBE_TIMEOUT_MS = 5_000;
// Every answer of the server's own carries it; a proxy's page does not.
const REQUEST_ID_HEADER = 'x-request-id';

/** What the player says about a track the server refused, after the track's name. */
export const REFUSAL_SAYS = {
	media_server_down: "your media server isn't answering",
	missing: "the file isn't there",
	refused: "the server couldn't send it"
} as const;

/** A refusal the player names. */
export type SaidRefusal = keyof typeof REFUSAL_SAYS;

/**
 * Why the server would not send a stream: one the player names, a conversion
 * it is not making, or trouble of its own that says nothing about the track.
 */
export type StreamRefusal = SaidRefusal | 'not_converting' | 'unreachable' | 'busy';

export function isSaidRefusal(value: string): value is SaidRefusal {
	return Object.hasOwn(REFUSAL_SAYS, value);
}

/**
 * Why the server refused a stream the audio element could not play, or null
 * when it sends the stream, so the browser could not read it. The element
 * reads a refusal the same as a file it cannot decode, so the same address is
 * asked again with a HEAD. That answer has no body, so its status says which:
 * the stream routes give each refusal its own (502 is a media server failing
 * the read, 409 a format asked for while the server is not converting).
 */
export async function askWhyRefused(
	url: string,
	mediaServer: boolean
): Promise<StreamRefusal | null> {
	const answer = await api.head(url, { timeoutMs: ASK_TIMEOUT_MS }).catch(() => null);
	// While the server is away a proxy answers for it, with any status: Traefik says
	// 502, then nothing, then 404. So without the server's mark it is asked for more.
	const marked = answer?.headers.has(REQUEST_ID_HEADER);
	if (!marked && !(await serverAnswers())) return 'unreachable';
	// The server is there, so the trouble is this track: its file may be on a disk that hangs.
	if (!answer) return 'refused';
	// A status with no mark is still the server's own here: some proxies strip headers.
	const { status } = answer;
	if (status < 300) return null;
	if (status === 404) return 'missing';
	if (status === 409) return 'not_converting';
	if (status === 429 || status === 503) return 'busy';
	if (status === 502 && mediaServer) return 'media_server_down';
	return 'refused';
}

/** Whether the server answers at all, with something only it can say. */
export async function serverAnswers(): Promise<boolean> {
	try {
		await api.v3.GET(v3('/api/v3/version'), { timeoutMs: PROBE_TIMEOUT_MS });
		return true;
	} catch {
		return false;
	}
}
