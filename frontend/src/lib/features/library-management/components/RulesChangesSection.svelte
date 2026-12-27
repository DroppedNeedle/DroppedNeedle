<!--
	Library Management > Rules > Section 2: What gets changed.
	Rule set selector, server-authoritative preset RadioCards, reserved preset
	status line, 3 per-aspect toggle groups, best-guess match toggle, and the
	desktop sticky live album receipt panel.
-->
<script lang="ts">
	import { ReceiptText, RotateCcw, SlidersHorizontal } from 'lucide-svelte';

	import type {
		BuiltinPresetView,
		LibraryManagementProfile,
		LibraryManagementSettings,
		ManagementSampleReceiptResponse
	} from '$lib/features/library-management/queries/types';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ContextMenu, { type MenuItem } from '$lib/ui/ContextMenu.svelte';
	import RadioCards from '$lib/ui/RadioCards.svelte';
	import SelectField from '$lib/ui/SelectField.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';
	import { withBasePath } from '$lib/utils/basePath';
	import type { CustomizeTabId } from './RulesCustomizeSheet.svelte';
	import RulesReceiptPanel from './RulesReceiptPanel.svelte';
	import {
		profileAcoustIdEnabled,
		profileTagWriteMode,
		setProfileAcoustIdEnabled,
		setProfileMetadataEnabled,
		setProfileTagWriteMode
	} from './managementProfileLists';
	import {
		activePresets,
		formatMobileReceiptSummary,
		type PresetMatchSummary
	} from './rulesPresetHelpers';

	interface Props {
		draft: LibraryManagementSettings;
		activeProfile: LibraryManagementProfile;
		effectiveProfileId: string;
		presets: BuiltinPresetView[];
		presetMatch: PresetMatchSummary | null;
		presetUpdateAvailable: boolean;
		profileMenuItems: MenuItem[];
		liveReceipt: ManagementSampleReceiptResponse | null;
		selectedSampleAlbumId: string | null;
		manageUnconfirmed: boolean;
		editionPrefsPending: boolean;
		onSelectProfile: (profileId: string) => void;
		onSelectPreset: (origin: string) => void;
		onResetPreset: () => void;
		onOpenPresetUpdate: () => void;
		onOpenCustomize: (tab: CustomizeTabId) => void;
		onOpenMobileReceipt: () => void;
		onReceipt: (receipt: ManagementSampleReceiptResponse | null) => void;
		onEditProfile: (change: (profile: LibraryManagementProfile) => void) => void;
	}

	let {
		draft,
		activeProfile,
		effectiveProfileId,
		presets,
		presetMatch,
		presetUpdateAvailable,
		profileMenuItems,
		liveReceipt,
		selectedSampleAlbumId = $bindable(null),
		manageUnconfirmed = $bindable(false),
		editionPrefsPending,
		onSelectProfile,
		onSelectPreset,
		onResetPreset,
		onOpenPresetUpdate,
		onOpenCustomize,
		onOpenMobileReceipt,
		onReceipt,
		onEditProfile
	}: Props = $props();

	type RuleGroup = 'paths' | 'inside' | 'artwork';
	let hoverGroup = $state<RuleGroup | null>(null);

	function leaveGroup(group: RuleGroup, event: FocusEvent | PointerEvent): void {
		const next = 'relatedTarget' in event ? event.relatedTarget : null;
		if (next instanceof Node && (event.currentTarget as HTMLElement).contains(next)) return;
		if (hoverGroup === group) hoverGroup = null;
	}

	const presetRadioOptions = $derived(
		activePresets(presets).map((preset) => ({
			value: preset.origin,
			label: preset.recommended ? `${preset.label} (Recommended)` : preset.label,
			description: preset.summary
		}))
	);

	const mobileSummaryText = $derived(formatMobileReceiptSummary(liveReceipt));

	const creditsEnabled = $derived(
		activeProfile.metadata.relationships.enabled || profileAcoustIdEnabled(activeProfile)
	);
	const enrichmentEnabled = $derived(
		activeProfile.enrichment.lyrics.enabled || activeProfile.enrichment.replaygain.enabled
	);
