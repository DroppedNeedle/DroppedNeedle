<!--
	Library Management > Rules modals, sheets, and confirmation dialogs:
	Mobile live receipt sheet, lazy-loaded RulesCustomizeSheet, preset update
	sheet, ActivationSampleSheet, profile sharing modal, and Create / Rename /
	Delete profile dialogs.
-->
<script module lang="ts">
	import type {
		LibraryManagementProfile,
		LibraryManagementSettings
	} from '$lib/features/library-management/queries/types';
	import type { CustomizeTabId } from './RulesCustomizeSheet.svelte';

	export interface RulesModalState {
		mobileReceiptOpen: boolean;
		customizeOpen: boolean;
		customizeTab: CustomizeTabId;
		presetUpdateModalOpen: boolean;
		sampleSheetOpen: boolean;
		shareTarget: LibraryManagementProfile | null;
		importOpen: boolean;
		createModalOpen: boolean;
		createModalMode: 'new' | 'duplicate';
		renameModalOpen: boolean;
		deleteConfirmOpen: boolean;
	}

	export function initialRulesModalState(): RulesModalState {
		return {
			mobileReceiptOpen: false,
			customizeOpen: false,
			customizeTab: 'naming',
			presetUpdateModalOpen: false,
			sampleSheetOpen: false,
			shareTarget: null,
			importOpen: false,
			createModalOpen: false,
			createModalMode: 'new',
			renameModalOpen: false,
			deleteConfirmOpen: false
		};
	}
</script>

<script lang="ts">
	import { untrack } from 'svelte';
	import { Pencil, ReceiptText, RotateCcw, SlidersHorizontal } from 'lucide-svelte';

	import type { LibraryRootSettings } from '$lib/features/library-management/queries/LibraryOperationsTypes';
	import type {
		BuiltinPresetView,
		LibraryManagementProfileImportResponse,
		LibraryManagementSettingsResponse,
		ManagedFieldInfo,
		ManagementSampleReceiptResponse,
		ManagementScriptSettings
	} from '$lib/features/library-management/queries/types';
	import { toastStore } from '$lib/stores/toast';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import ConfirmDialog from '$lib/ui/ConfirmDialog.svelte';
	import Modal from '$lib/ui/Modal.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import TextField from '$lib/ui/TextField.svelte';
	import ActivationSampleSheet from './ActivationSampleSheet.svelte';
	import type RulesCustomizeSheetType from './RulesCustomizeSheet.svelte';
	import RulesProfileSharingModal from './RulesProfileSharingModal.svelte';
	import RulesReceiptPanel from './RulesReceiptPanel.svelte';
	import { PRESET_GROUP_COPY, PRESET_GROUPS, type PresetGroupKey } from './rulesPresetHelpers';

	interface Props {
		roots: LibraryRootSettings[];
		policyRevision: string;
		draft: LibraryManagementSettings | undefined;
		activeProfile: LibraryManagementProfile | null;
		presets: BuiltinPresetView[];
		managedFields: ManagedFieldInfo[];
		settingsRevision: string;
		serverPresetProfile: LibraryManagementProfile | null;
		presetDiffGroups: PresetGroupKey[];
		presetUpgradeGroups: PresetGroupKey[];
		selectedSampleAlbumId: string | null;
		sampleSheetSettings: LibraryManagementSettings | null;
		sampleSheetRootIds: string[];
		modals: RulesModalState;
		deletePending: boolean;
		onReceipt: (receipt: ManagementSampleReceiptResponse | null) => void;
		onApplyCustomized: (next: {
			profile: LibraryManagementProfile;
			namingScripts: ManagementScriptSettings[];
			taggingScripts: ManagementScriptSettings[];
		}) => void;
		onResetPresetSection: (group: PresetGroupKey) => void;
		onApplyAllPresetUpdates: () => void;
		onActivationConfirmed: (saved: LibraryManagementSettingsResponse) => Promise<boolean>;
		onImportedProfile: (result: LibraryManagementProfileImportResponse) => void;
		onCreateProfile: (name: string) => void;
		onRenameProfile: (name: string, description: string) => void;
		onConfirmDelete: () => void;
	}

	let {
		roots,
		policyRevision,
		draft,
		activeProfile,
		presets,
		managedFields,
		settingsRevision,
		serverPresetProfile,
		presetDiffGroups,
		presetUpgradeGroups,
		selectedSampleAlbumId = $bindable(null),
		sampleSheetSettings,
		sampleSheetRootIds,
		modals = $bindable(),
		deletePending,
		onReceipt,
		onApplyCustomized,
		onResetPresetSection,
		onApplyAllPresetUpdates,
		onActivationConfirmed,
		onImportedProfile,
		onCreateProfile,
		onRenameProfile,
		onConfirmDelete
	}: Props = $props();

	let RulesCustomizeSheetComp = $state.raw<typeof RulesCustomizeSheetType | null>(null);
	let newProfileName = $state('');
	let renameProfileName = $state('');
	let renameProfileDesc = $state('');

	let wasCreateOpen = false;
	$effect(() => {
		if (modals.createModalOpen && !wasCreateOpen) {
			wasCreateOpen = true;
			const current = untrack(() => activeProfile);
			newProfileName =
				modals.createModalMode === 'duplicate' && current ? `${current.name} copy` : '';
		} else if (!modals.createModalOpen && wasCreateOpen) {
			wasCreateOpen = false;
		}
	});

	let wasRenameOpen = false;
	$effect(() => {
		if (modals.renameModalOpen && !wasRenameOpen) {
			wasRenameOpen = true;
			const current = untrack(() => activeProfile);
			if (current) {
				renameProfileName = current.name;
				renameProfileDesc = current.description;
			}
		} else if (!modals.renameModalOpen && wasRenameOpen) {
			wasRenameOpen = false;
		}
	});

	$effect(() => {
		if (!modals.customizeOpen || RulesCustomizeSheetComp) return;
		let cancelled = false;
		void import('./RulesCustomizeSheet.svelte')
			.then((mod) => {
				if (!cancelled) RulesCustomizeSheetComp = mod.default;
			})
			.catch((error: unknown) => {
				if (cancelled) return;
				modals.customizeOpen = false;
				toastStore.fromError(error, 'Could not load the customize sheet. Try again.');
			});
		return () => {
			cancelled = true;
		};
	});
