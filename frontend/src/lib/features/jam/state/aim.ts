/**
 * How late this device is when it starts a song or goes to another spot, learned
 * from each time it did, so the next one is aimed that much ahead. What it
 * learns changes only the next move, and no move is made for its sake.
 */
import { CLOSE_S, FIRST_COST } from './phone';

/** Seconds to aim ahead, by what there is to wait for. */
export interface Cost {
	/** A song loaded anew. */
	start: number;
	/** A spot that has to be loaded, in the song that is in the player. */
	load: number;
	/** A spot that is loaded already. */
	jump: number;
}

/** The most that is made up for at once, seconds. */
const MOST_S = 5;
const within = (seconds: number) => Math.min(MOST_S, Math.max(0, seconds));

export function createAim() {
	// What each took the last two times, the latest first.
	const took = {
		start: [FIRST_COST.start, FIRST_COST.start],
		load: [FIRST_COST.start, FIRST_COST.start],
		jump: [FIRST_COST.jump, FIRST_COST.jump]
	};
	// What was done last, and how far ahead it was aimed, until its sound shows what it took.
	let made: { by: keyof Cost; ahead: number } | null = null;

	// How late the player was when last looked at; a move since then is aimed at no delay.
	let late = 0;

	return {
		/**
		 * Where sound has to be loaded, the quicker of the last two times counts. Too late is soon put
		 * right, since what comes next is being loaded; too early is not. A conversion begun anew has
		 * no such way back, so there the last time does. The first time it is aimed at the line itself,
		 * since a first start, which waits for much more, says nothing of it.
		 */
		cost(converted: boolean): Cost {
			return {
				start: Math.min(...took.start),
				load: converted ? took.load[0] : Math.min(...took.load),
				jump: took.jump[0]
			};
		},

		/** It made a move, aimed `ahead`. */
		moved(by: keyof Cost, ahead: number): void {
			made = { by, ahead };
			late = 0;
		},

		/** Nothing is to be learned from the last move: the line moved meanwhile, or the server was away. */
		forget(): void {
			made = null;
		},

		/** The player plays the line's song, `behind` seconds behind it, and its sound has run for a moment. */
		seen(behind: number): void {
			if (made) took[made.by] = [within(made.ahead + behind), took[made.by][0]];
			made = null;
			late = behind;
		},

		/**
		 * Seconds of the next song to pass over, as it is loaded ahead. A converted song starts only
		 * once the one before has ended, a little later than the host's each time. Once that is more
		 * than being in step allows, the next song begins that far in.
		 */
		passes: (): number => (late > CLOSE_S ? within(late) : 0)
	};
}
