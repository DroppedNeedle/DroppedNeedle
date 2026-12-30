<!--
	Curator Cover Picker sheet (`Modal size="sheet"`).
	Lets curators and admins compare embedded track art, unshared album folder
	images, Cover Art Archive candidates, and custom uploads (JPEG, PNG, WebP
	up to 10 MB) and pin one as the album's manual cover without touching
	audio files on disk.
-->
<script lang="ts">
	import { onDestroy } from 'svelte';
	import {
		AlertTriangle,
		Check,
		Disc3,
		FolderOpen,
		Globe,
		Image as ImageIcon,
		RotateCcw,
		Upload
	} from 'lucide-svelte';
	import AlbumImage from '$lib/media/AlbumImage.svelte';
	import AsyncButton from '$lib/ui/AsyncButton.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import QueryBoundary from '$lib/ui/QueryBoundary.svelte';
	import ServiceErrorState from '$lib/ui/ServiceErrorState.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import { toastStore } from '$lib/stores/toast';
	import {
		coverCandidatePreviewUrl,
		createResetAlbumCoverMutation,
		createSetAlbumCoverMutation,
		createUploadAlbumCoverMutation,
		getAlbumCoverCandidatesQuery,
		type CoverCandidatesResponse
	} from '../queries/CoverPickerQueries.svelte';

	interface Props {
		open: boolean;
		albumId: string;
		albumTitle: string;
		artistName: string;
		releaseGroupMbid?: string | null;
		releaseMbid?: string | null;
		coverVersion?: number;
		/** Provided strictly for admins on writable managed albums. */
		onorganizefiles?: () => void;
	}

	let {
		open = $bindable(false),
		albumId,
		albumTitle,
		artistName,
		releaseGroupMbid = null,
		releaseMbid = null,
		coverVersion = undefined,
		onorganizefiles
	}: Props = $props();

	type DraftSelection =
		| { kind: 'embedded'; id: string }
		| { kind: 'folder'; id: string }
		| { kind: 'archive'; entity: 'release' | 'release_group'; imageId: string }
		| { kind: 'upload' }
		| null;

	const MAX_UPLOAD_BYTES = 10 * 1024 * 1024;
	const ALLOWED_MIMES = new Set(['image/jpeg', 'image/png', 'image/webp']);
	const ALLOWED_EXTENSIONS = /\.(?:jpe?g|png|webp)$/i;

	const candidatesQuery = getAlbumCoverCandidatesQuery(
		() => albumId,
		() => open,
		() => true
	);
	const setCoverMutation = createSetAlbumCoverMutation();
	const uploadCoverMutation = createUploadAlbumCoverMutation();
	const resetCoverMutation = createResetAlbumCoverMutation();

	let selection = $state<DraftSelection>(null);
	let stagedFile = $state<File | null>(null);
	let stagedPreviewUrl = $state<string | null>(null);
	let stagedDimensions = $state<{ width: number; height: number } | null>(null);
	let uploadError = $state<string | null>(null);
	let dragOver = $state(false);
	let fileInput = $state<HTMLInputElement | null>(null);

	const applyPending = $derived(setCoverMutation.isPending || uploadCoverMutation.isPending);
	const busy = $derived(applyPending || resetCoverMutation.isPending);

	let lastAlbumId: string | null = null;
	$effect(() => {
		const current = albumId;
		if (lastAlbumId !== null && current !== lastAlbumId) {
			resetDraft();
		}
		lastAlbumId = current;
	});

	$effect(() => {
		const file = stagedFile;
		if (!file) {
			stagedPreviewUrl = null;
			stagedDimensions = null;
			return;
		}
		const url = URL.createObjectURL(file);
		stagedPreviewUrl = url;
		stagedDimensions = null;
		return () => {
			URL.revokeObjectURL(url);
		};
	});

	onDestroy(() => {
		if (stagedPreviewUrl) {
			URL.revokeObjectURL(stagedPreviewUrl);
		}
	});

	function resetDraft(): void {
		selection = null;
		stagedFile = null;
		stagedDimensions = null;
		uploadError = null;
		dragOver = false;
		if (fileInput) fileInput.value = '';
	}

	function handleRequestClose(): void {
		if (busy) return;
		resetDraft();
		open = false;
	}

	function formatBytes(bytes: number): string {
		if (bytes >= 1024 * 1024) {
			return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
		}
		return `${Math.max(1, Math.round(bytes / 1024))} KB`;
	}

	function formatFileKind(file: File): string {
		if (file.type === 'image/png' || /\.png$/i.test(file.name)) return 'PNG';
		if (file.type === 'image/webp' || /\.webp$/i.test(file.name)) return 'WebP';
		return 'JPEG';
	}

	function activeSourceLabel(source: CoverCandidatesResponse['active']['source']): string {
		switch (source) {
			case 'manual':
				return 'MANUAL';
			case 'folder':
				return 'FOLDER';
			case 'embedded':
				return 'EMBEDDED';
			case 'remote':
				return 'ARCHIVE';
			case 'none':
				return 'NONE';
		}
	}

	function archiveTitle(item: CoverCandidatesResponse['archive'][number]): string {
		if (item.front) return 'Front cover';
		if (item.back) return 'Back cover';
		if (item.types.length > 0) return item.types.join(', ');
		return 'Cover image';
	}

	function archiveEntityLabel(entity: 'release' | 'release_group'): string {
		return entity === 'release' ? 'Release' : 'Release group';
	}

	function acceptFile(file: File | null | undefined): void {
		if (!file) return;
		uploadError = null;
		const mimeOk = file.type ? ALLOWED_MIMES.has(file.type.toLowerCase()) : false;
		const extOk = ALLOWED_EXTENSIONS.test(file.name);
		if (!mimeOk && !(file.type === '' && extOk)) {
			uploadError = 'Unsupported format. Choose a JPEG, PNG, or WebP image under 10 MB.';
			return;
		}
		if (file.size === 0) {
			uploadError = 'Selected image file is empty.';
			return;
		}
		if (file.size > MAX_UPLOAD_BYTES) {
			uploadError = 'Image is larger than 10 MB. Choose a smaller JPEG, PNG, or WebP file.';
			return;
		}
		stagedFile = file;
		selection = { kind: 'upload' };
	}

	function handleFileInput(event: Event): void {
		const target = event.currentTarget as HTMLInputElement;
		acceptFile(target.files?.[0]);
	}

	function handleDrop(event: DragEvent): void {
		event.preventDefault();
		dragOver = false;
		acceptFile(event.dataTransfer?.files?.[0]);
	}

	function handleDragOver(event: DragEvent): void {
		event.preventDefault();
		dragOver = true;
	}

	function clearStagedFile(): void {
		stagedFile = null;
		stagedDimensions = null;
		uploadError = null;
		if (selection?.kind === 'upload') {
			selection = null;
		}
		if (fileInput) fileInput.value = '';
	}

	function handlePreviewLoad(event: Event): void {
		const img = event.currentTarget as HTMLImageElement;
		if (img.naturalWidth > 0 && img.naturalHeight > 0) {
			stagedDimensions = { width: img.naturalWidth, height: img.naturalHeight };
		}
	}

	const canApply = $derived(
		selection !== null && (selection.kind !== 'upload' || stagedFile !== null)
	);

	async function handleApply(): Promise<void> {
		if (!selection || busy) return;
		const target = {
			albumId,
			releaseGroupMbid,
			releaseMbid
		};
		try {
			if (selection.kind === 'upload') {
				if (!stagedFile) return;
				await uploadCoverMutation.mutateAsync({ ...target, file: stagedFile });
			} else if (selection.kind === 'embedded') {
				await setCoverMutation.mutateAsync({
					...target,
					choice: { kind: 'embedded', track_id: selection.id }
				});
			} else if (selection.kind === 'folder') {
				await setCoverMutation.mutateAsync({
					...target,
					choice: { kind: 'folder', candidate_id: selection.id }
				});
			} else if (selection.kind === 'archive') {
				await setCoverMutation.mutateAsync({
					...target,
					choice: {
						kind: 'archive',
						entity: selection.entity,
						image_id: selection.imageId
					}
				});
			}
			toastStore.show({ message: 'Album cover updated.', type: 'success' });
			resetDraft();
			open = false;
		} catch (error) {
			toastStore.fromError(error, 'Could not update album cover.');
		}
	}

	async function handleReset(): Promise<void> {
		if (busy) return;
		try {
			await resetCoverMutation.mutateAsync({
				albumId,
				releaseGroupMbid,
				releaseMbid
			});
			toastStore.show({ message: 'Reset to automatic album cover.', type: 'success' });
			resetDraft();
		} catch (error) {
			toastStore.fromError(error, 'Could not reset album cover.');
		}
	}

	function isSelectedEmbedded(id: string): boolean {
		return selection?.kind === 'embedded' && selection.id === id;
	}

	function isSelectedFolder(id: string): boolean {
		return selection?.kind === 'folder' && selection.id === id;
	}

	function isSelectedArchive(entity: 'release' | 'release_group', imageId: string): boolean {
		return (
			selection?.kind === 'archive' && selection.entity === entity && selection.imageId === imageId
		);
	}
