// The year as a story: one card per fact, in the order a person taps
// through them. Built from the review the page already holds; a card whose
// part the page would leave out is left out here too.
import { preferredAlbumCoverPath, artistArtworkPath, coverPath } from '$lib/api/covers';
import { isValidMbid } from '$lib/utils/formatting';
import type { YearReview } from '../queries/year.svelte';
import {
	MIN_LIST,
	MIN_MONTHS,
	count,
	dayTitle,
	monthName,
	monthShort,
	wholeHours,
	wholeMinutes
} from '../components/yearFormat';
import { DEFAULT_TONES } from './storyPalette';

type Album = YearReview['top_albums'][number];
type Artist = YearReview['top_artists'][number];
type Song = YearReview['top_songs'][number];

/** The story's name, on its cards. */
export const STORY_NAME = 'Needle Drop';

/** A picture on a card: the app's own image route, or none for the placeholder. */
export interface StoryArt {
	path: string | null;
	/** Seeds the placeholder's colours. */
	seed: string;
	round: boolean;
	mbid?: string | null;
	albumId?: string | null;
	localId?: string | null;
	coverAvailable?: boolean;
}

export interface StoryRow {
	rank: number;
	name: string;
	sub: string;
	art?: StoryArt;
}

/** The summary's ticket: the year's covers, lists and counts, each part in one of its colours. */
export interface StoryTicket {
	covers: StoryArt[];
	photo: StoryArt | null;
	lists: { label: string; tone: number; items: string[] }[];
	stats: { label: string; value: string; tone: number }[];
	soFar: boolean;
	/** It counts ListenBrainz listens beside the plays here. */
	listens: boolean;
}

/** One month on the month by month card: its No. 1 artist, with its photo colour ring. */
export interface StoryMonth {
	label: string;
	name: string;
	art: StoryArt;
	/** Whole minutes listened to that artist in the month; null when unknown / 0. */
	minutes: number | null;
	tone: number;
	/** The year's No. 1 artist led this month too. */
	top: boolean;
}

export interface StoryCard {
	key: string;
	/** Which of the cover palette's colours the card is printed in, 1 to 7, unless it is dark. */
	tone: number;
	/** Printed on the app's black stock instead of a colour. */
	dark?: boolean;
	kicker: string;
	headline: string;
	line?: string;
	/** Optional shorter line for the exported share PNG (omits in-app-only details). */
	shareLine?: string;
	/** The picture the card shows, on its sleeve or as a halftone/round photo. */
	art?: StoryArt;
	list?: StoryRow[];
	months?: StoryMonth[];
	/** The year's Needle Drop playlist, shown with its real covers via PlaylistMosaic. */
	playlist?: StoryPlaylist;
	ticket?: StoryTicket;
}

const plural = (n: number, word: string) => `${count(n)} ${word}${n === 1 ? '' : 's'}`;

function artistMeta(artist: Artist): string {
	const mins = wholeMinutes(artist.listened_ms);
	const plays = plural(artist.plays, 'play');
	return mins !== null ? `${count(mins)} min · ${plays}` : plays;
}

export function albumArt(album: Album): StoryArt {
	const group = album.release_group_mbid;
	const byGroup = isValidMbid(group) && group ? group : null;
	const path = album.art_missing ? null : preferredAlbumCoverPath(album.id);
	return {
		path,
		seed: !album.cover_available && byGroup ? byGroup : album.name,
		round: false,
		mbid: byGroup,
		albumId: album.id,
		coverAvailable: album.cover_available
	};
}

export function songArt(song: Song): StoryArt {
	const group = song.release_group_mbid;
	const byGroup = isValidMbid(group) && group ? group : null;
	const release = song.release_mbid;
	const byRelease = isValidMbid(release) && release ? release : null;
	const path = song.art_missing
		? null
		: song.album_id
			? preferredAlbumCoverPath(song.album_id)
			: byRelease
				? coverPath('release', byRelease)
				: byGroup && coverPath('release-group', byGroup);
	return {
		path,
		seed: byGroup ?? song.album_name ?? song.name,
		round: false,
		mbid: byGroup,
		albumId: song.album_id,
		coverAvailable: song.cover_available
	};
}

