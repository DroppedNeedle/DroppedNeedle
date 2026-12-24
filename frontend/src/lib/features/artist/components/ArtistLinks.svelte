<script lang="ts" module>
	// Brand marks drawn on a 24x24 grid: a fill colour and the path data.
	const BRAND_ICONS: Record<string, { fill: string; paths: string[] }> = {
		Spotify: {
			fill: '#1DB954',
			paths: [
				'M12 0C5.4 0 0 5.4 0 12s5.4 12 12 12 12-5.4 12-12S18.66 0 12 0zm5.521 17.34c-.24.359-.66.48-1.021.24-2.82-1.74-6.36-2.101-10.561-1.141-.418.122-.779-.179-.899-.539-.12-.421.18-.78.54-.9 4.56-1.021 8.52-.6 11.64 1.32.42.18.479.659.301 1.02zm1.44-3.3c-.301.42-.841.6-1.262.3-3.239-1.98-8.159-2.58-11.939-1.38-.479.12-1.02-.12-1.14-.6-.12-.48.12-1.021.6-1.141C9.6 9.9 15 10.561 18.72 12.84c.361.181.54.78.241 1.2zm.12-3.36C15.24 8.4 8.82 8.16 5.16 9.301c-.6.179-1.2-.181-1.38-.721-.18-.601.18-1.2.72-1.381 4.26-1.26 11.28-1.02 15.721 1.621.539.3.719 1.02.419 1.56-.299.421-1.02.599-1.559.3z'
			]
		},
		'Apple Music': {
			fill: '#FA243C',
			paths: [
				'M23.994 6.124a9.23 9.23 0 0 0-.24-2.19c-.317-1.31-1.062-2.31-2.18-3.043A5.022 5.022 0 0 0 19.7.28a10.49 10.49 0 0 0-2.1-.17c-.36-.01-.71-.01-1.06-.01H7.44c-.35 0-.7 0-1.05.01-.71.01-1.42.04-2.13.18-.7.13-1.36.36-1.95.73-1.12.72-1.87 1.71-2.18 3.04-.17.72-.26 1.45-.28 2.19-.01.3-.01.59-.02.89V17.1c0 .29 0 .59.02.89.02.74.11 1.47.28 2.19.31 1.33 1.06 2.32 2.18 3.04.59.37 1.24.6 1.95.73.71.14 1.42.17 2.13.18.36.01.71.01 1.06.01h9.5c.35 0 .7 0 1.06-.01.71-.01 1.42-.04 2.13-.18.7-.13 1.36-.36 1.95-.73 1.12-.72 1.87-1.71 2.18-3.04.17-.72.26-1.45.28-2.19.01-.3.01-.59.02-.89V6.9c0-.3 0-.6-.02-.78zM17.87 17.21c-.23.64-.52 1.2-.96 1.7-.37.41-.83.7-1.36.86-.32.1-.65.13-.98.11-.42-.02-.83-.12-1.23-.29-.83-.36-1.62-.36-2.45 0-.42.18-.84.28-1.28.3-.31.01-.62-.02-.92-.12-.7-.22-1.23-.67-1.62-1.27-.36-.54-.6-1.14-.77-1.76-.26-.93-.36-1.88-.3-2.84.04-.7.17-1.38.43-2.03.33-.83.83-1.5 1.53-1.99.56-.39 1.19-.59 1.88-.6.46-.01.91.08 1.34.25.34.13.67.27 1.02.32.26.04.52-.02.76-.1.47-.17.92-.37 1.39-.5.44-.12.88-.18 1.33-.12.83.11 1.54.44 2.09 1.1.08.09.07.12-.02.19-.55.38-.95.88-1.17 1.52-.29.88-.22 1.73.2 2.53.19.36.44.67.74.93.08.07.07.1.03.18z'
			]
		},
		YouTube: {
			fill: '#FF0000',
			paths: [
				'M23.498 6.186a3.016 3.016 0 0 0-2.122-2.136C19.505 3.545 12 3.545 12 3.545s-7.505 0-9.377.505A3.017 3.017 0 0 0 .502 6.186C0 8.07 0 12 0 12s0 3.93.502 5.814a3.016 3.016 0 0 0 2.122 2.136c1.871.505 9.376.505 9.376.505s7.505 0 9.377-.505a3.015 3.015 0 0 0 2.122-2.136C24 15.93 24 12 24 12s0-3.93-.502-5.814zM9.545 15.568V8.432L15.818 12l-6.273 3.568z'
			]
		},
		Bandcamp: {
			fill: '#1DA0C3',
			paths: ['M0 18.75l7.437-13.5H24l-7.438 13.5z']
		},
		SoundCloud: {
			fill: '#FF5500',
			paths: [
				'M1.175 12.225a.562.562 0 0 0-.55.622l.3 2.066-.3 2.018a.554.554 0 0 0 .55.615.56.56 0 0 0 .56-.615l.348-2.018-.347-2.066a.565.565 0 0 0-.561-.622zm2.6-1.6c-.273 0-.502.228-.523.49l-.36 3.2.36 3.076c.02.26.25.487.523.487.277 0 .503-.227.527-.487l.41-3.076-.41-3.2c-.024-.262-.25-.49-.527-.49zm2.633-1.5c-.326 0-.575.267-.598.567l-.324 3.4.324 3.15c.023.3.272.567.598.567.323 0 .574-.267.597-.567l.37-3.15-.37-3.4c-.023-.3-.274-.567-.597-.567zm2.607-.7c-.373 0-.636.31-.657.636l-.286 3.6.286 3.197c.021.326.284.636.657.636.372 0 .633-.31.656-.636l.326-3.197-.326-3.6c-.023-.326-.284-.636-.656-.636zm2.664-.5c-.419 0-.688.348-.709.692l-.249 3.8.249 3.228c.021.345.29.692.709.692.42 0 .688-.347.71-.692l.285-3.228-.285-3.8c-.022-.344-.29-.692-.71-.692zm2.575-.5c-.465 0-.74.388-.76.755l-.211 3.99.211 3.258c.02.368.295.755.76.755.468 0 .74-.387.762-.755l.242-3.258-.242-3.99c-.022-.367-.294-.755-.762-.755zm3.828.326c-.2-.062-.413-.098-.636-.098-.658 0-1.254.276-1.685.72-.43.445-.673 1.04-.673 1.702l-.001 4.71v.013c0 .72.282 1.37.74 1.85.46.48 1.093.776 1.792.776h7.874c1.303 0 2.362-1.06 2.362-2.368V12.38c0-2.73-2.222-4.954-4.953-4.954a4.94 4.94 0 0 0-2.82.875z'
			]
		},
		Deezer: {
			fill: '#A238FF',
			paths: [
				'M18.81 4.16v3.03H24V4.16h-5.19zM6.27 8.38v3.027h5.19V8.38H6.27zm6.27 0v3.027h5.19V8.38h-5.19zm6.27 0v3.027H24V8.38h-5.19zM6.27 12.59v3.03h5.19v-3.03H6.27zm6.27 0v3.03h5.19v-3.03h-5.19zm6.27 0v3.03H24v-3.03h-5.19zM0 16.81v3.03h5.19v-3.03H0zm6.27 0v3.03h5.19v-3.03H6.27zm6.27 0v3.03h5.19v-3.03h-5.19zm6.27 0v3.03H24v-3.03h-5.19z'
			]
		},
		Tidal: {
			fill: 'currentColor',
			paths: [
				'M12.012 3.992L8.008 7.996 4.004 3.992 0 7.996 4.004 12l4.004-4.004L12.012 12l4.004-4.004L12.012 3.992zM16.042 7.996l3.979-3.979L24 7.996l-3.979 3.979-3.979-3.979z'
			]
		},
		Amazon: {
			fill: '#FF9900',
			paths: [
				'M.045 18.02c.072-.116.187-.124.348-.022 2.344 1.474 4.882 2.21 7.613 2.21 1.86 0 3.636-.346 5.328-1.04.476-.196.9-.39 1.27-.583.177-.09.332-.035.465.166a.91.91 0 0 1 .07.148c.14.36-.04.596-.543.706-2.672.725-5.347.725-7.93 0C4.54 18.91 2.43 17.967.614 16.42c-.223-.19-.353-.158-.39.097-.027.176-.003.327.076.455l.043.053-.298-.005zM21.144 16.2c-.2-.26-.49-.345-.927-.258-.398.077-.788.17-1.17.278a.638.638 0 0 0-.375.27c-.043.07-.022.13.064.18a.838.838 0 0 0 .254.106c.646.176 1.152.38 1.518.61.27.168.39.378.355.625-.036.26-.18.385-.432.375-.36-.014-.73-.137-1.107-.368L18.35 17.4c-.225-.135-.497-.24-.816-.315-.132-.032-.24.012-.33.128-.09.115-.12.24-.088.378.033.14.1.26.2.36.44.35.91.6 1.41.75.4.12.83.17 1.29.14.46-.03.87-.14 1.23-.34.36-.2.59-.48.69-.83.1-.36.03-.74-.2-1.14-.06-.1-.14-.19-.24-.27l-.38-.32z',
				'M14.7 7.696c0-1.078-.31-1.972-.93-2.68C13.15 4.306 12.334 3.95 11.32 3.95c-1.06 0-1.9.37-2.52 1.11-.62.74-.93 1.63-.93 2.68v.47c0 1.063.317 1.945.95 2.648.633.703 1.462 1.054 2.487 1.054 1.075 0 1.907-.368 2.497-1.103.59-.736.886-1.634.886-2.695v-.42zm-1.39 0v.425c0 .735-.183 1.32-.55 1.753-.367.432-.862.648-1.486.648-.636 0-1.14-.216-1.51-.648-.37-.434-.554-1.018-.554-1.753v-.425c0-.71.19-1.283.57-1.72.38-.436.87-.654 1.47-.654.624 0 1.123.218 1.497.654.374.437.56 1.01.56 1.72z'
			]
		},
		Instagram: {
			fill: '#E4405F',
			paths: [
				'M12 0C8.74 0 8.333.015 7.053.072 5.775.132 4.905.333 4.14.63c-.789.306-1.459.717-2.126 1.384S.935 3.35.63 4.14C.333 4.905.131 5.775.072 7.053.012 8.333 0 8.74 0 12s.015 3.667.072 4.947c.06 1.277.261 2.148.558 2.913.306.788.717 1.459 1.384 2.126.667.666 1.336 1.079 2.126 1.384.766.296 1.636.499 2.913.558C8.333 23.988 8.74 24 12 24s3.667-.015 4.947-.072c1.277-.06 2.148-.262 2.913-.558.788-.306 1.459-.718 2.126-1.384.666-.667 1.079-1.335 1.384-2.126.296-.765.499-1.636.558-2.913.06-1.28.072-1.687.072-4.947s-.015-3.667-.072-4.947c-.06-1.277-.262-2.149-.558-2.913-.306-.789-.718-1.459-1.384-2.126C21.319 1.347 20.651.935 19.86.63c-.765-.297-1.636-.499-2.913-.558C15.667.012 15.26 0 12 0zm0 2.16c3.203 0 3.585.016 4.85.071 1.17.055 1.805.249 2.227.415.562.217.96.477 1.382.896.419.42.679.819.896 1.381.164.422.36 1.057.413 2.227.057 1.266.07 1.646.07 4.85s-.015 3.585-.074 4.85c-.061 1.17-.256 1.805-.421 2.227-.224.562-.479.96-.899 1.382-.419.419-.824.679-1.38.896-.42.164-1.065.36-2.235.413-1.274.057-1.649.07-4.859.07-3.211 0-3.586-.015-4.859-.074-1.171-.061-1.816-.256-2.236-.421-.569-.224-.96-.479-1.379-.899-.421-.419-.69-.824-.9-1.38-.165-.42-.359-1.065-.42-2.235-.045-1.26-.061-1.649-.061-4.844 0-3.196.016-3.586.061-4.861.061-1.17.255-1.814.42-2.234.21-.57.479-.96.9-1.381.419-.419.81-.689 1.379-.898.42-.166 1.051-.361 2.221-.421 1.275-.045 1.65-.06 4.859-.06l.045.03zm0 3.678a6.162 6.162 0 1 0 0 12.324 6.162 6.162 0 1 0 0-12.324zM12 16c-2.21 0-4-1.79-4-4s1.79-4 4-4 4 1.79 4 4-1.79 4-4 4zm7.846-10.405a1.441 1.441 0 1 1-2.882 0 1.441 1.441 0 0 1 2.882 0z'
			]
		},
		Twitter: {
			fill: 'currentColor',
			paths: [
				'M18.244 2.25h3.308l-7.227 8.26 8.502 11.24H16.17l-5.214-6.817L4.99 21.75H1.68l7.73-8.835L1.254 2.25H8.08l4.713 6.231zm-1.161 17.52h1.833L7.084 4.126H5.117z'
			]
		},
		Facebook: {
			fill: '#1877F2',
			paths: [
				'M24 12.073c0-6.627-5.373-12-12-12s-12 5.373-12 12c0 5.99 4.388 10.954 10.125 11.854v-8.385H7.078v-3.47h3.047V9.43c0-3.007 1.792-4.669 4.533-4.669 1.312 0 2.686.235 2.686.235v2.953H15.83c-1.491 0-1.956.925-1.956 1.874v2.25h3.328l-.532 3.47h-2.796v8.385C19.612 23.027 24 18.062 24 12.073z'
			]
		},
		Wikipedia: {
			fill: 'currentColor',
			paths: [
				'M12.09 13.119c-.936 1.932-2.217 4.548-2.853 5.728-.616 1.074-1.127.931-1.532.029-1.406-3.321-4.293-9.144-5.651-12.409-.251-.601-.441-.987-.619-1.139-.181-.15-.554-.24-1.122-.271C.103 5.033 0 4.982 0 4.898v-.455l.052-.045c.924-.005 5.401 0 5.401 0l.051.045v.434c0 .119-.075.176-.225.176l-.564.031c-.485.029-.727.164-.727.436 0 .135.053.33.166.601 1.082 2.646 4.818 10.521 4.818 10.521l2.681-5.249-2.12-4.25c-.324-.654-.6-1.065-.831-1.234-.23-.168-.61-.27-1.143-.3a.27.27 0 0 1-.252-.271v-.464l.051-.044h4.935l.051.045v.434c0 .119-.074.176-.225.176l-.465.031c-.414.029-.621.169-.621.421 0 .12.062.314.175.572l1.326 2.963 1.459-2.679c.154-.283.232-.52.232-.713 0-.27-.191-.407-.574-.436l-.533-.031c-.146 0-.22-.065-.22-.196V4.9l.052-.044s3.153-.002 4.272-.002l.051.044v.455c0 .119-.075.176-.225.176l-.363.017c-.544.029-.889.202-1.034.529l-2.32 4.318 2.443 4.972s3.473-7.963 4.301-9.404c.27-.481.4-.845.4-1.095 0-.254-.165-.39-.501-.42l-.545-.037c-.15 0-.224-.063-.224-.189v-.457l.051-.045h3.834l.051.045v.454c0 .12-.074.177-.224.177-1.033.06-1.677.755-2.27 1.977L14.8 13.424l-.012.025-2.7-5.33z'
			]
		},
		'Last.fm': {
			fill: '#D51007',
			paths: [
				'M10.584 17.21l-.88-2.392s-1.43 1.594-3.573 1.594c-1.897 0-3.244-1.649-3.244-4.288 0-3.382 1.704-4.591 3.381-4.591 2.42 0 3.189 1.567 3.849 3.574l.88 2.749c.88 2.666 2.529 4.81 7.284 4.81 3.409 0 5.718-1.044 5.718-3.793 0-2.227-1.265-3.381-3.63-3.931l-1.758-.385c-1.21-.275-1.567-.77-1.567-1.594 0-.934.742-1.484 1.952-1.484 1.32 0 2.034.495 2.144 1.677l2.749-.33c-.22-2.474-1.924-3.492-4.729-3.492-2.474 0-4.893.935-4.893 3.932 0 1.87.907 3.051 3.189 3.601l1.87.44c1.402.33 1.869.907 1.869 1.704 0 1.017-.99 1.43-2.86 1.43-2.776 0-3.932-1.457-4.59-3.464l-.907-2.75c-1.155-3.573-2.997-4.893-6.653-4.893C2.144 5.333 0 7.89 0 12.233c0 4.18 2.144 6.434 5.993 6.434 3.106 0 4.591-1.457 4.591-1.457z'
			]
		}
	};
