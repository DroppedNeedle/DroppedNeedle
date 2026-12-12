/**
 * The numbers of playing a Jam in time that only a real iPhone can settle,
 * all in one place. They come from desktop Chromium and arithmetic. Each says
 * what a test on a phone would change it to.
 *
 * Two more things wait for that test and have no number. Whether the event
 * stream and the beats live on a locked phone: if they die, a listener is
 * still put right a few seconds into each song, since what runs then runs on
 * the sound itself. And whether a phone wakes once the host has paused for
 * minutes: if not, the docs have to say to open the page again.
 */

/**
 * This far off is in step, seconds. A jump silent for over 0.2 s in Safari
 * would cost more than it mends: 0.5.
 */
export const CLOSE_S = 0.25;

/**
 * The same for a song the server converts, where a jump is a conversion
 * started anew. If those starts vary by more than this there: 4.
 */
export const CLOSE_CONVERTED_S = 2;

/**
 * What a start and a jump cost before the first was seen, seconds. If a
 * start from the press is always half a second late or more: that, which
 * saves the first jump.
 */
export const FIRST_COST = { start: 0, jump: 0 };

/**
 * Sound has run this long before it is looked at, seconds. If the spot the
 * phone gives still settles by then: 2.
 */
export const SETTLED_S = 1;

/**
 * This far into a song its player went on to by itself, the host's word for
 * it is there, seconds. If a host on a locked phone gives it later: the time
 * seen, plus 2.
 */
export const ASK_S = 5;

/**
 * How far a host's player may be from where its last word puts it, seconds.
 * If an iPhone says more than two words a song: twice the jitter seen.
 */
export const SLACK_S = 0.3;
