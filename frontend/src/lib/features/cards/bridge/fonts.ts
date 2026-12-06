// Loads DroppedNeedle's local `.woff2` font files once per browser session and
// returns fresh ArrayBuffer clones ready for zero-copy transfer into each
// sealed Code Card iframe (`font-src blob: data:` + `new FontFace(...)`).

import { api } from '$lib/api/client';
import { withBasePath } from '$lib/utils/basePath';
import type { DnFontPayload } from '../runtime/protocol';

interface FontDescriptor {
	family: string;
	weight: string;
	style: string;
	unicodeRange: string;
	path: string;
}

const LATIN_RANGE =
	'U+0000-00FF, U+0131, U+0152-0153, U+02BB-02BC, U+02C6, U+02DA, U+02DC, U+0304, U+0308, U+0329, U+2000-206F, U+20AC, U+2122, U+2191, U+2193, U+2212, U+2215, U+FEFF, U+FFFD';
const LATIN_EXT_RANGE =
	'U+0100-02BA, U+02BD-02C5, U+02C7-02CC, U+02CE-02D7, U+02DD-02FF, U+0304, U+0308, U+0329, U+1D00-1DBF, U+1E00-1E9F, U+1EF2-1EFF, U+2020, U+20A0-20AB, U+20AD-20C0, U+2113, U+2C60-2C7F, U+A720-A7FF';

const LOCAL_FONTS: readonly FontDescriptor[] = [
	{
		family: 'Anton',
		weight: '400',
		style: 'normal',
		unicodeRange: LATIN_RANGE,
		path: '/fonts/anton-latin.woff2'
	},
	{
		family: 'Anton',
		weight: '400',
		style: 'normal',
		unicodeRange: LATIN_EXT_RANGE,
		path: '/fonts/anton-latinext.woff2'
	},
	{
		family: 'Inter',
		weight: '400 700',
		style: 'normal',
		unicodeRange: LATIN_RANGE,
		path: '/fonts/inter-latin.woff2'
	},
	{
		family: 'Inter',
		weight: '400 700',
		style: 'normal',
		unicodeRange: LATIN_EXT_RANGE,
		path: '/fonts/inter-latinext.woff2'
	},
	{
		family: 'IBM Plex Mono',
		weight: '400',
		style: 'normal',
		unicodeRange: LATIN_RANGE,
		path: '/fonts/ibmplexmono-400-latin.woff2'
	},
	{
		family: 'IBM Plex Mono',
		weight: '400',
		style: 'normal',
		unicodeRange: LATIN_EXT_RANGE,
		path: '/fonts/ibmplexmono-400-latinext.woff2'
	},
	{
		family: 'IBM Plex Mono',
		weight: '600',
		style: 'normal',
		unicodeRange: LATIN_RANGE,
		path: '/fonts/ibmplexmono-600-latin.woff2'
	},
	{
		family: 'IBM Plex Mono',
		weight: '600',
		style: 'normal',
		unicodeRange: LATIN_EXT_RANGE,
		path: '/fonts/ibmplexmono-600-latinext.woff2'
	}
];

let cachedFontsPromise: Promise<readonly DnFontPayload[]> | null = null;

async function fetchFontsOnce(): Promise<readonly DnFontPayload[]> {
	const results = await Promise.all(
		LOCAL_FONTS.map(async (desc): Promise<DnFontPayload | null> => {
			try {
				const res = await api.raw(withBasePath(desc.path), {
					cache: 'force-cache',
					timeoutMs: 10_000
				});
				if (!res.ok) return null;
				const buffer = await res.arrayBuffer();
				if (buffer.byteLength === 0) return null;
				return {
					family: desc.family,
					weight: desc.weight,
					style: desc.style,
					unicodeRange: desc.unicodeRange,
					buffer
				};
			} catch {
				return null;
			}
		})
	);
	return results.filter((entry): entry is DnFontPayload => entry !== null);
}

/**
 * Load DroppedNeedle's bundled fonts once per session and clone their buffers
 * so each iframe receives independent transferable `ArrayBuffer`s.
 */
export async function getTransferableCardFonts(): Promise<{
	fonts: DnFontPayload[];
	transfer: Transferable[];
}> {
	if (!cachedFontsPromise) {
		cachedFontsPromise = fetchFontsOnce().catch(() => {
			cachedFontsPromise = null;
			return [];
		});
	}
	const base = await cachedFontsPromise;
	// Do not pin partial or failed font loads forever across the session.
	if (base.length < LOCAL_FONTS.length) {
		cachedFontsPromise = null;
	}
	const fonts: DnFontPayload[] = [];
	const transfer: Transferable[] = [];
	for (const entry of base) {
		const copy = entry.buffer.slice(0);
		fonts.push({ ...entry, buffer: copy });
		transfer.push(copy);
	}
	return { fonts, transfer };
}

export function resetCardFontCache(): void {
	cachedFontsPromise = null;
}
