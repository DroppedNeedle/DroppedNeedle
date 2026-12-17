<!--
	Which of the shared Navidrome server's music folders appear in the
	person's catalog, inside Profile's Navidrome row, with its own Save.
-->
<script lang="ts">
	import { getRemoteFoldersQuery } from '$lib/features/remote-library/queries/RemoteQueries.svelte';
	import { createSaveRemoteFoldersMutation } from '$lib/features/remote-library/queries/RemoteMutations.svelte';
	import type { RemoteFolders, RemoteFolderSave } from '$lib/features/remote-library/queries/types';
	import { CircleAlert, Folder } from 'lucide-svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import RadioCards from '$lib/ui/RadioCards.svelte';
	import SaveBar from '$lib/ui/SaveBar.svelte';
	import { createSettingsSection, pickQuery } from '$lib/ui/settingsSection.svelte';

	interface Props {
		userId: string;
	}

	let { userId }: Props = $props();

	const preferenceQuery = getRemoteFoldersQuery(() => Boolean(userId));
	const updateMutation = createSaveRemoteFoldersMutation();
	const preference = $derived(preferenceQuery.data);
	const unavailable = $derived(preference ? !preference.source_available : false);
	const staleIds = $derived(preference?.stale_folder_ids ?? []);

	const choiceOf = (folders: RemoteFolders): RemoteFolderSave => ({
		mode: folders.mode,
		selected_folder_ids: folders.folder_ids
	});

	const section = createSettingsSection<RemoteFolderSave>(
		pickQuery(preferenceQuery, choiceOf),
		{
			mutateAsync: async (choice) => choiceOf(await updateMutation.mutateAsync(choice)),
			get isPending() {
				return updateMutation.isPending;
			}
		},
		{
			// "All folders" saves no ids; ticks are a set. Switching modes and back
			// within one edit keeps the ticks.
			normalize: ({ mode, selected_folder_ids }) => ({
				mode,
				selected_folder_ids: mode === 'selected' ? [...new Set(selected_folder_ids)].sort() : []
			}),
			savedMessage: 'Your music folder choice has been saved.'
		}
	);

	const modes: { value: string; label: string; description: string }[] = [
		{
			value: 'all',
			label: 'All folders',
			description: 'Include current and future folders from the shared Navidrome server.'
		},
		{
			value: 'selected',
			label: 'Selected folders',
			description: 'Use only the folders checked below for browsing and matching.'
		}
	];

	function toggleFolder(draft: RemoteFolderSave, id: string, checked: boolean) {
		draft.selected_folder_ids = checked
			? [...draft.selected_folder_ids, id]
			: draft.selected_folder_ids.filter((selectedId) => selectedId !== id);
	}
</script>

<div>
	<h4 class="dn-set-kicker">Music folders</h4>
	<p class="mt-1 text-sm text-muted">Which Navidrome folders appear in your catalog.</p>
</div>

<QueryBoundary query={section} what="your music folder choice">
	{#snippet children(draft)}
		<div class="space-y-4">
			{#if unavailable}
				<div class="alert alert-warning" role="alert">
					<CircleAlert class="h-5 w-5" />
					<span>
						Navidrome is unavailable. Your saved choice is shown, but changes cannot be verified
						right now.
					</span>
				</div>
			{/if}

			{#if staleIds.length > 0}
				<div class="alert alert-warning" role="alert">
					<CircleAlert class="h-5 w-5" />
					<div>
						<p class="font-medium">Some saved folders are no longer available.</p>
						<p class="mt-1 text-xs">
							Choose replacements or switch to All folders. The catalog will not widen
							automatically.
						</p>
					</div>
				</div>
			{/if}

			<fieldset class="space-y-3" disabled={unavailable || section.saving}>
				<RadioCards
					label="Navidrome music folder mode"
					options={modes}
					bind:value={draft.mode}
					class="sm:grid-cols-2"
				/>

				{#if draft.mode === 'selected'}
					<div class="pf-box space-y-1 p-2">
						{#if !preference || (preference.available_folders.length === 0 && staleIds.length === 0)}
							<div class="flex items-center gap-2 px-2 py-3 text-sm text-muted">
								<Folder class="h-4 w-4" />
								<span>No music folders were returned by Navidrome.</span>
							</div>
						{:else}
							{#each preference.available_folders as folder (folder.id)}
								<label
									class="flex cursor-pointer items-center gap-3 rounded-md px-2 py-2 hover:bg-base-300/40"
								>
									<input
										class="checkbox checkbox-sm"
										type="checkbox"
										checked={draft.selected_folder_ids.includes(folder.id)}
										onchange={(event) =>
											toggleFolder(draft, folder.id, event.currentTarget.checked)}
									/>
									<span class="min-w-0 flex-1 truncate text-sm">{folder.name}</span>
									<span class="pf-meta">{folder.id}</span>
								</label>
							{/each}
							{#each staleIds as folderId (folderId)}
								<label
									class="flex cursor-pointer items-center gap-3 rounded-md px-2 py-2 text-muted"
								>
									<input
										class="checkbox checkbox-sm"
										type="checkbox"
										checked={draft.selected_folder_ids.includes(folderId)}
										onchange={(event) => toggleFolder(draft, folderId, event.currentTarget.checked)}
									/>
									<span class="min-w-0 flex-1 text-sm">Unavailable folder</span>
									<span class="pf-meta">{folderId}</span>
								</label>
							{/each}
						{/if}
					</div>
				{/if}
			</fieldset>

			{#if preference?.available_folders.length === 1}
				<p class="text-xs text-muted">
					Navidrome currently exposes one folder, so both choices show the same catalog.
				</p>
			{/if}

			<SaveBar
				{...section.bar}
				saveLabel="Save folders"
				disabled={unavailable ||
					(draft.mode === 'selected' && draft.selected_folder_ids.length === 0)}
			/>
		</div>
	{/snippet}
</QueryBoundary>