export function artistArt(artist: Artist): StoryArt {
	const mbid = isValidMbid(artist.mbid) && artist.mbid ? artist.mbid : null;
	const path = artist.art_missing
		? null
		: mbid
			? coverPath('artist', mbid, 500)
			: artist.id
				? artistArtworkPath(artist.id, 500)
				: null;
	return {
		path,
		seed: artist.mbid ?? artist.name,
		round: true,
		mbid,
		localId: artist.id
	};
}

/** The person's Needle Drop playlist, when they have one live for the viewed year. */
export interface StoryPlaylist {
	id: string;
	name: string;
	songs: number;
	coverUrls: string[];
	customCoverUrl?: string | null;
}

/**
 * The story's cards, first to last. A year under the minimum has none.
 * `tones` is the year's palette, most used first: coloured cards take
 * its colours in turn. `monthTones` is each month's artist's own colour,
 * January first; a month without one takes the palette's.
 */
export function storyCards(
	review: YearReview,
	tones: number[] = DEFAULT_TONES,
	monthTones: (number | null)[] = [],
	playlist: StoryPlaylist | null = null
): StoryCard[] {
	if (review.state === 'too_few_plays') return [];
	const cards: StoryCard[] = [];
	let plain = 0;
	const add = (card: Omit<StoryCard, 'tone'>) =>
		cards.push({
			...card,
			// Cards printed on the black stock keep the main colour for their share image.
			tone: card.dark ? (tones[0] ?? 1) : (tones[plain++ % tones.length] ?? 1)
		});
	const ranked = <T>(items: T[], row: (item: T) => Omit<StoryRow, 'rank'>) =>
		items.slice(0, 5).map((item, i) => ({ rank: i + 1, ...row(item) }));

	add({
		key: 'intro',
		kicker: review.state === 'in_progress' ? 'Your year so far' : 'Your year',
		headline: STORY_NAME,
		dark: true,
		line: `${review.year}, in music.`
	});
	const totalMins = wholeMinutes(review.listened_ms);
	const hrs = wholeHours(review.listened_ms);
	if (totalMins !== null) {
		const listeningSummary = `${plural(review.plays, 'play')} of ${plural(review.artists, 'artist')}, over ${plural(review.days_played, 'day')}.`;
		add({
			key: 'minutes',
			kicker: review.includes_listens ? 'Library listening' : 'You listened for',
			headline: plural(totalMins, review.includes_listens ? 'library minute' : 'minute'),
			line:
				hrs !== null
					? `About ${plural(hrs, review.includes_listens ? 'library hour' : 'hour')}. ${listeningSummary}`
					: listeningSummary
		});
	}

	const artist = review.top_artists[0];
	if (artist) {
		add({
			key: 'top-artist',
			kicker: 'Your No. 1 artist',
			headline: artist.name,
			dark: true,
			line: artistMeta(artist),
			art: artistArt(artist)
		});
		if (review.top_artists.length >= MIN_LIST) {
			add({
				key: 'top-artists',
				kicker: 'Most played',
				headline: 'Top artists',
				list: ranked(review.top_artists, (a) => ({
					name: a.name,
					sub: artistMeta(a),
					art: artistArt(a)
				}))
			});
		}
	}
	const song = review.top_songs[0];
	if (song) {
		add({
			key: 'top-song',
			kicker: 'Your top song',
			headline: song.name,
			line: `${song.artist_name}. You played it ${plural(song.plays, 'time')}.`,
			art: songArt(song)
		});
		if (review.top_songs.length >= MIN_LIST) {
			add({
				key: 'top-songs',
				kicker: 'On repeat',
				headline: 'Top songs',
				list: ranked(review.top_songs, (s) => ({
					name: s.name,
					sub: `${s.artist_name} · ${plural(s.plays, 'play')}`,
					art: songArt(s)
				}))
			});
		}
	}
	const album = review.top_albums[0];
	if (album) {
		add({
			key: 'top-album',
			kicker: 'Your No. 1 album',
			headline: album.name,
			line: `${album.artist_name}. ${plural(album.plays, 'play')}.`,
			art: albumArt(album)
		});
		if (review.top_albums.length >= MIN_LIST) {
			add({
				key: 'top-albums',
				kicker: 'Most spun',
				headline: 'Top albums',
				list: ranked(review.top_albums, (a) => ({
					name: a.name,
					sub: `${a.artist_name} · ${plural(a.plays, 'play')}`,
					art: albumArt(a)
				}))
			});
		}
	}
	if (review.top_genres.length >= MIN_LIST) {
		add({
			key: 'top-genres',
			kicker: 'Your top genres',
			headline: `You played ${plural(review.genres, 'genre')}`,
			dark: true,
			list: review.top_genres.map((g, i) => ({
				rank: i + 1,
				name: g.name,
				sub: plural(g.plays, 'play')
			}))
		});
	}
	const found = review.new_artists;
	if (found && found.count > 0) {
		add({
			key: 'new-artists',
			kicker: 'New to you',
			headline: plural(found.count, 'new artist'),
			line: found.first
				? `The first was ${found.first.artist.name}, on ${dayTitle(found.first.date)}.`
				: undefined,
			list: found.artists.slice(0, 3).map((a, i) => ({
				rank: i + 1,
				name: a.name,
				sub: plural(a.plays, 'play'),
				art: artistArt(a)
			}))
		});
	}
	const led = review.month_artists.filter((m) => m !== null);
	if (artist && led.length >= MIN_MONTHS) {
		const topId = artist.id ?? artist.name;
		const ledByTop = led.filter((m) => (m.id ?? m.name) === topId).length;
		add({
			key: 'by-month',
			kicker: 'Month by month',
			headline: 'Your No. 1 each month',
			line: ledByTop > 1 ? `${artist.name} led ${ledByTop} of ${led.length} months.` : undefined,
			dark: true,
			months: review.month_artists.flatMap((m, i) => {
				if (!m) return [];
				const mins = wholeMinutes(m.listened_ms);
				return [
					{
						label: monthShort(i + 1),
						name: m.name,
						art: artistArt(m),
						minutes: !review.includes_listens ? mins : null,
						tone: monthTones[i] ?? tones[i % tones.length] ?? 1,
						top: (m.id ?? m.name) === topId
					}
				];
			})
		});
	}
	const month = review.busiest_month;
	if (month && review.months.filter((n) => n > 0).length >= MIN_MONTHS) {
		add({
			key: 'month',
			kicker: 'Your biggest month',
			headline: monthName(month.month),
			line: month.album
				? `${plural(month.plays, 'play')}, with ${month.album.name} on repeat.`
				: `${plural(month.plays, 'play')}.`,
			art: month.album ? albumArt(month.album) : undefined
		});
	}
	if (playlist) {
		const countLine = `Your ${plural(playlist.songs, 'most played song')} this year.`;
		add({
			key: 'playlist',
			kicker: `Your playlist · ${review.year}`,
			headline: playlist.name,
			dark: true,
			line: `${countLine} In Playlists and your apps.`,
			shareLine: countLine,
			playlist
		});
	}
	const toneAt = (i: number) => tones[i % tones.length] ?? 1;
	const lists = [
		{ label: 'Top artists', items: review.top_artists.slice(0, 5).map((a) => a.name) },
		{ label: 'Top songs', items: review.top_songs.slice(0, 5).map((s) => s.name) },
		{ label: 'Top albums', items: review.top_albums.slice(0, 5).map((a) => a.name) },
		review.top_genres.length >= MIN_LIST
			? { label: 'Top genres', items: review.top_genres.slice(0, 5).map((g) => g.name) }
			: { label: 'New to you', items: (found?.artists ?? []).slice(0, 5).map((a) => a.name) }
	].filter((list) => list.items.length >= MIN_LIST);
	const stats = [
		totalMins !== null
			? {
					label: review.includes_listens ? 'Library min' : 'Minutes',
					value: count(totalMins)
				}
			: null,
		{ label: 'Plays', value: count(review.plays) },
		{ label: 'Songs', value: count(review.songs) },
		{ label: 'Artists', value: count(review.artists) },
		found && found.count > 0 ? { label: 'New to you', value: count(found.count) } : null,
		month ? { label: 'Top month', value: monthShort(month.month) } : null
	].filter((stat) => stat !== null);
	add({
		key: 'summary',
		kicker: 'Your year',
		headline: 'That was your year',
		dark: true,
		ticket: {
			covers: review.top_albums.length >= 4 ? review.top_albums.slice(0, 4).map(albumArt) : [],
			photo: artist ? artistArt(artist) : null,
			lists: lists.map((list, i) => ({ ...list, tone: toneAt(i) })),
			stats: stats.map((stat, i) => ({ ...stat, tone: toneAt(i) })),
			soFar: review.state === 'in_progress',
			listens: review.includes_listens
		}
	});
	return cards;
}
