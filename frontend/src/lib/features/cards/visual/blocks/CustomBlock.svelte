<!--
	One sealed Custom code block inside a Studio card. Keeps static Home and
	pure Studio cards at zero extra bytes by dynamically importing
	`CodeCardFrame.svelte` only when a Custom block actually mounts and is
	allowed to run under CSP and safe start.
-->
<script lang="ts" module>
	import type { BoardWidth } from '$lib/ui/board/layout';
	import type { CardStock } from '../../queries/cards.svelte';

	export interface CustomBlockHost {
		cardId: string;
		consoleCardId?: string;
		spotId?: string;
		stock: CardStock;
		width: BoardWidth;
		rows: number;
		phone: boolean;
		cspEnforced: boolean;
		arranging: boolean;
		themeKey?: string;
		draft?: boolean;
		eager?: boolean;
		runEpoch?: number;
	}
</script>

<script lang="ts">
	import { settingsHref } from '$lib/features/settings/state/settingsPages';
	import type { Component } from 'svelte';
	import { untrack } from 'svelte';
	import { authStore } from '$lib/stores/authStore.svelte';
	import Button from '$lib/ui/Button.svelte';
	import type { BoardLook } from '$lib/ui/board/layout';
	import type { CardBridgeDeps } from '../../bridge/host.svelte';
	import { DRAFT_STORAGE_LINE } from '../../make/copy';
	import type { CardCapabilities } from '../../queries/cards.svelte';
	import type { CardSettingPrimitive, CodeCardSurface } from '../../runtime/protocol';
	import { cardSafeStart } from '../../runtime/safeStart.svelte';
	import { FRAME_CSP_OFF, FRAME_PAUSED_ALL } from '../../runtime/theme';
	import { VISUAL_LIMITS, allowsFull, type VisualBlock } from '../document';

	interface CodeCardFrameProps {
		cardId: string;
		spotId: string;
		title: string;
		html: string;
		stock: CodeCardSurface;
		width: BoardWidth;
		rows: number;
		look: BoardLook;
		capabilities: CardCapabilities;
		settings: Record<string, CardSettingPrimitive>;
		arranging?: boolean;
		eager?: boolean;
		bridgeDeps?: Partial<CardBridgeDeps>;
		phone?: boolean;
		themeKey?: string;
		heightCss?: string;
		consoleId?: string;
	}

	interface Props {
		block: VisualBlock;
		look: BoardLook;
		host: CustomBlockHost;
	}

	let { block, look, host }: Props = $props();

	let Frame = $state<Component<CodeCardFrameProps> | null>(null);
	let draftStorageError: (() => Error) | null = $state(null);
	let loadFailed = $state(false);
	let attempt = $state(0);

	const cardId = $derived(host.cardId);
	const width = $derived(host.width);
	const rows = $derived(host.rows);
	const phone = $derived(host.phone);
	const arranging = $derived(host.arranging);
	const eager = $derived(host.eager);
	const themeKey = $derived(host.themeKey);
	const runEpoch = $derived(host.runEpoch ?? 0);
	const label = $derived(block.text?.trim() || 'Custom block');
	const height = $derived.by(() => {
		const raw = block.code?.height ?? VISUAL_LIMITS.customDefaultHeight;
		return Math.min(
			VISUAL_LIMITS.customMaxHeight,
			Math.max(VISUAL_LIMITS.customMinHeight, Math.round(raw))
		);
	});
	const heightCss = $derived(`${height}px`);
	const surface = $derived<CodeCardSurface>(
		host.stock === 'paper' || host.stock === 'torn' ? 'paper' : 'plain'
	);
	const blockedByCsp = $derived(!host.cspEnforced);
	const pausedAll = $derived(cardSafeStart.allPaused);
	const canRun = $derived(!blockedByCsp && !pausedAll && Boolean(block.code?.html?.trim()));

	const capabilities = $derived<CardCapabilities>({
		reads: [...(block.code?.reads ?? [])],
		does: [...(block.code?.does ?? [])],
		storage: Boolean(block.code?.storage),
		plugins: (block.code?.plugins ?? []).map((entry) => ({ ...entry })),
		feeds: [...(block.code?.feeds ?? [])],
		settings: [],
		sizes: allowsFull(host.stock)
			? ['quarter', 'half', 'three_quarter', 'full']
			: ['quarter', 'half', 'three_quarter'],
		rows: [1, 2, 3],
		has_custom_code: true
	});

	const blockSpotId = $derived(`${host.spotId ?? host.cardId}:${block.id}`);
	const blockConsoleId = $derived(`${host.consoleCardId ?? host.cardId}:${block.id}`);
	const draftDeps = $derived<Partial<CardBridgeDeps> | undefined>(
		host.draft
			? {
					storage: async () => {
						throw draftStorageError
							? draftStorageError()
							: Object.assign(new Error(DRAFT_STORAGE_LINE), { code: 'unavailable' });
					}
				}
			: undefined
	);

	$effect(() => {
		void attempt;
		if (!canRun || Frame) return;
		return untrack(() => {
			let gone = false;
			loadFailed = false;
			Promise.all([import('../../runtime/CodeCardFrame.svelte'), import('../../bridge/errors')])
				.then(([frameMod, errMod]) => {
					if (gone) return;
					draftStorageError = () => new errMod.CardBridgeError('unavailable', DRAFT_STORAGE_LINE);
					Frame = frameMod.default as unknown as Component<CodeCardFrameProps>;
				})
				.catch(() => {
					if (!gone) loadFailed = true;
				});
			return () => {
				gone = true;
			};
		});
	});