</script>

<Modal
	bind:open
	title="Choose cover"
	size="sheet"
	focusTitle
	dismissible={!busy}
	onrequestclose={handleRequestClose}
>
	<div class="p-4 md:h-full md:overflow-y-auto md:p-6">
		<QueryBoundary query={candidatesQuery} what="cover candidates">
			{#snippet loading()}
				<div class="space-y-6">
					<div class="flex items-center gap-4 rounded-box border border-edge bg-base-300 p-4">
						<div class="skeleton h-16 w-16 shrink-0 rounded-md"></div>
						<div class="flex-1 space-y-2">
							<div class="skeleton h-4 w-40"></div>
							<div class="skeleton h-3 w-56"></div>
						</div>
					</div>
					<div class="grid grid-cols-2 gap-3 sm:grid-cols-3 lg:grid-cols-4">
						{#each Array(4) as _, idx (idx)}
							<div class="space-y-2 rounded-box border border-edge bg-base-300 p-2">
								<div class="skeleton aspect-square w-full rounded-md"></div>
								<div class="skeleton h-3 w-24"></div>
								<div class="skeleton h-3 w-32"></div>
							</div>
						{/each}
					</div>
				</div>
			{/snippet}

			{#snippet failed(error, retry)}
				<ServiceErrorState {error} what="cover candidates" onretry={retry} />
			{/snippet}

			{#snippet children(data)}
				<div class="space-y-6">
					<!-- Active cover summary strip -->
					<section
						aria-label="Current cover"
						class="flex flex-col gap-3 rounded-box border border-edge bg-base-300 p-3.5 sm:flex-row sm:items-center sm:justify-between sm:p-4"
					>
						<div class="flex min-w-0 items-center gap-3.5">
							<AlbumImage
								{albumId}
								mbid={releaseGroupMbid ?? ''}
								coverVersion={data.active.cover_version ?? coverVersion}
								available={data.active.source !== 'none'}
								artMissing={data.active.source === 'none'}
								alt={`Current cover for ${albumTitle}`}
								size="md"
								requestSize={250}
								rounded="md"
								className="h-16 w-16 shrink-0 border border-line"
							/>
							<div class="min-w-0 space-y-1">
								<p class="truncate text-sm font-semibold text-base-content">{albumTitle}</p>
								<p class="truncate text-xs text-muted">{artistName}</p>
								<div class="flex flex-wrap items-center gap-2 pt-0.5">
									<StatusChip tone={data.active.is_manual ? 'action' : 'neutral'} size="xs" wrap>
										<span class="min-w-0">
											ACTIVE<span aria-hidden="true">&nbsp;·&nbsp;</span>{activeSourceLabel(
												data.active.source
											)}
										</span>
									</StatusChip>
									{#if data.active.width && data.active.height}
										<span class="font-mono text-xs text-muted tabular-nums">
											{data.active.width}x{data.active.height}{#if data.active.format}<span
													aria-hidden="true"
												>
													&nbsp;·&nbsp;
												</span>{data.active.format}{/if}{#if data.active.byte_size}<span
													aria-hidden="true"
												>
													&nbsp;·&nbsp;
												</span>{formatBytes(data.active.byte_size)}{/if}
										</span>
									{/if}
								</div>
								{#if data.active.is_manual}
									<p class="text-xs text-muted">Protected from library scans.</p>
								{/if}
							</div>
						</div>
						{#if data.active.is_manual}
							<AsyncButton
								variant="outline"
								size="sm"
								icon={RotateCcw}
								class="min-h-11 shrink-0 sm:min-h-9"
								pending={resetCoverMutation.isPending}
								pendingLabel="Resetting..."
								disabled={busy && !resetCoverMutation.isPending}
								onclick={handleReset}
							>
								Reset to automatic
							</AsyncButton>
						{/if}
					</section>

					<!-- Embedded candidates -->
					{#if data.embedded.length > 0}
						<section aria-labelledby="cover-section-embedded" class="space-y-2.5">
							<div class="flex items-center gap-2">
								<Disc3 class="size-4 shrink-0 text-muted" aria-hidden="true" />
								<h3
									id="cover-section-embedded"
									class="font-mono text-xs font-semibold tracking-wider text-muted uppercase tabular-nums"
								>
									Embedded ({data.embedded.length})
								</h3>
							</div>
							<div class="grid grid-cols-2 gap-3 sm:grid-cols-3 lg:grid-cols-4">
								{#each data.embedded as item (item.id)}
									{@const selected = isSelectedEmbedded(item.id)}
									<button
										type="button"
										aria-pressed={selected}
										class="group relative flex min-h-11 flex-col gap-2 rounded-box p-2 text-left transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus {selected
											? 'border-2 border-primary bg-selected'
											: 'border border-edge bg-base-300 hover:bg-neutral'}"
										onclick={() => (selection = { kind: 'embedded', id: item.id })}
									>
										<div
											class="relative aspect-square w-full overflow-hidden rounded-md border border-line bg-base-100"
										>
											<img
												src={coverCandidatePreviewUrl(albumId, 'embedded', item.id)}
												alt={item.label}
												loading="lazy"
												decoding="async"
												class="h-full w-full object-contain"
											/>
											{#if selected}
												<span
													class="absolute top-1.5 right-1.5 inline-flex size-6 items-center justify-center rounded-full border border-action-edge bg-action text-action-content"
													aria-hidden="true"
												>
													<Check class="size-3.5" />
												</span>
											{:else if item.is_active}
												<span
													class="absolute top-1.5 left-1.5 rounded-full border border-edge bg-base-200 px-2 py-0.5 font-mono text-xs font-semibold tracking-wide text-base-content uppercase"
												>
													Active
												</span>
											{/if}
										</div>
										<div class="min-w-0 space-y-0.5 px-0.5">
											<p class="truncate text-xs font-medium text-base-content">{item.label}</p>
											<p class="truncate font-mono text-xs text-muted tabular-nums">
												{item.width}x{item.height}<span aria-hidden="true">
													&nbsp;·&nbsp;
												</span>{item.format}<span aria-hidden="true">
													&nbsp;·&nbsp;
												</span>{formatBytes(item.byte_size)}
											</p>
										</div>
									</button>
								{/each}
							</div>
						</section>
					{/if}

					<!-- Folder candidates -->
					{#if data.folder.length > 0}
						<section aria-labelledby="cover-section-folder" class="space-y-2.5">
							<div class="flex items-center gap-2">
								<FolderOpen class="size-4 shrink-0 text-muted" aria-hidden="true" />
								<h3
									id="cover-section-folder"
									class="font-mono text-xs font-semibold tracking-wider text-muted uppercase tabular-nums"
								>
									Album folder ({data.folder.length})
								</h3>
							</div>
							<div class="grid grid-cols-2 gap-3 sm:grid-cols-3 lg:grid-cols-4">
								{#each data.folder as item (item.id)}
									{@const selected = isSelectedFolder(item.id)}
									<button
										type="button"
										aria-pressed={selected}
										class="group relative flex min-h-11 flex-col gap-2 rounded-box p-2 text-left transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus {selected
											? 'border-2 border-primary bg-selected'
											: 'border border-edge bg-base-300 hover:bg-neutral'}"
										onclick={() => (selection = { kind: 'folder', id: item.id })}
									>
										<div
											class="relative aspect-square w-full overflow-hidden rounded-md border border-line bg-base-100"
										>
											<img
												src={coverCandidatePreviewUrl(albumId, 'folder', item.id)}
												alt={item.label}
												loading="lazy"
												decoding="async"
												class="h-full w-full object-contain"
											/>
											{#if selected}
												<span
													class="absolute top-1.5 right-1.5 inline-flex size-6 items-center justify-center rounded-full border border-action-edge bg-action text-action-content"
													aria-hidden="true"
												>
													<Check class="size-3.5" />
												</span>
											{:else if item.is_active}
												<span
													class="absolute top-1.5 left-1.5 rounded-full border border-edge bg-base-200 px-2 py-0.5 font-mono text-xs font-semibold tracking-wide text-base-content uppercase"
												>
													Active
												</span>
											{/if}
										</div>
										<div class="min-w-0 space-y-0.5 px-0.5">
											<p class="truncate text-xs font-medium text-base-content">{item.label}</p>
											<p class="truncate font-mono text-xs text-muted tabular-nums">
												{item.width}x{item.height}<span aria-hidden="true">
													&nbsp;·&nbsp;
												</span>{item.format}<span aria-hidden="true">
													&nbsp;·&nbsp;
												</span>{formatBytes(item.byte_size)}
											</p>
										</div>
									</button>
								{/each}
							</div>
						</section>
					{/if}

					{#if data.embedded.length === 0 && data.folder.length === 0}
						<div class="rounded-box border border-edge bg-base-300 px-3.5 py-3 text-sm text-muted">
							No embedded or album-folder cover images were found for this album.
						</div>
					{/if}

					<!-- Cover Art Archive section -->
					<section aria-labelledby="cover-section-archive" class="space-y-2.5">
						<div class="flex items-center gap-2">
							<Globe class="size-4 shrink-0 text-muted" aria-hidden="true" />
							<h3
								id="cover-section-archive"
								class="font-mono text-xs font-semibold tracking-wider text-muted uppercase tabular-nums"
							>
								Cover Art Archive{#if data.archive.length > 0}&nbsp;({data.archive.length}){/if}
							</h3>
						</div>

						{#if data.archive_status === 'unlinked'}
							<div
								class="rounded-box border border-edge bg-base-300 px-3.5 py-3 text-sm text-muted"
							>
								Match this album to MusicBrainz to browse Cover Art Archive.
							</div>
						{:else if data.archive_status === 'unavailable'}
							<div
								role="status"
								class="flex flex-wrap items-center justify-between gap-3 rounded-box border border-error bg-base-300 px-3.5 py-3"
							>
								<div class="flex min-w-0 items-center gap-2 text-sm text-base-content">
									<AlertTriangle class="size-4 shrink-0 text-error" aria-hidden="true" />
									<span>Cover Art Archive did not answer. Local covers stay selectable.</span>
								</div>
								<Button
									variant="outline"
									size="sm"
									class="min-h-11 shrink-0 sm:min-h-9"
									onclick={() => void candidatesQuery.refetch()}
								>
									Retry
								</Button>
							</div>
						{:else if data.archive_status === 'empty' || data.archive.length === 0}
							<div
								class="rounded-box border border-edge bg-base-300 px-3.5 py-3 text-sm text-muted"
							>
								Cover Art Archive has no images listed for this album.
							</div>
						{:else}
							<div class="grid grid-cols-2 gap-3 sm:grid-cols-3 lg:grid-cols-4">
								{#each data.archive as item (`${item.entity}:${item.image_id}`)}
									{@const selected = isSelectedArchive(item.entity, item.image_id)}
									<button
										type="button"
										aria-pressed={selected}
										class="group relative flex min-h-11 flex-col gap-2 rounded-box p-2 text-left transition-colors focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus {selected
											? 'border-2 border-primary bg-selected'
											: 'border border-edge bg-base-300 hover:bg-neutral'}"
										onclick={() =>
											(selection = {
												kind: 'archive',
												entity: item.entity,
												imageId: item.image_id
											})}
									>
										<div
											class="relative aspect-square w-full overflow-hidden rounded-md border border-line bg-base-100"
										>
											<img
												src={item.thumbnail_url}
												alt={`${archiveTitle(item)} from Cover Art Archive`}
												loading="lazy"
												decoding="async"
												referrerpolicy="no-referrer"
												class="h-full w-full object-contain"
											/>
											{#if selected}
												<span
													class="absolute top-1.5 right-1.5 inline-flex size-6 items-center justify-center rounded-full border border-action-edge bg-action text-action-content"
													aria-hidden="true"
												>
													<Check class="size-3.5" />
												</span>
											{/if}
										</div>
										<div class="min-w-0 space-y-0.5 px-0.5">
											<p class="truncate text-xs font-medium text-base-content">
												{archiveTitle(item)}
											</p>
											<p class="truncate font-mono text-xs text-muted">
												{archiveEntityLabel(item.entity)}{#if item.comment}<span aria-hidden="true">
														&nbsp;·&nbsp;
													</span>{item.comment}{/if}
											</p>
										</div>
									</button>
								{/each}
							</div>
						{/if}
					</section>

					<!-- Upload your own section -->
					<section aria-labelledby="cover-section-upload" class="space-y-2.5">
						<div class="flex items-center gap-2">
							<Upload class="size-4 shrink-0 text-muted" aria-hidden="true" />
							<h3
								id="cover-section-upload"
								class="font-mono text-xs font-semibold tracking-wider text-muted uppercase"
							>
								Upload your own
							</h3>
						</div>

						<input
							bind:this={fileInput}
							type="file"
							aria-label="Upload cover image"
							accept="image/jpeg,image/png,image/webp,.jpg,.jpeg,.png,.webp"
							class="sr-only"
							onchange={handleFileInput}
						/>

						{#if uploadError}
							<div
								role="alert"
								class="flex items-start gap-2 rounded-box border border-error bg-base-300 px-3.5 py-2.5 text-sm text-error"
							>
								<AlertTriangle class="mt-0.5 size-4 shrink-0" aria-hidden="true" />
								<span>{uploadError}</span>
							</div>
						{/if}

						{#if stagedFile && stagedPreviewUrl}
							{@const selected = selection?.kind === 'upload'}
							<div
								class="flex flex-col gap-3 rounded-box p-3 sm:flex-row sm:items-center sm:justify-between {selected
									? 'border-2 border-primary bg-selected'
									: 'border border-edge bg-base-300'}"
							>
								<button
									type="button"
									aria-pressed={selected}
									class="flex min-w-0 flex-1 items-center gap-3.5 text-left focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-focus"
									onclick={() => (selection = { kind: 'upload' })}
								>
									<div
										class="relative h-16 w-16 shrink-0 overflow-hidden rounded-md border border-line bg-base-100"
									>
										<img
											src={stagedPreviewUrl}
											alt={`Uploaded cover preview: ${stagedFile.name}`}
											onload={handlePreviewLoad}
											class="h-full w-full object-contain"
										/>
									</div>
									<div class="min-w-0 space-y-0.5">
										<p class="truncate text-sm font-medium text-base-content">{stagedFile.name}</p>
										<p class="font-mono text-xs text-muted tabular-nums">
											{#if stagedDimensions}
												{stagedDimensions.width}x{stagedDimensions.height}<span aria-hidden="true">
													&nbsp;·&nbsp;
												</span>
											{/if}
											{formatFileKind(stagedFile)}<span aria-hidden="true">
												&nbsp;·&nbsp;
											</span>{formatBytes(stagedFile.size)}
										</p>
									</div>
								</button>
								<div class="flex shrink-0 flex-wrap items-center gap-2">
									<Button
										variant="outline"
										size="sm"
										class="min-h-11 sm:min-h-9"
										disabled={busy}
										onclick={() => fileInput?.click()}
									>
										Change file
									</Button>
									<Button
										variant="ghost"
										size="sm"
										class="min-h-11 sm:min-h-9"
										disabled={busy}
										onclick={clearStagedFile}
									>
										Clear
									</Button>
								</div>
							</div>
						{:else}
							<div
								role="region"
								aria-label="Upload cover dropzone"
								class="flex flex-col items-center justify-center gap-2 rounded-box border border-dashed px-4 py-5 text-center transition-colors {dragOver
									? 'border-primary bg-selected'
									: 'border-edge bg-base-300'}"
								ondragover={handleDragOver}
								ondragleave={() => (dragOver = false)}
								ondrop={handleDrop}
							>
								<ImageIcon class="size-6 text-muted" aria-hidden="true" />
								<p class="text-sm font-medium text-base-content">Drop JPEG, PNG, or WebP</p>
								<p class="font-mono text-xs text-muted tabular-nums">
									Max 10 MB<span aria-hidden="true">&nbsp;·&nbsp;</span>up to 4096x4096
								</p>
								<Button
									variant="outline"
									size="sm"
									class="mt-1 min-h-11 sm:min-h-9"
									disabled={busy}
									onclick={() => fileInput?.click()}
								>
									Choose image...
								</Button>
							</div>
						{/if}
					</section>
				</div>
			{/snippet}
		</QueryBoundary>
	</div>

	{#snippet actions()}
		<div class="flex w-full flex-col gap-3 sm:flex-row sm:items-center sm:justify-between">
			<div class="flex flex-wrap items-center gap-x-2 gap-y-1">
				<p class="text-xs text-muted">
					Changes what DroppedNeedle shows. Audio files on disk aren't touched.
				</p>
				{#if onorganizefiles}
					<Button
						variant="ghost"
						size="xs"
						class="min-h-11 sm:min-h-8"
						disabled={busy}
						onclick={onorganizefiles}
					>
						Open Organize...
					</Button>
				{/if}
			</div>
			<div class="flex items-center justify-end gap-2">
				<Button
					variant="ghost"
					size="md"
					class="min-h-11 sm:min-h-10"
					disabled={busy}
					onclick={handleRequestClose}
				>
					Cancel
				</Button>
				<AsyncButton
					variant="primary"
					size="md"
					class="min-h-11 sm:min-h-10"
					pending={applyPending}
					pendingLabel="Saving cover..."
					disabled={!canApply || busy}
					onclick={handleApply}
				>
					Use selected cover
				</AsyncButton>
			</div>
		</div>
	{/snippet}
</Modal>