</script>

<script lang="ts">
	import { Globe } from 'lucide-svelte';
	import DiscogsIcon from '$lib/media/icons/DiscogsIcon.svelte';
	import MusicBrainzIcon from '$lib/media/icons/MusicBrainzIcon.svelte';
	import type { components } from '$lib/api/v3/openapi';
	import { outsideLink } from '$lib/ui/outsideLink';
	import IconButton from '$lib/ui/IconButton.svelte';

	type ExternalLink = components['schemas']['ExternalLink'];

	interface Props {
		links: ExternalLink[];
		/** The artist's MusicBrainz page, first in the Info list. */
		musicbrainzUrl?: string | null;
	}

	let { links, musicbrainzUrl = null }: Props = $props();

	// Client-side detection mirrors backend _PLATFORM_PATTERNS for cache resilience.
	// When backend has correct categories, these act as a safety net for stale cached data.
	const PLATFORM_PATTERNS: [string, string, string][] = [
		['spotify.com', 'Spotify', 'music'],
		['music.apple.com', 'Apple Music', 'music'],
		['youtube.com', 'YouTube', 'music'],
		['youtu.be', 'YouTube', 'music'],
		['bandcamp.com', 'Bandcamp', 'music'],
		['soundcloud.com', 'SoundCloud', 'music'],
		['deezer.com', 'Deezer', 'music'],
		['tidal.com', 'Tidal', 'music'],
		['amazon.com', 'Amazon', 'music'],
		['instagram.com', 'Instagram', 'social'],
		['twitter.com', 'Twitter', 'social'],
		['//x.com', 'Twitter', 'social'],
		['facebook.com', 'Facebook', 'social'],
		['last.fm', 'Last.fm', 'info'],
		['wikipedia.org', 'Wikipedia', 'info'],
		['discogs.com', 'Discogs', 'info']
	];

	const ALLOWED_LABELS = new Set([
		'Spotify',
		'Apple Music',
		'YouTube',
		'Bandcamp',
		'SoundCloud',
		'Deezer',
		'Tidal',
		'Amazon',
		'Instagram',
		'Twitter',
		'Facebook',
		'Official Website',
		'Wikipedia',
		'Discogs',
		'Last.fm'
	]);

	function detectPlatform(url: string, type: string): [string, string] | null {
		const lower = url.toLowerCase();
		for (const [pattern, label, category] of PLATFORM_PATTERNS) {
			if (lower.includes(pattern)) return [label, category];
		}
		if (type === 'official homepage') return ['Official Website', 'info'];
		return null;
	}

	const CATEGORY_ORDER = ['music', 'social', 'info'] as const;

	const CATEGORY_LABELS: Record<string, string> = {
		music: 'Listen on',
		social: 'Social',
		info: 'Info'
	};

	let groupedLinks = $derived.by(() => {
		const groups: Record<string, ExternalLink[]> = {};
		// eslint-disable-next-line svelte/prefer-svelte-reactivity
		const seen = new Set<string>();

		for (const link of links) {
			if (!outsideLink(link.url)) continue;
			const detected = detectPlatform(link.url, link.type);
			const label = detected ? detected[0] : link.label;
			const category = detected ? detected[1] : (link.category ?? 'other');

			if (!ALLOWED_LABELS.has(label) || seen.has(label)) continue;
			seen.add(label);

			const resolved = { ...link, label, category };
			if (!groups[category]) groups[category] = [];
			groups[category].push(resolved);
		}

		return CATEGORY_ORDER.filter((c) => groups[c]?.length).map((c) => ({
			category: c,
			label: CATEGORY_LABELS[c] || c,
			links: groups[c]
		}));
	});

	// Info pages as a list, then social and listening sites as rows of marks.
	const rows = $derived(groupedLinks.filter((group) => group.category === 'info'));
	const marks = $derived(
		(['social', 'music'] as const).flatMap((c) => groupedLinks.filter((g) => g.category === c))
	);
