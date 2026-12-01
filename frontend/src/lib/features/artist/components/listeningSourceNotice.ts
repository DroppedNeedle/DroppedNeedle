import type { components } from '$lib/api/v3/openapi';

type ListenSource = components['schemas']['ListenSource'];

/** What an artist section says about where its rows came from. */
export type SectionSources = Pick<
	components['schemas']['TopSongsResponse'],
	'source' | 'asked_source' | 'unavailable_sources' | 'needs_account' | 'configured'
>;

const LABEL: Record<ListenSource, string> = { listenbrainz: 'ListenBrainz' };

/** Where a person links a listening service; the page shows it as a link. */
export const SCROBBLING_PLACE = 'Profile > Scrobbling & Discovery';

/**
 * One line saying why the popular lists could not be read cleanly from
 * ListenBrainz: it is off or unavailable (switched off, not set up or
 * failing) or needs the person's own account. `null` when it answered, or
 * when nothing is set up (the lists then say so themselves).
 */
export function listeningSourceNotice(
	answers: (SectionSources | null | undefined)[]
): string | null {
	const known = answers.filter((answer): answer is SectionSources => Boolean(answer));
	if (!known.some((answer) => answer.configured)) return null;
	const asked = known[0].asked_source;
	const down = new Set(known.flatMap((answer) => answer.unavailable_sources));
	const unlinked = new Set(known.flatMap((answer) => answer.needs_account));
	if (down.has(asked)) {
		return `${LABEL[asked]} is off or unavailable. These lists may be out of date.`;
	}
	if (unlinked.has(asked)) {
		return `Link ${LABEL[asked]} under ${SCROBBLING_PLACE} to see popular songs and albums.`;
	}
	return null;
}
