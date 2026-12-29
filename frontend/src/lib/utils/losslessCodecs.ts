/**
 * Single source of truth for lossless audio container/codec identifiers across
 * the web client (formats, album receipts, quality badges, signal path, and
 * mastering spec stamps).
 */
export const LOSSLESS_CODECS: ReadonlySet<string> = new Set([
	'flac',
	'alac',
	'wav',
	'aiff',
	'aif',
	'ape',
	'wv',
	'dsf',
	'dff',
	'dsd',
	'pcm'
]);

/** Returns true when `format` names a lossless container or codec. */
export function isLosslessCodec(format: string | null | undefined): boolean {
	if (!format) return false;
	return LOSSLESS_CODECS.has(format.trim().toLowerCase());
}
