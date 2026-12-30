<!--
	Headphone AutoEQ panel for the Sound drawer: runs before the 10-band graphic
	equalizer and saves the active profile per device (per signed-in user).
	Dynamically imports the 2,052-model AutoEq catalog only when the listener
	opens or searches the headphone picker, and accepts pasted EqualizerAPO
	ParametricEQ `.txt` profiles.
-->
<script lang="ts">
	import { FileText, LoaderCircle, Search, X } from 'lucide-svelte';
	import type {
		AutoEqCatalogEntry,
		AutoEqCatalogProfile
	} from '$lib/features/player/dsp/autoeqCatalog';
	import { parseEqualizerApo } from '$lib/features/player/dsp/equalizerApoParser';
	import { autoEqStore } from '$lib/features/player/state/autoEq.svelte';
	import Button from '$lib/ui/Button.svelte';
	import Card from '$lib/ui/Card.svelte';
	import Input from '$lib/ui/Input.svelte';
	import StatusChip from '$lib/ui/StatusChip.svelte';
	import TextAreaField from '$lib/ui/TextAreaField.svelte';
	import ToggleRow from '$lib/ui/ToggleRow.svelte';

	interface Props {
		bypassed?: boolean;
	}

	let { bypassed = false }: Props = $props();

	interface CatalogModule {
		AUTOEQ_COUNT: number;
		searchAutoEqCatalog: (query: string, limit?: number) => AutoEqCatalogEntry[];
		getAutoEqProfile: (index: number) => AutoEqCatalogProfile | null;
	}

	let catalogMod = $state.raw<CatalogModule | null>(null);
	let catalogLoading = $state(false);
	let catalogError = $state<string | null>(null);
	let pickerOpen = $state(false);
	let query = $state('');
	let searchInput = $state<HTMLInputElement | null>(null);

	const APO_PLACEHOLDER = 'Preamp: -6.1 dB\nFilter 1: ON LSC Fc 105 Hz Gain 5.8 dB Q 0.70';

	let showApo = $state(false);
	let apoName = $state('');
	let apoText = $state('');
	let apoError = $state<string | null>(null);
	let apoWarnings = $state<readonly string[]>([]);

	const profile = $derived(autoEqStore.profile);
	const results = $derived(
		pickerOpen && catalogMod ? catalogMod.searchAutoEqCatalog(query, 40) : []
	);

	async function ensureCatalog(): Promise<void> {
		pickerOpen = true;
		if (catalogMod || catalogLoading) return;
		catalogLoading = true;
		catalogError = null;
		try {
			catalogMod = await import('$lib/features/player/dsp/autoeqCatalog');
		} catch {
			catalogError = 'Could not load the headphone catalog. Try again.';
		} finally {
			catalogLoading = false;
		}
	}

	function selectEntry(entry: AutoEqCatalogEntry): void {
		if (!catalogMod) return;
		const full = catalogMod.getAutoEqProfile(entry.index);
		if (!full) return;
		autoEqStore.applyProfile({
			name: full.name,
			source: full.source,
			preampDb: full.preampDb,
			filters: full.filters
		});
		query = '';
		pickerOpen = false;
		apoError = null;
		apoWarnings = [];
	}

	function applyApoText(): void {
		if (bypassed) return;
		const parsed = parseEqualizerApo(apoText);
		if (!parsed.ok) {
			apoError = parsed.error;
			apoWarnings = [];
			return;
		}
		apoError = null;
		apoWarnings = parsed.warnings;
		const effectivePreamp =
			!parsed.hasExplicitPreamp && parsed.suggestedPreampDb < 0
				? parsed.suggestedPreampDb
				: parsed.preampDb;
		autoEqStore.applyProfile({
			name: apoName.trim() || 'Custom EqualizerAPO',
			source: 'EqualizerAPO',
			preampDb: effectivePreamp,
			filters: parsed.filters
		});
		showApo = false;
	}

	function handlePickerKeydown(event: KeyboardEvent): void {
		if (event.key === 'Escape' && pickerOpen) {
			event.preventDefault();
			event.stopPropagation();
			pickerOpen = false;
			searchInput?.focus();
		}
	}

	function formatPreamp(db: number): string {
		return `${db > 0 ? '+' : ''}${db.toFixed(1)} dB`;
	}
</script>