</script>

{#if draft && activeProfile}
	<Modal
		bind:open={modals.mobileReceiptOpen}
		size="sheet"
		title="Live receipt"
		description="Preview what your current rules change on a real album. Nothing is written."
		icon={ReceiptText}
		focusTitle
	>
		<div class="h-full overflow-y-auto p-4">
			{#if modals.mobileReceiptOpen}
				<RulesReceiptPanel
					profile={activeProfile}
					namingScripts={draft.naming_scripts}
					taggingScripts={draft.tagging_scripts}
					bind:selectedAlbumId={selectedSampleAlbumId}
					onreceipt={onReceipt}
					hideEyebrow
				/>
			{/if}
		</div>
		{#snippet actions()}
			<Button variant="ghost" size="sm" onclick={() => (modals.mobileReceiptOpen = false)}>
				Close
			</Button>
		{/snippet}
	</Modal>

	{#if RulesCustomizeSheetComp}
		<RulesCustomizeSheetComp
			bind:open={modals.customizeOpen}
			initialTab={modals.customizeTab}
			profile={activeProfile}
			namingScripts={draft.naming_scripts}
			taggingScripts={draft.tagging_scripts}
			{managedFields}
			{presets}
			onapply={onApplyCustomized}
		/>
	{/if}

	{#if serverPresetProfile}
		<Modal
			bind:open={modals.presetUpdateModalOpen}
			size="sheet"
			title="Updated preset available"
			description={`Review sections that changed in the built-in ${activeProfile.name} preset. Reset individual sections or update the rule set, then save rules.`}
			icon={RotateCcw}
			focusTitle
		>
			<div class="h-full space-y-3 overflow-y-auto p-4 sm:p-6">
				{#each PRESET_GROUPS.filter((group) => presetUpgradeGroups.includes(group) || presetDiffGroups.includes(group)) as group (group)}
					{@const info = PRESET_GROUP_COPY[group]}
					{@const isUpgrade = presetUpgradeGroups.includes(group)}
					{@const stillDiffers = presetDiffGroups.includes(group)}
					<Card variant="bordered" padding="sm">
						<div class="flex flex-wrap items-center justify-between gap-3">
							<div class="min-w-0 flex-1">
								<div class="flex flex-wrap items-center gap-2">
									<strong class="text-sm text-title">{info.label}</strong>
									{#if !stillDiffers}
										<StatusChip size="xs" tone="success">Up to date</StatusChip>
									{:else if isUpgrade}
										<StatusChip size="xs" tone="info">Preset update</StatusChip>
									{:else}
										<StatusChip size="xs">Custom</StatusChip>
									{/if}
								</div>
								<p class="mt-0.5 text-xs text-muted">{info.description}</p>
							</div>
							<Button
								variant="outline"
								size="xs"
								disabled={!stillDiffers}
								onclick={() => onResetPresetSection(group)}
							>
								Reset section
							</Button>
						</div>
					</Card>
				{:else}
					<p class="text-sm text-muted">
						All sections already match the latest built-in preset. Update the rule set to mark it
						current.
					</p>
				{/each}
			</div>
			{#snippet actions()}
				<Button variant="ghost" size="sm" onclick={() => (modals.presetUpdateModalOpen = false)}>
					Close
				</Button>
				<Button variant="primary" size="sm" onclick={onApplyAllPresetUpdates}>
					Update rule set
				</Button>
			{/snippet}
		</Modal>
	{/if}
{/if}

<ActivationSampleSheet
	bind:open={modals.sampleSheetOpen}
	proposedSettings={sampleSheetSettings}
	widenedRootIds={sampleSheetRootIds}
	{roots}
	expectedSettingsRevision={settingsRevision}
	expectedPolicyRevision={policyRevision}
	onconfirmed={onActivationConfirmed}
/>

<RulesProfileSharingModal
	shareProfile={modals.shareTarget}
	importOpen={modals.importOpen}
	{settingsRevision}
	onshareclose={() => (modals.shareTarget = null)}
	onimportclose={() => (modals.importOpen = false)}
	onimported={onImportedProfile}
/>

<Modal
	bind:open={modals.createModalOpen}
	title={modals.createModalMode === 'duplicate' ? 'Duplicate rule set' : 'New rule set'}
	description={modals.createModalMode === 'duplicate'
		? 'Starts with a copy of your current rule set. Save rules when ready.'
		: 'Starts from the recommended preset (Names, folders and missing tags). Save rules when ready.'}
	icon={SlidersHorizontal}
	size="sm"
	focusTitle
>
	<TextField
		label="Rule set name"
		placeholder="e.g. Lossless Archive"
		bind:value={newProfileName}
	/>
	{#snippet actions()}
		<Button variant="ghost" size="sm" onclick={() => (modals.createModalOpen = false)}>
			Cancel
		</Button>
		<Button
			variant="primary"
			size="sm"
			disabled={!newProfileName.trim()}
			onclick={() => onCreateProfile(newProfileName)}
		>
			Create rule set
		</Button>
	{/snippet}
</Modal>

<Modal
	bind:open={modals.renameModalOpen}
	title="Rename rule set"
	icon={Pencil}
	size="sm"
	focusTitle
>
	<div class="space-y-3">
		<TextField label="Name" bind:value={renameProfileName} />
		<TextField label="Description" bind:value={renameProfileDesc} />
	</div>
	{#snippet actions()}
		<Button variant="ghost" size="sm" onclick={() => (modals.renameModalOpen = false)}>
			Cancel
		</Button>
		<Button
			variant="primary"
			size="sm"
			disabled={!renameProfileName.trim()}
			onclick={() => onRenameProfile(renameProfileName, renameProfileDesc)}
		>
			Save name
		</Button>
	{/snippet}
</Modal>

<ConfirmDialog
	bind:open={modals.deleteConfirmOpen}
	title="Delete rule set?"
	message={activeProfile
		? `Remove "${activeProfile.name}"? Folders using it must be unassigned first.`
		: 'Remove this custom rule set?'}
	confirmLabel="Delete rule set"
	tone="danger"
	pending={deletePending}
	onconfirm={onConfirmDelete}
/>
