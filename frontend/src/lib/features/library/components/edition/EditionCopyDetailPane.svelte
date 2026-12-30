<script lang="ts">
	import type { Snippet } from 'svelte';
	import { ChevronLeft } from 'lucide-svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import type {
		EditionPlan,
		EditionStatus
	} from '$lib/features/library/queries/EditionQueries.svelte';
	import EditionDetail from './EditionDetail.svelte';
	import EditionNextSteps from './EditionNextSteps.svelte';
	import type { TracksOutcome } from './EditionTracks.svelte';
	import type { ChosenEdition } from './editionCopyActions.svelte';

	interface Props {
		step: 'list' | 'detail';
		view: 'compare' | 'next' | 'handedBack';
		userId: string | undefined;
		copyId: string;
		group: string;
		tracksGroup: string;
		status: EditionStatus | null;
		currentPlan: EditionPlan | null;
		selected: string | null;
		selectedPlan: EditionPlan | undefined;
		selectedPlanPending: boolean;
		selectedPlanError: boolean;
		selectedPlanErrorObj: unknown;
		refetchSelectedPlan: () => Promise<unknown>;
		selectedIsCurrent: boolean;
		selectedTrackDiffs: EditionStatus['candidates'][number]['track_diffs'];
		hiddenByFilter: boolean;
		canEdit: boolean;
		held: boolean;
		sourceReady: boolean;
		pickedName: string | null;
		chosen: ChosenEdition | null;
		actionError: string | null;
		putBackCount: number | null;
		tracks: TracksOutcome | null;
		getMissing: boolean;
		replaceVersions: boolean;
		primaryAction?: Snippet;
		footerLinks: Snippet;
		onback: () => void;
		onundo: () => Promise<void>;
		onacquire: (replace: boolean) => Promise<void>;
		onremoveextras: (trackIds: string[]) => Promise<void>;
		onputback: () => Promise<void>;
		onmatch: (
			trackId: string,
			releaseTrackMbid: string,
			identityRevision: number
		) => Promise<number>;
		onunmatch: (trackId: string) => Promise<void>;
		onmerge?: () => void;
		onorganizefiles?: () => void;
	}

	let {
		step,
		view,
		userId,
		copyId,
		group,
		tracksGroup,
		status,
		currentPlan,
		selected,
		selectedPlan,
		selectedPlanPending,
		selectedPlanError,
		selectedPlanErrorObj,
		refetchSelectedPlan,
		selectedIsCurrent,
		selectedTrackDiffs,
		hiddenByFilter,
		canEdit,
		held,
		sourceReady,
		pickedName,
		chosen,
		actionError,
		putBackCount,
		tracks,
		getMissing = $bindable(true),
		replaceVersions = $bindable(true),
		primaryAction,
		footerLinks,
		onback,
		onundo,
		onacquire,
		onremoveextras,
		onputback,
		onmatch,
		onunmatch,
		onmerge,
		onorganizefiles
	}: Props = $props();
</script>

<div
	id="edition-selected"
	class="flex-col gap-4 px-4 py-4 md:flex md:overflow-y-auto md:px-6 {step === 'list'
		? 'hidden'
		: 'flex'}"
	aria-label="Selected edition"
	role="region"
	tabindex="-1"
>
	<Button
		variant="ghost"
		size="sm"
		icon={ChevronLeft}
		class="-ml-2 self-start md:hidden"
		onclick={onback}
	>
		All editions
	</Button>
	{#if view === 'next' && chosen}
		<EditionNextSteps
			name={chosen.name}
			{status}
			plan={currentPlan?.release_mbid === chosen.release ? currentPlan : null}
			choice={chosen.choice}
			{held}
			error={actionError}
			{onundo}
			album={{ userId, localId: copyId, rgMbid: group || undefined }}
			group={tracksGroup}
			gaps={chosen.gaps}
			{sourceReady}
			{tracks}
			{onacquire}
			{onmerge}
			{onorganizefiles}
		/>
	{:else if view === 'handedBack'}
		<div class="flex flex-col items-start gap-3 text-sm" aria-live="polite">
			{#if status?.identifying}
				<p class="flex items-center gap-2">
					<span class="loading loading-spinner loading-xs" aria-hidden="true"></span>
					Looking for the edition that fits your files best...
				</p>
			{:else if pickedName}
				<p>DroppedNeedle picked {pickedName}.</p>
				<AsyncButton variant="ghost" size="sm" onclick={onundo}>Undo</AsyncButton>
			{:else if status}
				<p>{status.reason.message}</p>
			{/if}
			{#if actionError}
				<p class="text-error" role="alert">{actionError}</p>
			{/if}
		</div>
	{:else if selected}
		<EditionDetail
			release={selected}
			query={{
				data: selectedPlan,
				isPending: selectedPlanPending,
				isError: selectedPlanError,
				error: selectedPlanErrorObj,
				refetch: refetchSelectedPlan
			}}
			isCurrent={selectedIsCurrent}
			{hiddenByFilter}
			albumHasGroup={Boolean(group)}
			{canEdit}
			primary={primaryAction}
			{actionError}
			{putBackCount}
			{onremoveextras}
			{onputback}
			{sourceReady}
			bind:getMissing
			bind:replaceVersions
			group={tracksGroup}
			{tracks}
			{onacquire}
			editionKind={status?.edition_kind ?? null}
			appPicked={status?.state === 'confirmed' || status?.state === 'unconfirmed'}
			trackDiffs={selectedTrackDiffs}
			{onmatch}
			{onunmatch}
		/>
	{:else if status}
		<p class="text-sm text-muted">Pick an edition to compare it with your files.</p>
		{#if actionError}
			<p class="text-sm text-error" role="alert">{actionError}</p>
		{/if}
	{/if}
	{#if step === 'detail'}
		<div class="flex flex-wrap gap-2 md:hidden">
			{@render footerLinks()}
		</div>
	{/if}
</div>
