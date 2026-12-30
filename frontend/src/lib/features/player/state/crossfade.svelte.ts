// What the web player does between songs. Crossfade is off (0) or 2 to 12
// seconds; "smart fades" starts the next song where this one fades out, the
// crossfade being the longest a fade can be; "inside albums" decides whether
// songs that follow each other on one album blend too, else they play
// straight through; "even out volume" plays every song at a similar
// loudness. Kept per user in this browser.
import { MIN_FADE_S } from '$lib/features/player/playback/fadeWindow';
import { createUserChoice } from '$lib/stores/userChoice.svelte';

export interface BetweenSongs {
	/** 0 is off, else how long one song blends into the next. */
	seconds: number;
	/** Blend where the song fades out, when the server measured where that is. */
	smart: boolean;
	insideAlbums: boolean;
	evenOutVolume: boolean;
}

/** How one song goes into the next. */
export type Fade = Pick<BetweenSongs, 'seconds' | 'smart' | 'insideAlbums'>;

export const CROSSFADE_MAX_S = 12;
export const CROSSFADE_STEP_S = MIN_FADE_S;

const DEFAULTS: BetweenSongs = {
	seconds: 0,
	smart: true,
	insideAlbums: false,
	evenOutVolume: true
};

function isChoice(seconds: number): boolean {
	return (
		Number.isInteger(seconds) &&
		seconds >= 0 &&
		seconds <= CROSSFADE_MAX_S &&
		seconds % CROSSFADE_STEP_S === 0
	);
}

const choice = createUserChoice<BetweenSongs>({
	keyPrefix: 'droppedneedle_player_crossfade',
	fallback: DEFAULTS,
	parse: (raw) => {
		const parsed = JSON.parse(raw ?? 'null');
		const seconds = Number(parsed?.seconds);
		return {
			seconds: isChoice(seconds) ? seconds : DEFAULTS.seconds,
			smart: parsed?.smart !== false,
			insideAlbums: parsed?.insideAlbums === true,
			evenOutVolume: parsed?.evenOutVolume !== false
		};
	}
});

class Crossfade {
	// Another player's, while this one plays along with it.
	#borrowed = $state.raw<Fade | null>(null);

	get settings(): BetweenSongs {
		return choice.value;
	}

	/** What the player goes by: the person's own settings, or a fade borrowed for a while. */
	get inForce(): Fade {
		return this.#borrowed ?? choice.value;
	}

	/** Plays with another player's fade until null gives it back. Their own settings stay as they are. */
	borrow(fade: Fade | null): void {
		this.#borrowed = fade;
	}

	get seconds(): number {
		return choice.value.seconds;
	}

	get smart(): boolean {
		return choice.value.smart;
	}

	get insideAlbums(): boolean {
		return choice.value.insideAlbums;
	}

	get evenOutVolume(): boolean {
		return choice.value.evenOutVolume;
	}

	setSeconds(seconds: number): void {
		if (isChoice(seconds)) choice.set({ ...choice.value, seconds });
	}

	setSmart(smart: boolean): void {
		choice.set({ ...choice.value, smart });
	}

	setInsideAlbums(insideAlbums: boolean): void {
		choice.set({ ...choice.value, insideAlbums });
	}

	setEvenOutVolume(evenOutVolume: boolean): void {
		choice.set({ ...choice.value, evenOutVolume });
	}
}

export const crossfade = new Crossfade();
