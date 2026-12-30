/**
 * How many tracks the library holds of an album: "4/12 tracks" while
 * tracks of the album's edition are missing, else "12 tracks". `mine` is how
 * many of them the caller has when that is fewer: "9 of 12 tracks".
 */
export function trackCountLabel(
	held: number,
	expected?: number | null,
	mine?: number | null
): string {
	if (mine != null) return `${mine} of ${held} ${held === 1 ? 'track' : 'tracks'}`;
	if (expected && held < expected)
		return `${held}/${expected} ${expected === 1 ? 'track' : 'tracks'}`;
	return `${held} ${held === 1 ? 'track' : 'tracks'}`;
}
