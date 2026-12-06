// The Studio's starting points. Each is a whole card that reads the
// viewer's own library, so its tile shows real music; Gap hunter starts on
// the artist the library holds most albums by.
import type { BoardWidth } from '$lib/ui/board/layout';
import type { CardSettingValue, CardStock } from '../queries/cards.svelte';
import { blankDefinition, type VisualBlock, type VisualCardDefinition } from '../visual/document';

export type TemplateId = 'pick' | 'crate' | 'gap' | 'lossless' | 'repeat' | 'notice' | 'blank';

/** A card ready to edit: its title, stock, the size it is placed at and its document. */
export interface StudioStart {
	title: string;
	stock: CardStock;
	width: BoardWidth;
	rows: number;
	definition: VisualCardDefinition;
}

export interface TemplateContext {
	/** The artist the library holds most albums by. */
	artist: { id: string; name: string } | null;
}

export interface StudioTemplate {
	id: TemplateId;
	label: string;
	line: string;
	/** Only an admin arranging the house layout is offered it. */
	houseOnly?: boolean;
	build: (context: TemplateContext) => StudioStart;
}

const b = (id: string, kind: VisualBlock['kind'], rest: Omit<VisualBlock, 'id' | 'kind'> = {}) => ({
	id,
	kind,
	...rest
});

export const TEMPLATES: readonly StudioTemplate[] = [
	{
		id: 'pick',
		label: 'Pick of the day',
		line: 'One album from your library, a new one each day.',
		build: () => ({
			title: 'Pick of the day',
			stock: 'plain',
			width: 'half',
			rows: 1,
			definition: {
				version: 1,
				sources: [
					{ id: 'a', read: 'library.albums', params: { limit: 1, sort: 'random', changes: 'day' } }
				],
				bands: [
					{
						id: 'band1',
						ratio: '1:2',
						columns: [
							{ blocks: [b('k1', 'cover', { source: 'a', options: { size: 'lg' } })] },
							{
								blocks: [
									b('k2', 'kicker', { text: 'Pick of the day' }),
									b('k3', 'headline', { source: 'a', field: 'title' }),
									b('k4', 'kicker', { source: 'a', field: 'artist' }),
									b('k5', 'tags', { source: 'a' }),
									b('k6', 'buttons', { source: 'a', options: { first: 'play', second: 'open' } })
								]
							}
						]
					}
				]
			}
		})
	},
	{
		id: 'crate',
		label: 'Crate dig',
		line: 'The album you have played least lately.',
		build: () => ({
			title: 'Crate dig',
			stock: 'bordered',
			width: 'half',
			rows: 1,
			definition: {
				version: 1,
				sources: [{ id: 'a', read: 'library.albums', params: { limit: 1, sort: 'rediscover' } }],
				bands: [
					{
						id: 'band1',
						ratio: '1:2',
						columns: [
							{ blocks: [b('k1', 'cover', { source: 'a', options: { size: 'md' } })] },
							{
								blocks: [
									b('k2', 'kicker', { text: 'Crate dig' }),
									b('k3', 'headline', { source: 'a', field: 'title' }),
									b('k4', 'kicker', { source: 'a', field: 'artist' }),
									b('k5', 'note', { text: 'Not played in a while.' }),
									b('k6', 'buttons', { source: 'a', options: { first: 'play', second: 'open' } })
								]
							}
						]
					}
				]
			}
		})
	},
	{
		id: 'gap',
		label: 'Gap hunter',
		line: "One artist's albums, with the ones you're missing.",
		build: ({ artist }) => {
			const params: Record<string, CardSettingValue> = artist ? { artist_id: artist.id } : {};
			const label = artist ? { label: artist.name } : {};
			return {
				title: 'Gap hunter',
				stock: 'plain',
				width: 'half',
				rows: 2,
				definition: {
					version: 1,
					sources: [
						{ id: 'a', read: 'library.artist_albums', params: { ...params, limit: 12 }, ...label },
						{ id: 'b', read: 'library.artist_gap', params: { ...params, limit: 3 }, ...label }
					],
					bands: [
						{
							id: 'band1',
							ratio: '1',
							columns: [
								{
									blocks: [
										b('k1', 'kicker', { text: 'Gap hunter' }),
										b('k2', 'headline', { source: 'a', field: 'artist' }),
										b('k3', 'meter', { source: 'a', field: 'gap' })
									]
								}
							]
						},
						{
							id: 'band2',
							ratio: '1',
							columns: [
								{
									blocks: [
										b('k4', 'kicker', { text: 'Missing' }),
										b('k5', 'shelf', { source: 'b' })
									]
								}
							]
						}
					]
				}
			};
		}
	},
	{
		id: 'lossless',
		label: 'Lossless ticket',
		line: 'How much of your library is lossless.',
		build: () => ({
			title: 'Lossless ticket',
			stock: 'plain',
			width: 'quarter',
			rows: 1,
			definition: {
				version: 1,
				sources: [{ id: 'a', read: 'library.stats', params: {} }],
				bands: [
					{
						id: 'band1',
						ratio: '1',
						columns: [
							{
								blocks: [
									b('k1', 'kicker', { text: 'My library' }),
									b('k2', 'figure', { source: 'a', field: 'lossless' }),
									b('k3', 'meter', { source: 'a', field: 'lossless' })
								]
							}
						]
					}
				]
			}
		})
	},
	{
		id: 'repeat',
		label: 'On repeat',
		line: 'Your top albums this month, numbered.',
		build: () => ({
			title: 'On repeat',
			stock: 'plain',
			width: 'half',
			rows: 2,
			definition: {
				version: 1,
				sources: [{ id: 'a', read: 'listening.top_albums', params: { limit: 5 } }],
				bands: [
					{
						id: 'band1',
						ratio: '1',
						columns: [
							{
								blocks: [
									b('k1', 'kicker', { text: 'On repeat' }),
									b('k2', 'headline', { text: 'Top albums this month' }),
									b('k3', 'shelf', { source: 'a' })
								]
							}
						]
					}
				]
			}
		})
	},
	{
		id: 'notice',
		label: 'House notice',
		line: 'A note for everyone on this server.',
		houseOnly: true,
		build: () => ({
			title: 'House notice',
			stock: 'torn',
			width: 'half',
			rows: 1,
			definition: {
				version: 1,
				sources: [],
				bands: [
					{
						id: 'band1',
						ratio: '1',
						columns: [
							{
								blocks: [
									b('k1', 'kicker', { text: 'From the house' }),
									b('k2', 'headline', { text: 'Write your notice here' }),
									b('k3', 'note', { text: 'Change these words on the Inspector tab.' })
								]
							}
						]
					}
				]
			}
		})
	},
	{
		id: 'blank',
		label: 'Blank',
		line: 'One empty band to build on.',
		build: () => ({
			title: 'New card',
			stock: 'plain',
			width: 'half',
			rows: 1,
			definition: blankDefinition()
		})
	}
];

export function templateById(id: TemplateId): StudioTemplate {
	return (
		TEMPLATES.find((template) => template.id === id) ??
		(TEMPLATES[TEMPLATES.length - 1] as StudioTemplate)
	);
}
