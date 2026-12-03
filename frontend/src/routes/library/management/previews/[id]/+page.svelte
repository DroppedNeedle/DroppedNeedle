<script lang="ts">
	import { goto } from '$app/navigation';
	import { page } from '$app/state';
	import PreviewReviewWorkspace from '$lib/features/library-management/components/PreviewReviewWorkspace.svelte';
	import { getLibraryManagementPreviewQuery } from '$lib/features/library-management/queries/LibraryManagementQueries.svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import ListPageHeader from '$lib/ui/ListPageHeader.svelte';
	import { withBasePath } from '$lib/utils/basePath';

	const jobId = $derived(page.params.id ?? '');
	const previewQuery = getLibraryManagementPreviewQuery(
		() => authStore.user?.id,
		() => jobId
	);

	const headerCopy = $derived.by(() => {
		const mode = previewQuery.data?.mode;
		if (mode === 'undo') {
			return {
				title: 'Review undo plan',
				subtitle: 'Review the files that will move back before running Undo.',
				backHref: '/library/management?tab=activity',
				backLabel: 'Back to Activity'
			};
		}
		if (mode === 'baseline_restore') {
			return {
				title: 'Review restore plan',
				subtitle: 'Review the original backups that will be restored.',
				backHref: '/library/management?tab=activity',
				backLabel: 'Back to Activity'
			};
		}
		return {
			title: 'Review organization plan',
			subtitle: 'Review planned album changes before writing files.',
			backHref: '/library/management?tab=organize',
			backLabel: 'Back to Organize'
		};
	});
</script>

<svelte:head><title>{headerCopy.title} - DroppedNeedle</title></svelte:head>

<div class="min-h-[calc(100vh-200px)] pb-16">
	<ListPageHeader
		compact
		title={headerCopy.title}
		lede={headerCopy.subtitle}
		ticket="DN / CC 3.2"
		backHref={withBasePath(headerCopy.backHref)}
		backLabel={headerCopy.backLabel}
		backStyle="link"
	/>
	<div class="mx-auto max-w-[96rem] px-4 pt-2 sm:px-6 lg:px-8">
		<PreviewReviewWorkspace
			{jobId}
			ondiscard={() => void goto(withBasePath(headerCopy.backHref))}
			onapplied={(opId) =>
				void goto(withBasePath(`/library/management/operations/${encodeURIComponent(opId)}`))}
		/>
	</div>
</div>
