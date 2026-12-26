/** An album's genres from its tracks' first genre tag, the most common first, three at most. */
export function albumGenres(tracks: readonly { genre?: string | null }[]): string[] {
	const counts = new Map<string, number>();
	for (const { genre } of tracks) if (genre) counts.set(genre, (counts.get(genre) ?? 0) + 1);
	return [...counts]
		.sort(([, a], [, b]) => b - a)
		.slice(0, 3)
		.map(([genre]) => genre);
}
