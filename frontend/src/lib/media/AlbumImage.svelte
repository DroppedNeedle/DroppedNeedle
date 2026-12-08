<script lang="ts">
	import BaseImage from './BaseImage.svelte';
	import { preferredAlbumCoverPath } from '$lib/api/covers';
	import { isValidMbid } from '$lib/utils/formatting';

	interface Props {
		mbid?: string;
		albumId?: string;
		coverVersion?: number;
		alt?: string;
		size?: 'xs' | 'sm' | 'md' | 'lg' | 'xl' | 'hero' | 'full';
		requestSize?: 250 | 500 | 1200;
		responsiveSizes?: string;
		lazy?: boolean;
		priority?: boolean;
		showPlaceholder?: boolean;
		className?: string;
		rounded?: 'none' | 'sm' | 'md' | 'lg' | 'xl' | 'full';
		customUrl?: string | null;
		remoteUrl?: string | null;
		onload?: () => void;
		testId?: string;
		source?: 'provider' | 'local';
		available?: boolean;
		/** The server says there is no art: draw the placeholder, ask for nothing. */
		artMissing?: boolean;
		retryOnError?: boolean;
	}

	let {
		mbid = '',
		albumId = undefined,
		coverVersion = undefined,
		alt = 'Album',
		size = 'md',
		requestSize = undefined,
		responsiveSizes = undefined,
		lazy = true,
		priority = false,
		showPlaceholder = true,
		className = '',
		rounded = 'lg',
		customUrl = null,
		remoteUrl = null,
		onload = undefined,
		testId = undefined,
		source = 'provider',
		available = true,
		artMissing = false,
		retryOnError = undefined
	}: Props = $props();

	function isPreferredAlbumCoverUrl(url: string | null | undefined): boolean {
		if (!url) return false;
		const path = url.split(/[?#]/, 1)[0];
		return /(?:^|\/)api\/v3\/covers\/album\/[^/]+$/.test(path);
	}

	const serverPreferredCover = $derived(
		!artMissing && isPreferredAlbumCoverUrl(customUrl) ? customUrl : null
	);

	const libraryCover = $derived.by(() => {
		if (serverPreferredCover) return serverPreferredCover;
		if (!albumId || artMissing || (!available && !isValidMbid(mbid))) return null;
		const pixels = requestSize ?? (size === 'xs' || size === 'sm' || size === 'md' ? 250 : 500);
		return preferredAlbumCoverPath(albumId, pixels, coverVersion);
	});
</script>

<BaseImage
	{mbid}
	{alt}
	{size}
	{requestSize}
	{responsiveSizes}
	{lazy}
	{priority}
	{showPlaceholder}
	{className}
	{rounded}
	customUrl={libraryCover ?? customUrl}
	remoteUrl={artMissing || libraryCover ? null : remoteUrl}
	{onload}
	{testId}
	source={libraryCover ? 'local' : source}
	available={!artMissing && (Boolean(libraryCover) || available)}
	{retryOnError}
	transparentFallback={Boolean(libraryCover) && coverVersion !== undefined}
	imageType="album"
/>
