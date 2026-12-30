/** An album's genres from its tracks' first genre tag, the most common first, three at most. */
export function albumGenres(tracks: readonly { genre?: string | null }[]): string[] {
	const counts = new Map<string, { label: string; count: number }>();
	for (const { genre } of tracks) {
		const label = genre?.trim();
		if (!label) continue;
		const key = label.toLowerCase();
		const entry = counts.get(key);
		if (entry) entry.count += 1;
		else counts.set(key, { label, count: 1 });
	}
	return [...counts.values()]
		.sort((a, b) => b.count - a.count)
		.slice(0, 3)
		.map((entry) => entry.label);
}