</script>

{#snippet brand(label: string, size: string)}
	{@const icon = BRAND_ICONS[label]}
	{#if icon}
		<svg viewBox="0 0 24 24" class={size} fill={icon.fill} aria-hidden="true">
			{#each icon.paths as d (d)}
				<path {d} />
			{/each}
		</svg>
	{:else if label === 'Discogs'}
		<DiscogsIcon class={size} />
	{:else}
		<Globe class={size} aria-hidden="true" />
	{/if}
{/snippet}

{#if musicbrainzUrl || rows.length > 0 || marks.length > 0}
	<div class="dn-artist-links">
		{#if musicbrainzUrl || rows.length > 0}
			<ul class="dn-artist-links__list">
				{#if musicbrainzUrl}
					<li>
						<a href={musicbrainzUrl} target="_blank" rel="noopener noreferrer">
							<MusicBrainzIcon class="size-4.5" />
							MusicBrainz
						</a>
					</li>
				{/if}
				{#each rows as group (group.category)}
					{#each group.links as link (link.label)}
						<li>
							<a href={link.url} target="_blank" rel="noopener noreferrer">
								{@render brand(link.label, 'size-4.5')}
								{link.label}
							</a>
						</li>
					{/each}
				{/each}
			</ul>
		{/if}
		{#each marks as group (group.category)}
			<div class="dn-artist-links__marks">
				<span class="dn-artist-links__label">{group.label}</span>
				<div class="flex flex-wrap items-center gap-1">
					{#each group.links as link (link.label)}
						{#snippet glyph(size: string)}
							{@render brand(link.label, size)}
						{/snippet}
						<IconButton
							href={link.url}
							target="_blank"
							rel="noopener noreferrer"
							size="sm"
							label={link.label}
							icon={Globe}
							{glyph}
						/>
					{/each}
				</div>
			</div>
		{/each}
	</div>
{/if}

<style>
	.dn-artist-links__list li {
		border-bottom: 1px solid var(--dn-line);
	}
	.dn-artist-links__list a {
		display: flex;
		align-items: center;
		gap: 0.75rem;
		padding-block: 0.5rem;
		font-size: 0.9375rem;
		font-weight: 500;
		transition: color 150ms;
	}
	.dn-artist-links__list a:hover {
		color: var(--dn-title);
	}
	.dn-artist-links__marks {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		gap: 0.25rem 0.75rem;
		margin-top: 0.625rem;
	}
	.dn-artist-links__label {
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 600;
		letter-spacing: 0.14em;
		text-transform: uppercase;
		color: var(--dn-muted);
	}
</style>
