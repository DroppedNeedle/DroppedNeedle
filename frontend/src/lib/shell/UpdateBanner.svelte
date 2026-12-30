<script lang="ts">
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import { PersistedState } from 'runed';
	import { CircleArrowUp, X } from 'lucide-svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import { outsideLink } from '$lib/ui/outsideLink';
	import Button from '$lib/ui/Button.svelte';
	import IconButton from '$lib/ui/IconButton.svelte';

	interface Props {
		updateAvailable: boolean;
		latestVersion: string | null;
		/** The release's GitHub page, where non-admins read the details. */
		releaseUrl: string | null;
		/** True when the available update is a prerelease (beta/rc). */
		isPrerelease?: boolean;
	}
	let { updateAvailable, latestVersion, releaseUrl, isPrerelease = false }: Props = $props();

	const dismissedVersion = new PersistedState<string | null>(
		'droppedneedle_update_banner_dismissed',
		null
	);

	const showBanner = $derived(
		updateAvailable && latestVersion !== null && dismissedVersion.current !== latestVersion
	);

	// Non-admins open the release page; the About tab is admin only.
	const releaseLink = $derived(outsideLink(releaseUrl));

	function dismiss() {
		dismissedVersion.current = latestVersion;
	}
</script>

{#if showBanner}
	<div
		class="shrink-0 border-b border-edge bg-base-200 px-4 py-2 text-sm sm:px-6 lg:px-8"
		role="status"
	>
		<div class="mx-auto flex max-w-7xl flex-wrap items-center gap-2">
			<CircleArrowUp class="h-4 w-4 shrink-0 text-info" aria-hidden="true" />
			<span class="min-w-0 flex-1">
				{#if isPrerelease}
					A new beta version of DroppedNeedle is available
				{:else}
					A new version of DroppedNeedle is available
				{/if}
				{#if latestVersion}
					<span class="font-semibold">({latestVersion})</span>
				{/if}
			</span>
			<div class="flex shrink-0 items-center gap-2">
				{#if authStore.isAdmin}
					<Button
						variant="info"
						size="xs"
						class="[@media(pointer:coarse)]:min-h-11"
						href={settingsHref('version')}
					>
						Details
					</Button>
				{:else if releaseLink}
					<Button
						variant="info"
						size="xs"
						class="[@media(pointer:coarse)]:min-h-11"
						href={releaseLink}
						target="_blank"
						rel="noopener noreferrer"
					>
						Details
					</Button>
				{/if}
				<IconButton
					size="xs"
					class="[@media(pointer:coarse)]:size-11"
					icon={X}
					label="Dismiss update notification"
					onclick={dismiss}
				/>
			</div>
		</div>
	</div>
{/if}