<Card variant="bordered" padding="sm" class="gap-2.5">
	<ToggleRow
		leading
		label="Headphone AutoEQ"
		description="Runs before the 10-band EQ. Saved per device."
		disabled={bypassed || !profile}
		bind:checked={
			() => autoEqStore.enabled,
			(on) => {
				autoEqStore.setEnabled(on);
			}
		}
	/>

	<!-- svelte-ignore a11y_no_static_element_interactions -->
	<div class="flex flex-col gap-2" onkeydown={handlePickerKeydown}>
		<div class="flex items-center gap-2">
			<Input
				type="search"
				size="sm"
				icon={Search}
				label="Search headphones"
				placeholder="Search 2,000+ headphones and IEMs..."
				disabled={bypassed}
				class="min-w-0 flex-1"
				bind:ref={searchInput}
				bind:value={query}
				onfocus={() => void ensureCatalog()}
				oninput={() => void ensureCatalog()}
			/>
			{#if pickerOpen}
				<Button
					variant="ghost"
					size="xs"
					icon={X}
					class="max-sm:min-h-11 pointer-coarse:min-h-11"
					aria-label="Close headphone results"
					onclick={() => (pickerOpen = false)}
				>
					Hide
				</Button>
			{/if}
		</div>

		{#if pickerOpen}
			{#if catalogLoading}
				<p class="flex items-center gap-2 py-2 text-xs text-muted" role="status">
					<LoaderCircle class="motion-keep size-3.5 animate-spin text-primary" aria-hidden="true" />
					Loading headphone catalog...
				</p>
			{:else if catalogError}
				<p class="text-xs text-error" role="status">{catalogError}</p>
			{:else if results.length === 0}
				<p class="py-2 text-xs text-muted">No headphone profiles match "{query}".</p>
			{:else}
				<div class="dn-autoeq-list" role="listbox" aria-label="Headphone profiles">
					{#each results as entry (entry.index)}
						{@const isSelected = profile?.name === entry.name}
						<button
							type="button"
							role="option"
							aria-selected={isSelected}
							class="dn-autoeq-row"
							class:dn-autoeq-row--selected={isSelected}
							onclick={() => selectEntry(entry)}
						>
							<span class="min-w-0 flex-1 truncate">
								<span class="font-semibold text-base-content">{entry.name}</span>
								<span class="ml-1.5 font-mono text-xs text-muted">{entry.source}</span>
							</span>
							<span class="shrink-0 font-mono text-xs text-muted tabular-nums">
								{formatPreamp(entry.preampDb)}
							</span>
						</button>
					{/each}
				</div>
			{/if}
		{/if}
	</div>

	{#if profile}
		<div class="dn-autoeq-active">
			<div class="min-w-0 flex-1">
				<div class="flex flex-wrap items-center gap-1.5">
					<span class="truncate text-xs font-semibold text-base-content">{profile.name}</span>
					<StatusChip size="xs" tone={autoEqStore.active && !bypassed ? 'action' : 'neutral'}>
						{autoEqStore.active && !bypassed ? 'Active' : 'Bypassed'}
					</StatusChip>
				</div>
				<p class="mt-0.5 font-mono text-xs text-muted tabular-nums">
					Preamp {formatPreamp(profile.preampDb)}<span aria-hidden="true">
						&nbsp;·&nbsp;
					</span>{profile.filters.length}
					{profile.filters.length === 1 ? 'band' : 'bands'}<span aria-hidden="true">
						&nbsp;·&nbsp;
					</span>{profile.source}
				</p>
			</div>
			<Button
				variant="ghost"
				size="xs"
				class="max-sm:min-h-11 pointer-coarse:min-h-11"
				onclick={() => autoEqStore.clear()}
			>
				Clear
			</Button>
		</div>
	{/if}

	<div class="flex flex-wrap items-center justify-between gap-2 border-t border-line pt-2">
		<p class="text-xs text-muted">Profiles from Jaakko Pasanen's AutoEq project (MIT license).</p>
		<Button
			variant="outline"
			size="xs"
			icon={FileText}
			class="max-sm:min-h-11 pointer-coarse:min-h-11"
			aria-expanded={showApo}
			disabled={bypassed && !showApo}
			onclick={() => {
				showApo = !showApo;
				apoError = null;
			}}
		>
			{showApo ? 'Close .txt' : 'Paste .txt'}
		</Button>
	</div>

	{#if showApo}
		<div class="flex flex-col gap-2.5 border-t border-line pt-2.5">
			<Input
				size="sm"
				label="Profile name"
				placeholder="Profile name (optional)"
				class="w-full"
				bind:value={apoName}
			/>
			<TextAreaField
				mono
				capped
				rows={4}
				label="EqualizerAPO ParametricEQ"
				placeholder={APO_PLACEHOLDER}
				error={apoError}
				bind:value={apoText}
			/>
			<div class="flex items-center justify-between gap-2">
				<span class="text-xs text-muted">Up to 10 active PK, LS, or HS bands.</span>
				<Button
					variant="primary"
					size="xs"
					class="max-sm:min-h-11 pointer-coarse:min-h-11"
					disabled={bypassed || !apoText.trim()}
					onclick={applyApoText}
				>
					Apply .txt
				</Button>
			</div>
		</div>
	{/if}

	{#if apoWarnings.length > 0}
		<ul class="flex flex-col gap-1 text-xs text-muted" role="status">
			{#each apoWarnings as warning, i (i)}
				<li>{warning}</li>
			{/each}
		</ul>
	{/if}
</Card>

<style>
	.dn-autoeq-list {
		display: flex;
		flex-direction: column;
		gap: 0.25rem;
		max-height: 14rem;
		overflow-y: auto;
		padding-right: 0.125rem;
	}

	.dn-autoeq-row {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
		width: 100%;
		min-height: 2.25rem;
		padding: 0.375rem 0.625rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field);
		background: var(--color-base-300);
		color: var(--color-base-content);
		font-size: 0.8125rem;
		text-align: left;
		cursor: pointer;
	}

	.dn-autoeq-row:hover {
		background: var(--color-neutral);
	}

	.dn-autoeq-row:focus-visible {
		outline: 2px solid var(--dn-focus);
		outline-offset: -2px;
	}

	.dn-autoeq-row--selected {
		border-color: var(--color-primary);
		background: var(--dn-selected);
	}

	.dn-autoeq-active {
		display: flex;
		align-items: center;
		justify-content: space-between;
		gap: 0.5rem;
		padding: 0.5rem 0.625rem;
		border: 1px solid var(--dn-line);
		border-radius: var(--radius-field);
		background: var(--color-base-300);
	}

	@media (pointer: coarse) {
		.dn-autoeq-row {
			min-height: 2.75rem;
		}
	}
</style>
