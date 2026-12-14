// The player's rating floor. Off plays everything; 2 to 5 makes Next,
// Previous and a track's end pass over library tracks the listener rated
// below it, and over unrated ones when "Play unrated" is off. A track with
// no library copy can't be rated and always plays. Kept per user in this
// browser.
import type { QueueItem } from '$lib/features/player/playback/types';
import type { TrackRatings } from '$lib/features/library/queries/ratings.svelte';
import { createUserChoice } from '$lib/stores/userChoice.svelte';

export interface RatingFloor {
	/** 0 is off, else the fewest stars a track needs to play. */
	minStars: number;
	playUnrated: boolean;
}

export const FLOOR_CHOICES = [2, 3, 4, 5] as const;

const OFF: RatingFloor = { minStars: 0, playUnrated: true };

const choice = createUserChoice<RatingFloor>({
	keyPrefix: 'droppedneedle_player_rating_floor',
	fallback: OFF,
	parse: (raw) => {
		const parsed = JSON.parse(raw ?? 'null');
		const minStars = Number(parsed?.minStars);
		const valid = (FLOOR_CHOICES as readonly number[]).includes(minStars);
		return { minStars: valid ? minStars : 0, playUnrated: parsed?.playUnrated !== false };
	}
});

/** The library track id of a queue item: its own, or its library copy's. */
export function libraryTrackId(item: QueueItem | undefined): string | null {
	if (!item) return null;
	return item.sourceIds?.local ?? (item.sourceType === 'local' ? item.trackSourceId : null);
}

/**
 * The stars that make the floor pass over `item`, or null when it plays.
 * Unrated is 0. A track whose rating isn't read yet plays.
 */
export function skippedRating(
	floor: RatingFloor,
	ratings: TrackRatings | null,
	item: QueueItem | undefined
): number | null {
	if (floor.minStars === 0 || ratings === null) return null;
	const id = libraryTrackId(item);
	if (id === null) return null;
	const stars = ratings.get(id);
	if (stars === undefined) return null;
	if (stars === 0) return floor.playUnrated ? null : 0;
	return stars < floor.minStars ? stars : null;
}

export const skipByRating = {
	get floor(): RatingFloor {
		return choice.value;
	},

	get on(): boolean {
		return choice.value.minStars > 0;
	},

	setMinStars(minStars: number): void {
		choice.set({ ...choice.value, minStars });
	},

	setPlayUnrated(playUnrated: boolean): void {
		choice.set({ ...choice.value, playUnrated });
	},

	turnOff(): void {
		choice.set({ ...choice.value, minStars: 0 });
	}
};
