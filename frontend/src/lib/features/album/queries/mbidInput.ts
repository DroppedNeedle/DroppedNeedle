const UUID_RE = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i;
const MB_URL_RE =
	/^https?:\/\/(?:(?:www|beta)\.)?musicbrainz\.org\/(release|release-group)\/([0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})(?:[/?#].*)?$/i;

/**
 * Returns the trimmed input when it is a MusicBrainz release/release-group URL
 * or a bare UUID; returns `null` for ordinary free-text search terms.
 */
export function extractMbidInput(raw: string): string | null {
	const trimmed = raw.trim();
	if (!trimmed) return null;
	if (UUID_RE.test(trimmed)) return trimmed.toLowerCase();
	if (MB_URL_RE.test(trimmed)) return trimmed;
	return null;
}

export interface TrackCountFit {
	tone: 'success' | 'warning' | 'neutral';
	label: string;
}

/**
 * Honest track-count fit chip computed strictly from server-reported edition counts.
 * Never invents counts when MusicBrainz reported none.
 */
export function describeTrackCountFit(
	fileCount: number,
	trackCounts: number[],
	matchedReleaseTrackCount: number | null | undefined
): TrackCountFit | null {
	const fileWord = fileCount === 1 ? 'file' : 'files';
	if (matchedReleaseTrackCount != null && matchedReleaseTrackCount > 0) {
		if (matchedReleaseTrackCount === fileCount) {
			return {
				tone: 'success',
				label: `${fileCount} / ${matchedReleaseTrackCount} tracks`
			};
		}
		return {
			tone: 'warning',
			label: `${matchedReleaseTrackCount} tracks · ${fileCount} ${fileWord}`
		};
	}
	const unique = [...new Set(trackCounts.filter((n) => n > 0))].sort((a, b) => a - b);
	if (unique.length === 0) return null;
	if (unique.includes(fileCount)) {
		return {
			tone: 'success',
			label: `${fileCount} / ${fileCount} tracks`
		};
	}
	const range = unique.length === 1 ? `${unique[0]}` : `${unique[0]}-${unique[unique.length - 1]}`;
	return {
		tone: 'warning',
		label: `${range} tracks · ${fileCount} ${fileWord}`
	};
}
