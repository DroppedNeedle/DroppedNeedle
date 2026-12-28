<script lang="ts">
	import { coverSrc, coverSrcset, type CoverKind } from '$lib/api/covers';
	import { directRemoteImages } from '$lib/features/profile/state/appearance.svelte';
	import { onDestroy } from 'svelte';
	import { lazyImage, resetLazyImage, swapEagerImage } from '$lib/media/lazyImage';
	import {
		albumCoverRefreshToken,
		coverPreferenceEpoch,
		coverRefreshToken
	} from '$lib/media/coverRefresh.svelte';
	import { API_SIZES } from '$lib/constants';
	import { isValidMbid } from '$lib/utils/formatting';
	import { appendAudioDBSizeSuffix } from '$lib/media/imageSuffix';
	import { getApiUrl } from '$lib/api/api-utils';
	import {
		COVER_VISUAL_SETTLE_MS,
		coverAnsweredMissing,
		watchWarmingCover,
		type CoverWarmUpdate
	} from '$lib/media/coverWarmCoordinator';
	import CoverPlaceholder from '$lib/ui/CoverPlaceholder.svelte';

	interface Props {
		mbid: string;
		alt?: string;
		size?: 'xs' | 'sm' | 'md' | 'lg' | 'xl' | 'hero' | 'full';
		/** The largest cover size the box may need; our own covers get smaller candidates too. */
		requestSize?: 250 | 500 | 1200;
		/** `sizes` for a direct AudioDB picture asked at 250; our own covers measure their box. */
		responsiveSizes?: string;
		lazy?: boolean;
		/** Load at once and ahead of other images: for a page's main picture. */
		priority?: boolean;
		showPlaceholder?: boolean;
		className?: string;
		rounded?: 'none' | 'sm' | 'md' | 'lg' | 'xl' | 'full';
		customUrl?: string | null;
		remoteUrl?: string | null;
		imageType?: 'album' | 'artist';
		source?: 'provider' | 'local';
		available?: boolean;
		retryOnError?: boolean;
		transparentFallback?: boolean;
		testId?: string;
		onload?: () => void;
	}

	let {
		mbid,
		alt = 'Image',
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
		imageType = 'album',
		source: _source = 'provider',
		available = true,
		retryOnError = true,
		transparentFallback = false,
		testId = undefined,
		onload = undefined
	}: Props = $props();

	let imgError = $state(false);
	let imgLoaded = $state(false);
	let visualSettled = $state(false);
	let remoteError = $state(false);
	let imgElement: HTMLImageElement | null = $state(null);
	let currentSource = $state('');
	let loadedBaseSource = $state('');
	let warmResolvedUrl: string | null = $state(null);
	let stopWatchingWarmCover: (() => void) | null = null;
	let visualSettleTimer: ReturnType<typeof setTimeout> | null = null;
	let retrySourceKey = $state('');

	const albumSizeClasses: Record<typeof size, string> = {
		xs: 'w-8 h-8',
		sm: 'w-12 h-12',
		md: 'w-16 h-16',
		lg: 'w-24 h-24 sm:w-32 sm:h-32',
		xl: 'w-36 h-36 sm:w-44 sm:h-44',
		hero: 'w-48 h-48 sm:w-64 sm:h-64 lg:w-80 lg:h-80',
		full: ''
	};

	const artistSizeClasses: Record<typeof size, string> = {
		xs: 'w-8 h-8',
		sm: 'w-12 h-12',
		md: 'w-28 h-28 sm:w-36 sm:h-36',
		lg: 'w-36 h-36 sm:w-44 sm:h-44',
		xl: 'w-48 h-48 sm:w-56 sm:h-56',
		hero: 'w-40 h-40 sm:w-52 sm:h-52 lg:w-64 lg:h-64',
		full: ''
	};

	const roundedClasses: Record<typeof rounded, string> = {
		none: '',
		sm: 'rounded-sm',
		md: 'rounded-md',
		lg: 'rounded-lg',
		xl: 'rounded-xl',
		full: 'rounded-full'
	};

	const apiSizes: Record<typeof size, number> = {
		xs: API_SIZES.SMALL,
		sm: API_SIZES.SMALL,
		md: API_SIZES.SMALL,
		lg: API_SIZES.LARGE,
		xl: API_SIZES.LARGE,
		hero: API_SIZES.LARGE,
		full: API_SIZES.LARGE
	};

	const BLANK_GIF =
		'data:image/gif;base64,R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7';

	let eager = $derived(priority || !lazy);
	let fetchPriority: 'high' | undefined = $derived(priority ? 'high' : undefined);
	let requestedPixels = $derived(requestSize ?? apiSizes[size]);
	let hasValidMbid = $derived(isValidMbid(mbid));
	let resolvedCustomUrl = $derived(customUrl ? getApiUrl(customUrl) : null);

	function extractPreferredAlbumId(url: string | null | undefined): string | null {
		if (!url) return null;
		const path = url.split(/[?#]/, 1)[0];
		const match = /(?:^|\/)api\/v3\/covers\/album\/([^/]+)$/.exec(path);
		if (!match) return null;
		try {
			return decodeURIComponent(match[1]);
		} catch {
			return match[1];
		}
	}

	let preferredAlbumId = $derived(
		imageType === 'album' ? extractPreferredAlbumId(resolvedCustomUrl) : null
	);
	let refreshToken = $derived(
		imageType === 'album'
			? ((preferredAlbumId ? albumCoverRefreshToken(preferredAlbumId) : null) ??
					(hasValidMbid ? coverRefreshToken(mbid) : null))
			: null
	);
	let preferenceEpoch = $derived(imageType === 'album' ? coverPreferenceEpoch() : 0);
	let remoteRequestSize = $derived(
		requestSize === 250 ? 'md' : requestSize === 500 ? 'lg' : requestSize === 1200 ? 'full' : size
	);

	function isPreferredAlbumCoverPath(url: string | null | undefined): boolean {
		return extractPreferredAlbumId(url) !== null;
	}

	function isPreferenceAwareCoverPath(url: string | null | undefined): boolean {
		if (!url) return false;
		const path = url.split(/[?#]/, 1)[0];
		return /(?:^|\/)api\/v3\/covers\/(?:album|release-group)\/[^/]+$/.test(path);
	}

	function withCoverParams(url: string, token: string | null, epoch: number): string {
		if (!url || !isPreferenceAwareCoverPath(url)) return url;
		let out = url;
		if (token && !/[?&]_r=/.test(out)) {
			out = `${out}${out.includes('?') ? '&' : '?'}_r=${encodeURIComponent(token)}`;
		}
		if (epoch > 0 && !/[?&]_p=/.test(out)) {
			out = `${out}${out.includes('?') ? '&' : '?'}_p=${epoch}`;
		}
		return out;
	}

	function stripRefreshParam(url: string): string {
		if (!url) return '';
		const qIndex = url.indexOf('?');
		if (qIndex === -1) return url;
		const base = url.slice(0, qIndex);
		const kept = url
			.slice(qIndex + 1)
			.split('&')
			.filter((part) => part.length > 0 && !part.startsWith('_r=') && !part.startsWith('_p='));
		return kept.length > 0 ? `${base}?${kept.join('&')}` : base;
	}

	let preferredCustomAlbumUrl = $derived(
		imageType === 'album' && resolvedCustomUrl && isPreferredAlbumCoverPath(resolvedCustomUrl)
			? withCoverParams(resolvedCustomUrl, refreshToken, preferenceEpoch)
			: null
	);
	let mayUseRemoteUrl = $derived(Boolean(remoteUrl) && !refreshToken && !preferredCustomAlbumUrl);
	let useRemoteUrl = $derived(mayUseRemoteUrl && directRemoteImages.current === true);
	// Until the site's choice is known, an outside address waits: no outside
	// request first, and no image loaded twice.
	let remoteChoicePending = $derived(mayUseRemoteUrl && directRemoteImages.current === null);
	let resolvedRemoteUrl = $derived(
		remoteUrl ? appendAudioDBSizeSuffix(remoteUrl, remoteRequestSize) : null
	);
	let responsiveRemoteUrl = $derived(
		remoteUrl && requestSize === 250 && responsiveSizes
			? appendAudioDBSizeSuffix(remoteUrl, 'lg')
			: null
	);
	let canonicalAlbumCoverUrl = $derived(
		imageType === 'album' && hasValidMbid
			? withCoverParams(
					coverSrc('release-group', mbid, requestedPixels),
					refreshToken,
					preferenceEpoch
				)
			: null
	);
	let apiEndpoint: CoverKind = $derived(imageType === 'album' ? 'release-group' : 'artist');
	// Both release-group and artist cover routes serve MusicBrainz ids only:
	// a remote or local library id belongs to its own cover route (customUrl).
	let fallbackCoverUrl = $derived(
		hasValidMbid
			? withCoverParams(
					coverSrc(apiEndpoint, mbid, requestedPixels),
					imageType === 'album' ? refreshToken : null,
					imageType === 'album' ? preferenceEpoch : 0
				)
			: null
	);
	let coverUrl = $derived(
		imageType === 'album'
			? (preferredCustomAlbumUrl ??
					canonicalAlbumCoverUrl ??
					(resolvedCustomUrl
						? withCoverParams(resolvedCustomUrl, refreshToken, preferenceEpoch)
						: null) ??
					fallbackCoverUrl ??
					'')
			: (resolvedCustomUrl ?? fallbackCoverUrl ?? '')
	);
	let hasSource = $derived(
		available &&
			!remoteChoicePending &&
			((useRemoteUrl && resolvedRemoteUrl && !remoteError) || Boolean(coverUrl))
	);
	let displayCoverUrl = $derived(warmResolvedUrl ?? coverUrl);
	let displayCoverSrcset = $derived.by(() => {
		if (warmResolvedUrl) return undefined;
		if (useRemoteUrl && resolvedRemoteUrl && !remoteError) {
			return responsiveRemoteUrl
				? `${resolvedRemoteUrl} 250w, ${responsiveRemoteUrl} 500w`
				: undefined;
		}
		return coverSrcset(coverUrl);
	});
	let visualSourceKey = $derived(
		useRemoteUrl && resolvedRemoteUrl && !remoteError ? resolvedRemoteUrl : coverUrl
	);
	let sizeClasses = $derived(imageType === 'album' ? albumSizeClasses : artistSizeClasses);
	let sizeClass = $derived(sizeClasses[size]);
	let roundedClass = $derived(roundedClasses[rounded]);
	// A sleeve casts a soft shadow; a cell of a mosaic or a backdrop does not.
	let sleeveClass = $derived(imageType === 'album' && rounded !== 'none' ? 'sleeve-shadow' : '');

	$effect(() => {
		if (!hasSource) {
			imgLoaded = false;
			loadedBaseSource = '';
			currentSource = '';
			retrySourceKey = '';
		}
	});

	$effect(() => {
		const newKey = visualSourceKey;
		if (newKey !== retrySourceKey) {
			const prevBase = stripRefreshParam(retrySourceKey);
			const nextBase = stripRefreshParam(newKey);
			retrySourceKey = newKey;
			stopWatchingWarmCover?.();
			stopWatchingWarmCover = null;
			if (visualSettleTimer) clearTimeout(visualSettleTimer);
			visualSettleTimer = null;
			warmResolvedUrl = null;
			visualSettled = false;
			const sameRefreshTarget = priority && imgLoaded && prevBase !== '' && prevBase === nextBase;
			if (imgError || !sameRefreshTarget) {
				imgError = false;
				imgLoaded = false;
				loadedBaseSource = '';
			}
		}
	});

	// Eager images start loading on mount; lazy images wait until lazyImage assigns img.src.
	const lazyImageOptions = { onLoadStart: handleLazyLoadStart };
	const eagerImageOptions = { eager: true };

	function handleLazyLoadStart() {
		if (hasSource && showPlaceholder && !imgLoaded && !visualSettled) {
			scheduleVisualSettlement();
		}
	}

	$effect(() => {
		if (eager && hasSource && showPlaceholder && !imgLoaded && !visualSettled) {
			scheduleVisualSettlement();
		}
	});
	$effect(() => {
		// a stalled CDN image emits neither load nor error: at the settle deadline flip
		// to the covers proxy (cached image or 202 warm) instead of a dead placeholder
		if (useRemoteUrl && resolvedRemoteUrl && !remoteError && visualSettled && !imgLoaded) {
			remoteError = true;
		}
	});

	$effect(() => {
		const source = displayCoverUrl;
		const srcset = displayCoverSrcset;
		if (source && imgElement && source !== currentSource) {
			const nextBase = stripRefreshParam(source);
			currentSource = source;
			imgError = false;
			if (eager) {
				const sameRefreshTarget = priority && imgLoaded && loadedBaseSource === nextBase;
				if (!sameRefreshTarget) {
					imgLoaded = false;
					loadedBaseSource = '';
					imgElement.src = BLANK_GIF;
					imgElement.removeAttribute('srcset');
				}
				swapEagerImage(imgElement, source, srcset);
			} else {
				imgLoaded = false;
				loadedBaseSource = '';
				resetLazyImage(imgElement, source, srcset);
			}
		}
	});

	$effect(() => {
		remoteError = false;
		if (remoteUrl) {
			imgLoaded = false;
			loadedBaseSource = '';
		}
	});

	function onRemoteError() {
		remoteError = true;
		imgLoaded = false;
		loadedBaseSource = '';
	}

	function onImgError(event: Event) {
		imgError = true;
		imgLoaded = false;
		loadedBaseSource = '';

		const selected = (event.currentTarget as HTMLImageElement).currentSrc;
		if (!retryOnError || warmResolvedUrl || coverAnsweredMissing(selected)) {
			visualSettled = true;
			return;
		}

		scheduleVisualSettlement();

		stopWatchingWarmCover ??= watchWarmingCover(currentCoverRequestUrl(selected), handleWarmUpdate);
	}

	function currentCoverRequestUrl(selected: string): string {
		if (!selected) return coverUrl;
		const parsed = new URL(selected, window.location.href);
		return `${parsed.pathname}${parsed.search}`;
	}

	function scheduleVisualSettlement() {
		if (visualSettleTimer) return;
		visualSettleTimer = setTimeout(() => {
			visualSettleTimer = null;
			visualSettled = true;
		}, COVER_VISUAL_SETTLE_MS);
	}

	function handleWarmUpdate(update: CoverWarmUpdate) {
		if (update.status === 'ready') {
			warmResolvedUrl = getApiUrl(update.url);
			imgError = false;
			visualSettled = false;
			if (visualSettleTimer) clearTimeout(visualSettleTimer);
			visualSettleTimer = null;
		} else if (update.status === 'failed') {
			visualSettled = true;
			if (visualSettleTimer) clearTimeout(visualSettleTimer);
			visualSettleTimer = null;
		}
	}

	function onImgLoad(e: Event) {
		const el = e.currentTarget as HTMLImageElement;
		// The lazy <img> mounts with a 1x1 data-URI gif before the IntersectionObserver swaps in
		// the real URL; that gif's load event must NOT mark the cover loaded, or imgLoaded flips
		// true and hides the placeholder while the cover is still warming (202 + poll).
		if (el.currentSrc.startsWith('data:')) return;
		if (visualSettleTimer) clearTimeout(visualSettleTimer);
		visualSettleTimer = null;
		imgLoaded = true;
		loadedBaseSource = stripRefreshParam(visualSourceKey);
		el.classList.remove('opacity-0');
		onload?.();
	}

	function bindImgElement(img: HTMLImageElement) {
		imgElement = img;
		currentSource = displayCoverUrl;
		return {
			destroy() {
				if (imgElement === img) {
					imgElement = null;
				}
			}
		};
	}

	onDestroy(() => {
		stopWatchingWarmCover?.();
		if (visualSettleTimer) clearTimeout(visualSettleTimer);
	});
</script>

<div
	class="relative overflow-hidden shrink-0 {transparentFallback
		? 'bg-transparent'
		: 'bg-base-200'} {sizeClass} {roundedClass} {sleeveClass} {className}"
>
	{#if showPlaceholder && !transparentFallback}
		<CoverPlaceholder
			id={mbid}
			name={alt}
			kind={imageType}
			className={imgLoaded && hasSource ? 'opacity-0' : ''}
		/>
	{/if}
	{#if useRemoteUrl && resolvedRemoteUrl && !remoteError}
		{#if eager}
			<img
				data-testid={testId}
				src={resolvedRemoteUrl}
				srcset={displayCoverSrcset}
				sizes={responsiveSizes}
				{alt}
				class="relative w-full h-full object-cover transition-opacity duration-300"
				class:opacity-0={!imgLoaded}
				referrerpolicy="no-referrer"
				loading="eager"
				fetchpriority={fetchPriority}
				decoding="async"
				onerror={onRemoteError}
				onload={onImgLoad}
			/>
		{:else}
			{#key resolvedRemoteUrl}
				<img
					data-testid={testId}
					src={BLANK_GIF}
					data-src={resolvedRemoteUrl}
					data-srcset={displayCoverSrcset}
					sizes={responsiveSizes}
					{alt}
					class="relative w-full h-full object-cover transition-opacity duration-300"
					class:opacity-0={!imgLoaded}
					referrerpolicy="no-referrer"
					decoding="async"
					use:lazyImage={lazyImageOptions}
					onerror={onRemoteError}
					onload={onImgLoad}
				/>
			{/key}
		{/if}
	{:else if hasSource && !imgError}
		{#if !eager}
			<img
				data-testid={testId}
				src={BLANK_GIF}
				data-src={displayCoverUrl}
				data-srcset={displayCoverSrcset}
				{alt}
				class="relative w-full h-full object-cover opacity-0 transition-opacity duration-300"
				decoding="async"
				use:lazyImage={lazyImageOptions}
				use:bindImgElement
				onerror={onImgError}
				onload={onImgLoad}
			/>
		{:else}
			<!-- A srcset waits for the box to be measured, so the src is not fetched first. -->
			<img
				data-testid={testId}
				src={BLANK_GIF}
				data-src={displayCoverUrl}
				data-srcset={displayCoverSrcset}
				{alt}
				class="relative w-full h-full object-cover transition-opacity duration-300"
				class:opacity-0={!imgLoaded}
				loading="eager"
				fetchpriority={fetchPriority}
				decoding="async"
				use:lazyImage={eagerImageOptions}
				use:bindImgElement
				onerror={onImgError}
				onload={onImgLoad}
			/>
		{/if}
	{/if}
</div>