</script>

<div class="dn-vc-custom" style:height={heightCss}>
	{#if blockedByCsp}
		<div class="dn-vc-custom__notice" role="status">
			<p class="dn-vc-custom__title">{label}</p>
			<p class="dn-vc-custom__copy">{FRAME_CSP_OFF}</p>
			{#if authStore.isAdmin}
				<Button variant="caps-link" size="xs" href={settingsHref('content-policy')}>
					Security settings
				</Button>
			{/if}
		</div>
	{:else if pausedAll}
		<div class="dn-vc-custom__notice" role="status">
			<p class="dn-vc-custom__title">{label}</p>
			<p class="dn-vc-custom__copy">{FRAME_PAUSED_ALL}</p>
			<Button variant="caps-link" size="xs" onclick={() => cardSafeStart.resumeAll()}>
				Start them
			</Button>
		</div>
	{:else if !block.code?.html?.trim()}
		<div class="dn-vc-custom__notice" role="status">
			<p class="dn-vc-custom__title">{label}</p>
			<p class="dn-vc-custom__copy">No block code yet.</p>
		</div>
	{:else if loadFailed}
		<div class="dn-vc-custom__notice" role="alert">
			<p class="dn-vc-custom__title">{label}</p>
			<p class="dn-vc-custom__copy">Could not load this block.</p>
			<Button variant="caps-link" size="xs" onclick={() => (attempt += 1)}>Retry</Button>
		</div>
	{:else if Frame}
		{#key runEpoch}
			<Frame
				{cardId}
				consoleId={blockConsoleId}
				spotId={blockSpotId}
				title={label}
				html={block.code.html}
				stock={surface}
				{width}
				{rows}
				{look}
				{capabilities}
				settings={{}}
				{arranging}
				{eager}
				{phone}
				{themeKey}
				bridgeDeps={draftDeps}
				{heightCss}
			/>
		{/key}
	{:else}
		<div class="dn-vc-custom__wait" aria-busy="true" aria-label={label}></div>
	{/if}
</div>

<style>
	.dn-vc-custom {
		position: relative;
		width: 100%;
		overflow: hidden;
		border-radius: var(--radius-field, 0.5rem);
	}
	.dn-vc-custom__notice {
		display: flex;
		flex-direction: column;
		align-items: flex-start;
		justify-content: center;
		gap: 0.25rem;
		height: 100%;
		padding: 0.5rem 0.75rem;
		border: 1px solid var(--dn-line);
		border-radius: inherit;
		overflow: hidden;
	}
	.dn-vc-custom__title {
		margin: 0;
		font-family: var(--font-mono);
		font-size: 0.6875rem;
		font-weight: 600;
		letter-spacing: 0.08em;
		text-transform: uppercase;
		color: var(--dn-title, var(--color-base-content));
	}
	.dn-vc-custom__copy {
		margin: 0;
		font-size: 0.75rem;
		line-height: 1.35;
		color: var(--dn-muted);
	}
	.dn-vc-custom__wait {
		width: 100%;
		height: 100%;
		border: 1px solid var(--dn-line);
		border-radius: inherit;
		background: color-mix(in oklab, currentColor 10%, transparent);
	}
</style>