</script>

<section class="space-y-3" aria-labelledby="rules-what-changes-heading">
	<h2
		id="rules-what-changes-heading"
		class="font-mono text-xs font-semibold tracking-wider text-muted uppercase"
	>
		What gets changed
	</h2>

	<div class="grid gap-6 xl:grid-cols-[minmax(0,1fr)_23rem] xl:items-start">
		<div class="min-w-0 space-y-4">
			<!-- Compact Live Receipt bar below 1280px -->
			<div
				class="flex items-center justify-between gap-3 rounded-box border border-line bg-base-200 px-3.5 py-2.5 xl:hidden"
			>
				<div class="min-w-0 flex-1">
					<p class="truncate text-xs font-semibold text-title">
						Live receipt · {liveReceipt?.album_title ?? 'Sample album'}
					</p>
					<p class="truncate font-mono text-[11px] text-muted">{mobileSummaryText}</p>
				</div>
				<Button variant="outline" size="xs" icon={ReceiptText} onclick={onOpenMobileReceipt}>
					Receipt
				</Button>
			</div>

			<div class="flex flex-wrap items-center gap-2">
				{#if draft.profiles.length > 1}
					<span class="text-xs font-medium text-muted">Rule set:</span>
					<SelectField
						bare
						size="sm"
						label="Active rule set"
						options={draft.profiles.map((profile) => ({
							value: profile.id,
							label:
								profile.id === draft.default_profile_id ? `${profile.name} (Default)` : profile.name
						}))}
						bind:value={() => effectiveProfileId, (next) => onSelectProfile(next)}
					/>
				{:else}
					<span class="text-sm font-semibold text-title">{activeProfile.name}</span>
					<StatusChip size="xs">Default</StatusChip>
				{/if}
				<ContextMenu
					trigger="button"
					size="sm"
					label="Rule set actions"
					items={profileMenuItems}
					position="end"
				/>
			</div>

			{#if presetRadioOptions.length > 0}
				<RadioCards
					label="Rule presets"
					class="sm:grid-cols-2"
					options={presetRadioOptions}
					value={presetMatch?.selectedPreset ?? ''}
					onchange={onSelectPreset}
				/>
			{/if}

			<!-- Always-reserved preset status line (fixed height, zero layout shift) -->
			<div
				class="flex min-h-9 flex-wrap items-center justify-between gap-x-2 gap-y-1 rounded-field border border-line bg-base-200 px-3 py-1.5 text-xs sm:h-9 sm:flex-nowrap sm:py-0"
				role="status"
				aria-live="polite"
			>
				<div class="flex min-w-0 basis-full items-center gap-2 sm:flex-1 sm:basis-auto">
					{#if presetMatch && presetMatch.changeCount > 0}
						<StatusChip size="xs" tone="info" class="shrink-0">Custom</StatusChip>
						<span class="min-w-0 truncate text-muted">
							Based on <strong class="font-medium text-title">
								{presetMatch.baseLabel}
							</strong>
							· {presetMatch.changeCount}
							{presetMatch.changeCount === 1 ? 'change' : 'changes'}
						</span>
					{:else if presetMatch}
						<StatusChip size="xs" class="shrink-0">Preset</StatusChip>
						<span class="min-w-0 truncate text-muted">{presetMatch.baseLabel}</span>
					{/if}
				</div>
				<div class="flex shrink-0 items-center gap-1.5">
					{#if presetUpdateAvailable}
						<Button variant="outline" size="xs" onclick={onOpenPresetUpdate}>
							Updated preset available
						</Button>
					{/if}
					<div
						class={presetMatch && presetMatch.changeCount > 0
							? 'shrink-0'
							: 'pointer-events-none invisible shrink-0'}
						aria-hidden={!(presetMatch && presetMatch.changeCount > 0)}
					>
						<Button
							variant="ghost"
							size="xs"
							icon={RotateCcw}
							tabindex={presetMatch && presetMatch.changeCount > 0 ? 0 : -1}
							onclick={onResetPreset}
						>
							Reset
						</Button>
					</div>
				</div>
			</div>

			<Card as="section" variant="bordered" padding="none" aria-label="Rules">
				<!-- Where files live -->
				<div
					role="group"
					aria-labelledby="rules-group-paths"
					data-group="paths"
					onpointerenter={() => (hoverGroup = 'paths')}
					onpointerleave={(event) => leaveGroup('paths', event)}
					onfocusin={() => (hoverGroup = 'paths')}
					onfocusout={(event) => leaveGroup('paths', event)}
				>
					<div class="flex items-center justify-between gap-2 border-b border-line px-4 py-2.5">
						<h3
							id="rules-group-paths"
							class="min-w-0 font-mono text-xs font-semibold tracking-wider text-muted uppercase"
						>
							Where files live
						</h3>
						<Button
							variant="primary"
							size="xs"
							icon={SlidersHorizontal}
							class="shrink-0 max-sm:min-h-11"
							onclick={() => onOpenCustomize('naming')}
						>
							Customize naming
						</Button>
					</div>
					<div class="divide-y divide-line">
						<div class="px-4 py-3">
							<ToggleRow
								label="Rename files"
								bind:checked={
									() => activeProfile.organization.rename_enabled,
									(on) => onEditProfile((p) => (p.organization.rename_enabled = on))
								}
							/>
						</div>
						<div class="px-4 py-3">
							<ToggleRow
								label="Move into folders"
								bind:checked={
									() => activeProfile.organization.move_enabled,
									(on) => onEditProfile((p) => (p.organization.move_enabled = on))
								}
							/>
						</div>
						<div class="px-4 py-3">
							<ToggleRow
								label="Move sidecars"
								description="cover, booklet, cue, log, lrc, ttml"
								bind:checked={
									() => activeProfile.organization.move_sidecars,
									(on) => onEditProfile((p) => (p.organization.move_sidecars = on))
								}
							/>
						</div>
					</div>
				</div>

				<!-- What is inside files -->
				<div
					class="border-t border-line"
					role="group"
					aria-labelledby="rules-group-inside"
					data-group="inside"
					onpointerenter={() => (hoverGroup = 'inside')}
					onpointerleave={(event) => leaveGroup('inside', event)}
					onfocusin={() => (hoverGroup = 'inside')}
					onfocusout={(event) => leaveGroup('inside', event)}
				>
					<div class="flex items-center justify-between gap-2 border-b border-line px-4 py-2.5">
						<h3
							id="rules-group-inside"
							class="min-w-0 font-mono text-xs font-semibold tracking-wider text-muted uppercase"
						>
							What is inside files
						</h3>
						<Button
							variant="primary"
							size="xs"
							icon={SlidersHorizontal}
							class="shrink-0 max-sm:min-h-11"
							onclick={() => onOpenCustomize('tags')}
						>
							Customize tags
						</Button>
					</div>
					<div class="divide-y divide-line">
						<div class="px-4 py-3">
							<ToggleRow
								label="Write tags"
								reserveControl
								bind:checked={
									() => activeProfile.metadata.enabled,
									(on) => onEditProfile((p) => setProfileMetadataEnabled(p, on))
								}
							>
								{#snippet control()}
									{#if activeProfile.metadata.enabled}
										<div
											class="flex flex-col items-start gap-2 sm:flex-row sm:items-center sm:gap-3"
										>
											<SelectField
												bare
												size="sm"
												label="Metadata tag write mode"
												options={[
													{ value: 'fill_missing', label: 'Fill missing' },
													{ value: 'replace', label: 'Replace' }
												]}
												bind:value={
													() => profileTagWriteMode(activeProfile),
													(mode) => onEditProfile((p) => setProfileTagWriteMode(p, mode))
												}
											/>
											<ToggleRow
												leading
												label="Repair tags"
												bind:checked={
													() => Boolean(activeProfile.metadata.normalize_tags),
													(on) => onEditProfile((p) => (p.metadata.normalize_tags = on))
												}
											/>
										</div>
									{/if}
								{/snippet}
							</ToggleRow>
						</div>

						<div class="px-4 py-3">
							<ToggleRow
								label="Genres"
								reserveControl
								bind:checked={
									() => activeProfile.genres.enabled,
									(on) => onEditProfile((p) => (p.genres.enabled = on))
								}
							>
								{#snippet control()}
									<div class="flex flex-wrap items-center gap-2">
										{#if activeProfile.genres.enabled}
											<SelectField
												bare
												size="sm"
												label="Genre write mode"
												options={[
													{ value: 'fill_missing', label: 'Fill missing' },
													{ value: 'merge', label: 'Merge' },
													{ value: 'replace', label: 'Replace' }
												]}
												bind:value={
													() => activeProfile.genres.mode,
													(mode) => onEditProfile((p) => (p.genres.mode = mode))
												}
											/>
										{/if}
										<a
											href={withBasePath('/library/management?tab=genres')}
											class="text-xs font-medium text-muted underline-offset-2 transition-colors hover:text-title hover:underline"
										>
											Genre rules
										</a>
									</div>
								{/snippet}
							</ToggleRow>
						</div>

						<div class="px-4 py-3">
							<ToggleRow
								label="Credits & AcoustID"
								description="Composer, performer and producer credits, and audio fingerprints."
								disabled={!activeProfile.metadata.enabled}
								reserveControl
								bind:checked={
									() => activeProfile.metadata.enabled && creditsEnabled,
									(on) =>
										onEditProfile((p) => {
											p.metadata.relationships.enabled = on;
											setProfileAcoustIdEnabled(p, on);
										})
								}
							>
								{#snippet control()}
									{#if activeProfile.metadata.enabled && creditsEnabled}
										<div
											class="flex flex-col items-start gap-2 sm:flex-row sm:items-center sm:gap-3"
										>
											<ToggleRow
												leading
												label="Relationship credits"
												bind:checked={
													() => activeProfile.metadata.relationships.enabled,
													(on) => onEditProfile((p) => (p.metadata.relationships.enabled = on))
												}
											/>
											<ToggleRow
												leading
												label="AcoustID"
												bind:checked={
													() => profileAcoustIdEnabled(activeProfile),
													(on) => onEditProfile((p) => setProfileAcoustIdEnabled(p, on))
												}
											/>
										</div>
									{/if}
								{/snippet}
							</ToggleRow>
						</div>

						<div class="px-4 py-3">
							<ToggleRow
								label="Lyrics & ReplayGain"
								bind:checked={
									() => enrichmentEnabled,
									(on) =>
										onEditProfile((p) => {
											p.enrichment.lyrics.enabled = on;
											p.enrichment.replaygain.enabled = on;
											if (on && p.enrichment.replaygain.mode === 'preserve') {
												p.enrichment.replaygain.mode = 'fill_missing';
											}
										})
								}
							>
								{#snippet control()}
									{#if enrichmentEnabled}
										<div
											class="flex flex-col items-start gap-2 sm:flex-row sm:items-center sm:gap-3"
										>
											<ToggleRow
												leading
												label="Lyrics"
												bind:checked={
													() => activeProfile.enrichment.lyrics.enabled,
													(on) => onEditProfile((p) => (p.enrichment.lyrics.enabled = on))
												}
											/>
											<ToggleRow
												leading
												label="ReplayGain"
												bind:checked={
													() => activeProfile.enrichment.replaygain.enabled,
													(on) => onEditProfile((p) => (p.enrichment.replaygain.enabled = on))
												}
											/>
											{#if activeProfile.enrichment.replaygain.enabled}
												<SelectField
													bare
													size="sm"
													label="ReplayGain policy"
													options={[
														{ value: 'fill_missing', label: 'Fill missing' },
														{ value: 'preserve', label: 'Preserve' },
														{ value: 'replace', label: 'Replace' }
													]}
													bind:value={
														() => activeProfile.enrichment.replaygain.mode,
														(mode) => onEditProfile((p) => (p.enrichment.replaygain.mode = mode))
													}
												/>
											{/if}
										</div>
									{/if}
								{/snippet}
							</ToggleRow>
						</div>
					</div>
				</div>

				<!-- Artwork -->
				<div
					class="border-t border-line"
					role="group"
					aria-labelledby="rules-group-artwork"
					data-group="artwork"
					onpointerenter={() => (hoverGroup = 'artwork')}
					onpointerleave={(event) => leaveGroup('artwork', event)}
					onfocusin={() => (hoverGroup = 'artwork')}
					onfocusout={(event) => leaveGroup('artwork', event)}
				>
					<div class="flex items-center justify-between gap-2 border-b border-line px-4 py-2.5">
						<h3
							id="rules-group-artwork"
							class="min-w-0 font-mono text-xs font-semibold tracking-wider text-muted uppercase"
						>
							Artwork
						</h3>
						<Button
							variant="primary"
							size="xs"
							icon={SlidersHorizontal}
							class="shrink-0 max-sm:min-h-11"
							onclick={() => onOpenCustomize('artwork')}
						>
							Customize artwork
						</Button>
					</div>
					<div class="divide-y divide-line">
						<div class="px-4 py-3">
							<ToggleRow
								label="Embed cover art"
								bind:checked={
									() => activeProfile.artwork.embedded_enabled,
									(on) => onEditProfile((p) => (p.artwork.embedded_enabled = on))
								}
							/>
						</div>
						<div class="px-4 py-3">
							<ToggleRow
								label="Save cover image beside tracks"
								description="Writes cover.jpg in the album folder when missing."
								bind:checked={
									() => activeProfile.artwork.external_enabled,
									(on) => onEditProfile((p) => (p.artwork.external_enabled = on))
								}
							/>
						</div>
						<div class="px-4 py-3">
							<ToggleRow
								label="Use edition's archive cover"
								description="Replaced covers go to the recycle bin."
								disabled={!activeProfile.artwork.embedded_enabled &&
									!activeProfile.artwork.external_enabled}
								bind:checked={
									() => activeProfile.artwork.use_edition_cover ?? false,
									(on) => onEditProfile((p) => (p.artwork.use_edition_cover = on))
								}
							/>
						</div>
					</div>
				</div>
			</Card>

			<Card as="section" variant="bordered" padding="none" aria-labelledby="rules-which-albums">
				<div class="border-b border-line px-4 py-2.5">
					<h3
						id="rules-which-albums"
						class="font-mono text-xs font-semibold tracking-wider text-muted uppercase"
					>
						Which albums
					</h3>
				</div>
				<div class="px-4 py-3">
					<ToggleRow
						label="Also organize best-guess matches"
						description="Every rule set, when you ask and automatically. Off holds them in Organize for your call."
						disabled={editionPrefsPending}
						bind:checked={manageUnconfirmed}
					/>
				</div>
			</Card>
		</div>

		<!-- Desktop sticky right column: the live receipt, pinned 5rem down and
			capped at the viewport less 6rem, so its foot stays in view -->
		<aside
			class="hidden xl:sticky xl:top-20 xl:block xl:self-start"
			aria-label="Live album preview receipt"
		>
			<RulesReceiptPanel
				profile={activeProfile}
				namingScripts={draft.naming_scripts}
				taggingScripts={draft.tagging_scripts}
				bind:selectedAlbumId={selectedSampleAlbumId}
				onreceipt={onReceipt}
				highlightGroup={hoverGroup}
				sticky
				pinnedMaxHeight="max-h-[calc(100dvh-6rem)]"
			/>
		</aside>
	</div>
</section>
